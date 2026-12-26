-- =============================================================================
-- TESSERA v3.1 — Migration 0016
-- Wave 8 P3-Low SQL / Audit Hardening:
--   SA1-14  Enforce append-only immutability of crdt_snapshots & crdt_update_log
--           (reconciles 0003 immutability comments with 0006 DML grants)
--   SA1-17  Fail-closed branch parent cycle/depth guard (no silent depth-256 cap)
--
-- Note: SA1-16 (case-insensitive email lookup/unique index) is already enforced
-- by `uq_users_email_lower` in migration 0014; no duplicate index is created.
-- =============================================================================

-- -----------------------------------------------------------------------------
-- 1. CRDT history append-only immutability (`SA1-14`)
--    Runtime roles only ever INSERT/SELECT snapshots and update-log deltas.
--    Revoke mutation privileges and enforce via triggers (defense in depth).
-- -----------------------------------------------------------------------------
REVOKE UPDATE, DELETE, TRUNCATE ON crdt_snapshots
    FROM PUBLIC, tessera_app_role, tessera_worker_role, tessera_auditor_role;
REVOKE UPDATE, DELETE, TRUNCATE ON crdt_update_log
    FROM PUBLIC, tessera_app_role, tessera_worker_role, tessera_auditor_role;

CREATE OR REPLACE FUNCTION fn_guard_crdt_append_only()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'ERR_CRDT_IMMUTABLE: % on % is permanently forbidden; CRDT history is append-only',
        TG_OP, TG_TABLE_NAME
        USING ERRCODE = '42501';
END;
$$;

DROP TRIGGER IF EXISTS trg_guard_crdt_snapshots_append_only ON crdt_snapshots;
CREATE TRIGGER trg_guard_crdt_snapshots_append_only
    BEFORE UPDATE OR DELETE ON crdt_snapshots
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_crdt_append_only();

DROP TRIGGER IF EXISTS trg_guard_crdt_update_log_append_only ON crdt_update_log;
CREATE TRIGGER trg_guard_crdt_update_log_append_only
    BEFORE UPDATE OR DELETE ON crdt_update_log
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_crdt_append_only();

-- -----------------------------------------------------------------------------
-- 2. Fail-closed branch parent cycle/depth guard (`SA1-17`)
--    The previous CTE stopped traversing at depth 256 and could silently miss
--    deeper cycles. Now any ancestry still open at depth 256 raises an error
--    instead of allowing the assignment.
-- -----------------------------------------------------------------------------
CREATE OR REPLACE FUNCTION fn_guard_branch_parent_cycle()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
    v_cycle_detected BOOLEAN := FALSE;
    v_depth_exceeded BOOLEAN := FALSE;
BEGIN
    IF NEW.parent_branch_id IS NULL THEN
        RETURN NEW;
    END IF;

    IF NEW.parent_branch_id = NEW.id THEN
        RAISE EXCEPTION 'ERR_BRANCH_PARENT_CYCLE: Branch % cannot be its own parent', NEW.id
            USING ERRCODE = 'P0001';
    END IF;

    WITH RECURSIVE lineage(branch_id, parent_id, depth) AS (
        SELECT sb.id, sb.parent_branch_id, 1
        FROM scene_branches sb
        WHERE sb.org_id = NEW.org_id
          AND sb.scene_id = NEW.scene_id
          AND sb.id = NEW.parent_branch_id
        UNION ALL
        SELECT sb.id, sb.parent_branch_id, l.depth + 1
        FROM scene_branches sb
        INNER JOIN lineage l
            ON sb.org_id = NEW.org_id
           AND sb.scene_id = NEW.scene_id
           AND sb.id = l.parent_id
        WHERE l.depth < 256
    )
    SELECT
        COALESCE(BOOL_OR(branch_id = NEW.id OR parent_id = NEW.id), FALSE),
        COALESCE(BOOL_OR(depth >= 256 AND parent_id IS NOT NULL), FALSE)
    INTO v_cycle_detected, v_depth_exceeded
    FROM lineage;

    IF v_cycle_detected THEN
        RAISE EXCEPTION 'ERR_BRANCH_PARENT_CYCLE: Assigning parent_branch_id=% to branch % introduces a cycle',
            NEW.parent_branch_id, NEW.id
            USING ERRCODE = 'P0001';
    END IF;

    IF v_depth_exceeded THEN
        RAISE EXCEPTION 'ERR_BRANCH_PARENT_CYCLE: Branch % ancestry depth exceeds maximum supported depth (256); refusing parent_branch_id=%',
            NEW.id, NEW.parent_branch_id
            USING ERRCODE = 'P0001';
    END IF;

    RETURN NEW;
END;
$$;
