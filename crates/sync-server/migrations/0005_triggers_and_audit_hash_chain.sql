-- =============================================================================
-- TESSERA v3.1 — Migration 0005
-- Integrity Guard Triggers & Per-Organization Cryptographic Audit Hash Chain
-- =============================================================================

-- -----------------------------------------------------------------------------
-- 1. Guard: `asset_versions` Source Immutability
--    Allows only pipeline lifecycle statuses and bounded override metadata updates;
--    forbids DELETE and forbids mutating source binary/metric fields.
-- -----------------------------------------------------------------------------
CREATE OR REPLACE FUNCTION fn_guard_asset_version_immutability()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'ERR_ASSET_VERSION_IMMUTABLE: DELETE on asset_versions is forbidden (id=%)', OLD.id
            USING ERRCODE = 'P0001';
    END IF;

    IF NEW.id IS DISTINCT FROM OLD.id
       OR NEW.org_id IS DISTINCT FROM OLD.org_id
       OR NEW.scene_id IS DISTINCT FROM OLD.scene_id
       OR NEW.branch_id IS DISTINCT FROM OLD.branch_id
       OR NEW.upload_session_id IS DISTINCT FROM OLD.upload_session_id
       OR NEW.version_number IS DISTINCT FROM OLD.version_number
       OR NEW.raw_storage_key IS DISTINCT FROM OLD.raw_storage_key
       OR NEW.actual_size_bytes IS DISTINCT FROM OLD.actual_size_bytes
       OR NEW.sha256_hash IS DISTINCT FROM OLD.sha256_hash
       OR NEW.triangle_count IS DISTINCT FROM OLD.triangle_count
       OR NEW.vertex_count IS DISTINCT FROM OLD.vertex_count
       OR NEW.draw_calls IS DISTINCT FROM OLD.draw_calls
       OR NEW.max_texture_dimension IS DISTINCT FROM OLD.max_texture_dimension
       OR NEW.estimated_vram_mb IS DISTINCT FROM OLD.estimated_vram_mb
       OR NEW.has_skinning IS DISTINCT FROM OLD.has_skinning
       OR NEW.has_morph_targets IS DISTINCT FROM OLD.has_morph_targets
       OR NEW.created_by IS DISTINCT FROM OLD.created_by
       OR NEW.created_at IS DISTINCT FROM OLD.created_at
    THEN
        RAISE EXCEPTION 'ERR_ASSET_VERSION_IMMUTABLE: Immutable source attributes of asset_versions cannot be modified (id=%)', OLD.id
            USING ERRCODE = 'P0001';
    END IF;

    NEW.updated_at := NOW();
    RETURN NEW;
END;
$$;

CREATE TRIGGER trg_guard_asset_version_immutability
    BEFORE UPDATE OR DELETE ON asset_versions
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_asset_version_immutability();

-- -----------------------------------------------------------------------------
-- 2. Guard: Prevent Cycles in `scene_branches.parent_branch_id` DAG
-- -----------------------------------------------------------------------------
CREATE OR REPLACE FUNCTION fn_guard_branch_parent_cycle()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
    v_cycle_detected BOOLEAN := FALSE;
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
    SELECT EXISTS (
        SELECT 1 FROM lineage WHERE branch_id = NEW.id OR parent_id = NEW.id
    )
    INTO v_cycle_detected;

    IF v_cycle_detected THEN
        RAISE EXCEPTION 'ERR_BRANCH_PARENT_CYCLE: Assigning parent_branch_id=% to branch % introduces a cycle',
            NEW.parent_branch_id, NEW.id
            USING ERRCODE = 'P0001';
    END IF;

    RETURN NEW;
END;
$$;

CREATE TRIGGER trg_guard_branch_parent_cycle
    BEFORE INSERT OR UPDATE OF parent_branch_id ON scene_branches
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_branch_parent_cycle();

-- -----------------------------------------------------------------------------
-- 3. Guard: Block All Mutations on Release-Locked Branches (`is_release_locked`)
--    Enforced across all 8 write paths once 10-step finalization locks a branch.
-- -----------------------------------------------------------------------------
CREATE OR REPLACE FUNCTION fn_guard_locked_branch_mutations()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
    v_org_id        UUID;
    v_scene_id      UUID;
    v_branch_id     UUID;
    v_is_locked     BOOLEAN := FALSE;
BEGIN
    -- Path 1: Direct mutations on `scene_branches` itself
    IF TG_TABLE_NAME = 'scene_branches' THEN
        IF OLD.is_release_locked THEN
            RAISE EXCEPTION 'ERR_BRANCH_RELEASE_LOCKED: Branch % is release-locked and cannot be modified or deleted', OLD.id
                USING ERRCODE = 'P0001';
        END IF;
        IF TG_OP = 'UPDATE' THEN
            NEW.updated_at := NOW();
            RETURN NEW;
        END IF;
        RETURN OLD;
    END IF;

    -- Resolve target (org_id, scene_id, branch_id) for child write paths
    -- Use separate IF branches so PL/pgSQL only resolves `target_branch_id` on `branch_merge_requests`
    IF TG_OP = 'DELETE' THEN
        v_org_id := OLD.org_id;
        v_scene_id := OLD.scene_id;
        IF TG_TABLE_NAME = 'branch_merge_requests' THEN
            v_branch_id := OLD.target_branch_id;
        ELSE
            v_branch_id := OLD.branch_id;
        END IF;
    ELSE
        v_org_id := NEW.org_id;
        v_scene_id := NEW.scene_id;
        IF TG_TABLE_NAME = 'branch_merge_requests' THEN
            v_branch_id := NEW.target_branch_id;
        ELSE
            v_branch_id := NEW.branch_id;
        END IF;
    END IF;

    SELECT sb.is_release_locked
    INTO v_is_locked
    FROM scene_branches sb
    WHERE sb.org_id = v_org_id
      AND sb.scene_id = v_scene_id
      AND sb.id = v_branch_id;

    IF COALESCE(v_is_locked, FALSE) THEN
        RAISE EXCEPTION 'ERR_BRANCH_RELEASE_LOCKED: Write operation % on % rejected because branch % is release-locked',
            TG_OP, TG_TABLE_NAME, v_branch_id
            USING ERRCODE = 'P0001';
    END IF;

    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END;
$$;

-- Path 1: scene_branches
CREATE TRIGGER trg_guard_locked_scene_branches
    BEFORE UPDATE OR DELETE ON scene_branches
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_locked_branch_mutations();

-- Path 2: asset_upload_sessions
CREATE TRIGGER trg_guard_locked_upload_sessions
    BEFORE INSERT OR UPDATE OR DELETE ON asset_upload_sessions
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_locked_branch_mutations();

-- Path 3: asset_versions
CREATE TRIGGER trg_guard_locked_asset_versions
    BEFORE INSERT ON asset_versions
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_locked_branch_mutations();

-- Path 4: crdt_update_log
CREATE TRIGGER trg_guard_locked_crdt_update_log
    BEFORE INSERT OR UPDATE OR DELETE ON crdt_update_log
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_locked_branch_mutations();

-- Path 5: crdt_snapshots
CREATE TRIGGER trg_guard_locked_crdt_snapshots
    BEFORE INSERT OR UPDATE OR DELETE ON crdt_snapshots
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_locked_branch_mutations();

-- Path 6: scene_node_locks
CREATE TRIGGER trg_guard_locked_scene_node_locks
    BEFORE INSERT OR UPDATE ON scene_node_locks
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_locked_branch_mutations();

-- Path 7: branch_merge_requests (blocks targeting a locked branch)
CREATE TRIGGER trg_guard_locked_merge_requests
    BEFORE INSERT OR UPDATE ON branch_merge_requests
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_locked_branch_mutations();

-- Path 8: spatial_annotations & annotation_comments
CREATE TRIGGER trg_guard_locked_spatial_annotations
    BEFORE INSERT OR UPDATE OR DELETE ON spatial_annotations
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_locked_branch_mutations();

CREATE TRIGGER trg_guard_locked_annotation_comments
    BEFORE INSERT OR UPDATE OR DELETE ON annotation_comments
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_locked_branch_mutations();

-- -----------------------------------------------------------------------------
-- 4. Per-Organization Cryptographic Audit Hash Chain (`AC-02`)
--    Locks `audit_chain_heads` per `org_id` with `FOR UPDATE` to guarantee
--    strictly contiguous `chain_sequence` even under concurrency & rollbacks,
--    and computes SHA-256 over canonical JSON of 15 audit attributes.
-- -----------------------------------------------------------------------------
CREATE OR REPLACE FUNCTION fn_audit_log_hash_chain()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
    v_last_seq      BIGINT;
    v_prev_hash     CHAR(64);
    v_next_seq      BIGINT;
    v_canonical     TEXT;
BEGIN
    IF NEW.org_id IS NULL THEN
        RAISE EXCEPTION 'ERR_AUDIT_ORG_REQUIRED: audit_logs.org_id cannot be NULL'
            USING ERRCODE = '23502';
    END IF;

    -- Lock existing per-org chain head row; lazily initialize if first audit event for org
    SELECT ach.last_chain_sequence, ach.last_event_hash
    INTO v_last_seq, v_prev_hash
    FROM audit_chain_heads ach
    WHERE ach.org_id = NEW.org_id
    FOR UPDATE;

    IF NOT FOUND THEN
        INSERT INTO audit_chain_heads (org_id, last_chain_sequence, last_event_hash, updated_at)
        VALUES (NEW.org_id, 0, repeat('0', 64), NOW())
        ON CONFLICT (org_id) DO NOTHING;

        SELECT ach.last_chain_sequence, ach.last_event_hash
        INTO v_last_seq, v_prev_hash
        FROM audit_chain_heads ach
        WHERE ach.org_id = NEW.org_id
        FOR UPDATE;
    END IF;

    v_next_seq := v_last_seq + 1;

    NEW.id := COALESCE(NEW.id, gen_random_uuid());
    NEW.global_seq := COALESCE(NEW.global_seq, nextval('audit_log_seq'));
    NEW.created_at := COALESCE(NEW.created_at, NOW());
    NEW.chain_sequence := v_next_seq;
    NEW.prev_hash := v_prev_hash;

    -- Deterministic canonical JSON serialization of the 15 audited attributes
    -- (`jsonb::text` orders object keys deterministically in PostgreSQL).
    v_canonical := jsonb_build_object(
        'id',                   NEW.id::TEXT,
        'org_id',               NEW.org_id::TEXT,
        'chain_sequence',       NEW.chain_sequence,
        'prev_hash',            NEW.prev_hash::TEXT,
        'actor_type',           NEW.actor_type::TEXT,
        'actor_user_id',        NEW.actor_user_id::TEXT,
        'actor_guest_link_id',  NEW.actor_guest_link_id::TEXT,
        'actor_session_id',     NEW.actor_session_id::TEXT,
        'action',               NEW.action,
        'resource_type',        NEW.resource_type,
        'resource_id',          NEW.resource_id::TEXT,
        'branch_id',            NEW.branch_id::TEXT,
        'before_state',         NEW.before_state,
        'after_state',          NEW.after_state,
        'created_at',           to_char(NEW.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
    )::TEXT;

    NEW.event_hash := encode(public.digest(convert_to(v_canonical, 'UTF8'), 'sha256'), 'hex');

    UPDATE audit_chain_heads
    SET last_chain_sequence = v_next_seq,
        last_event_hash     = NEW.event_hash,
        updated_at          = NOW()
    WHERE org_id = NEW.org_id;

    RETURN NEW;
END;
$$;

CREATE TRIGGER trg_audit_log_hash_chain
    BEFORE INSERT ON audit_logs
    FOR EACH ROW
    EXECUTE FUNCTION fn_audit_log_hash_chain();

-- -----------------------------------------------------------------------------
-- 5. Defense-in-Depth Immutability Trigger on `audit_logs`
-- -----------------------------------------------------------------------------
CREATE OR REPLACE FUNCTION fn_guard_audit_log_immutability()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'ERR_AUDIT_LOG_IMMUTABLE: % on audit_logs is permanently forbidden', TG_OP
        USING ERRCODE = '42501';
END;
$$;

CREATE TRIGGER trg_guard_audit_log_immutability
    BEFORE UPDATE OR DELETE ON audit_logs
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_audit_log_immutability();
