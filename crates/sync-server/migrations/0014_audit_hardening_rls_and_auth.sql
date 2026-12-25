-- =============================================================================
-- TESSERA v3.1 — Migration 0014
-- Wave 1 SQL / RLS Audit Hardening:
--   AUDIT-P1-01  Audit checkpoint immutability
--   AUDIT-P2-02  Audit hash-chain caller spoofing prevention
--   AUDIT-P1-02  Cross-tenant upload cleanup privilege restriction
--   AUDIT-P2-03  Auditor cross-tenant checkpoint org discovery revocation
--   AUDIT-P1-19  Stale COMPLETING upload-session reclamation
--   AUDIT-P2-04  Organization column-level grants + quota functions
--   AUDIT-P1-03  SECURITY DEFINER password-reset lookup/complete functions
--   AUDIT-P1-07  SECURITY DEFINER refresh-context lookup function
--   AUDIT-P1-14  TOTP single-use step consumption
--   SA1-16       Case-insensitive email unique index
--   AUDIT-P1-11  Worker-only one-time asset metrics validation
--   AUDIT-P1-16  Locked-branch guards for asset versions/artifacts/jobs/approvals
--   AUDIT-P1-20  Locked-branch upload-session cleanup + release_approvals WORM
--   AUDIT-P1-10  Guest asset lookup view-count + artifact-type hardening
--   AUDIT-P2-18  DRACO_GLB fallback + single-use link-id asset resolver
-- =============================================================================

-- -----------------------------------------------------------------------------
-- 1. Audit Hash Checkpoint Immutability (`AUDIT-P1-01`)
-- -----------------------------------------------------------------------------
REVOKE UPDATE ON audit_hash_checkpoints FROM tessera_worker_role;

CREATE OR REPLACE FUNCTION fn_guard_audit_hash_checkpoint_immutability()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'ERR_AUDIT_CHECKPOINT_IMMUTABLE: % on audit_hash_checkpoints is permanently forbidden', TG_OP
        USING ERRCODE = '42501';
END;
$$;

DROP TRIGGER IF EXISTS trg_guard_audit_hash_checkpoint_immutability ON audit_hash_checkpoints;
CREATE TRIGGER trg_guard_audit_hash_checkpoint_immutability
    BEFORE UPDATE OR DELETE ON audit_hash_checkpoints
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_audit_hash_checkpoint_immutability();

-- -----------------------------------------------------------------------------
-- 2. Audit Log Trigger Hardening (`AUDIT-P2-02`)
--    Unconditionally assign server sequence/timestamp so callers cannot spoof
--    `global_seq` or `created_at`; canonical 15-attribute SHA-256 formula is
--    unchanged and remains compatible with existing rows and governance/mod.rs.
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
    NEW.global_seq := nextval('audit_log_seq');
    NEW.created_at := NOW();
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

-- -----------------------------------------------------------------------------
-- 3. Cross-Tenant SECURITY DEFINER Privilege Restrictions
--    (`AUDIT-P1-02`, `AUDIT-P2-03`, `AUDIT-P1-19`)
-- -----------------------------------------------------------------------------
REVOKE EXECUTE ON FUNCTION fn_claim_expired_upload_sessions(INTEGER) FROM tessera_app_role;
REVOKE EXECUTE ON FUNCTION fn_worker_list_orgs_needing_audit_checkpoint() FROM tessera_auditor_role;

-- Worker-only global expired upload-session cleaner: reclaims both expired
-- INITIATED/UPLOADING sessions and stale COMPLETING sessions (>10 min), and
-- idempotently releases reserved storage bytes.
CREATE OR REPLACE FUNCTION fn_claim_expired_upload_sessions(p_limit INTEGER DEFAULT 50)
RETURNS TABLE (
    session_id              UUID,
    org_id                  UUID,
    s3_multipart_upload_id  TEXT,
    raw_storage_key         TEXT
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
BEGIN
    RETURN QUERY
    WITH expired AS (
        SELECT
            s.id,
            (s.reservation_released_at IS NULL) AS should_release,
            s.reserved_bytes
        FROM asset_upload_sessions s
        WHERE (
                (s.status IN ('INITIATED', 'UPLOADING') AND s.expires_at <= NOW())
                OR (s.status = 'COMPLETING' AND s.updated_at <= NOW() - INTERVAL '10 minutes')
              )
        ORDER BY s.expires_at ASC
        LIMIT p_limit
        FOR UPDATE SKIP LOCKED
    ),
    updated_sessions AS (
        UPDATE asset_upload_sessions s
        SET status                  = 'EXPIRED',
            reservation_released_at = COALESCE(s.reservation_released_at, NOW()),
            updated_at              = NOW()
        FROM expired e
        WHERE s.id = e.id
        RETURNING
            s.id,
            s.org_id,
            s.s3_multipart_upload_id,
            s.raw_storage_key,
            e.should_release,
            e.reserved_bytes
    ),
    per_org_release AS (
        SELECT u.org_id, SUM(u.reserved_bytes)::BIGINT AS total_release
        FROM updated_sessions u
        WHERE u.should_release AND u.reserved_bytes > 0
        GROUP BY u.org_id
    ),
    released_orgs AS (
        UPDATE organizations o
        SET reserved_storage_bytes = GREATEST(0, o.reserved_storage_bytes - r.total_release),
            updated_at             = NOW()
        FROM per_org_release r
        WHERE o.id = r.org_id
    )
    SELECT u.id, u.org_id, u.s3_multipart_upload_id, u.raw_storage_key
    FROM updated_sessions u;
END;
$$;

REVOKE ALL ON FUNCTION fn_claim_expired_upload_sessions(INTEGER) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_claim_expired_upload_sessions(INTEGER) TO tessera_worker_role;

-- Tenant-scoped replacement for `tessera_app_role`: requires an active
-- `app.current_org_id()` session context and never crosses tenant boundaries.
CREATE OR REPLACE FUNCTION fn_claim_tenant_expired_upload_sessions(p_limit INTEGER DEFAULT 50)
RETURNS TABLE (
    session_id              UUID,
    org_id                  UUID,
    s3_multipart_upload_id  TEXT,
    raw_storage_key         TEXT
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
    v_org_id UUID := app_current_org_id();
BEGIN
    -- Enforce app_current_org_id() IS NOT NULL for tenant-scoped cleanup.
    IF app_current_org_id() IS NULL THEN
        RAISE EXCEPTION 'ERR_ORG_CONTEXT_REQUIRED: app.current_org_id must be set for tenant upload cleanup'
            USING ERRCODE = '42501';
    END IF;
    v_org_id := app_current_org_id();

    RETURN QUERY
    WITH expired AS (
        SELECT
            s.id,
            (s.reservation_released_at IS NULL) AS should_release,
            s.reserved_bytes
        FROM asset_upload_sessions s
        WHERE s.org_id = app_current_org_id()
          AND (
                (s.status IN ('INITIATED', 'UPLOADING') AND s.expires_at <= NOW())
                OR (s.status = 'COMPLETING' AND s.updated_at <= NOW() - INTERVAL '10 minutes')
              )
        ORDER BY s.expires_at ASC
        LIMIT p_limit
        FOR UPDATE SKIP LOCKED
    ),
    updated_sessions AS (
        UPDATE asset_upload_sessions s
        SET status                  = 'EXPIRED',
            reservation_released_at = COALESCE(s.reservation_released_at, NOW()),
            updated_at              = NOW()
        FROM expired e
        WHERE s.id = e.id
        RETURNING
            s.id,
            s.org_id,
            s.s3_multipart_upload_id,
            s.raw_storage_key,
            e.should_release,
            e.reserved_bytes
    ),
    per_org_release AS (
        SELECT u.org_id, SUM(u.reserved_bytes)::BIGINT AS total_release
        FROM updated_sessions u
        WHERE u.should_release AND u.reserved_bytes > 0
        GROUP BY u.org_id
    ),
    released_orgs AS (
        UPDATE organizations o
        SET reserved_storage_bytes = GREATEST(0, o.reserved_storage_bytes - r.total_release),
            updated_at             = NOW()
        FROM per_org_release r
        WHERE o.id = r.org_id
          AND o.id = v_org_id
    )
    SELECT u.id, u.org_id, u.s3_multipart_upload_id, u.raw_storage_key
    FROM updated_sessions u;
END;
$$;

REVOKE ALL ON FUNCTION fn_claim_tenant_expired_upload_sessions(INTEGER) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_claim_tenant_expired_upload_sessions(INTEGER) TO tessera_app_role;

-- Fast cleanup scan for stale COMPLETING upload sessions (`AUDIT-P1-19`)
CREATE INDEX IF NOT EXISTS idx_partial_upload_sessions_completing
    ON asset_upload_sessions (updated_at ASC)
    WHERE status = 'COMPLETING';

-- -----------------------------------------------------------------------------
-- 4. Controlled Org Storage Quota Functions & Column-Level Grants (`AUDIT-P2-04`)
--    `tessera_app_role` may only update non-quota organization profile columns;
--    quota mutations must go through the atomic SECURITY DEFINER functions.
-- -----------------------------------------------------------------------------
REVOKE UPDATE ON organizations FROM tessera_app_role;
GRANT UPDATE (name, slug, status, updated_at) ON organizations TO tessera_app_role;

CREATE OR REPLACE FUNCTION fn_reserve_org_storage_quota(p_org_id UUID, p_bytes BIGINT)
RETURNS BOOLEAN
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
    v_caller_role TEXT;
    v_row_count   INTEGER;
BEGIN
    v_caller_role := NULLIF(NULLIF(current_setting('role', true), 'none'), '');
    IF v_caller_role IS NULL THEN
        v_caller_role := session_user;
    END IF;

    IF v_caller_role = 'tessera_app_role'
       AND (app_current_org_id() IS NULL OR p_org_id IS DISTINCT FROM app_current_org_id())
    THEN
        RAISE EXCEPTION 'ERR_ORG_CONTEXT_MISMATCH: reserve storage quota requires p_org_id = app_current_org_id()'
            USING ERRCODE = '42501';
    END IF;

    IF p_bytes IS NULL OR p_bytes < 0 THEN
        RETURN FALSE;
    END IF;

    UPDATE organizations
    SET reserved_storage_bytes = reserved_storage_bytes + p_bytes,
        updated_at             = NOW()
    WHERE id = p_org_id
      AND storage_used_bytes + reserved_storage_bytes + p_bytes <= storage_quota_bytes;

    GET DIAGNOSTICS v_row_count = ROW_COUNT;
    RETURN v_row_count = 1;
END;
$$;

CREATE OR REPLACE FUNCTION fn_release_org_storage_quota(p_org_id UUID, p_bytes BIGINT)
RETURNS VOID
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
    v_caller_role TEXT;
BEGIN
    v_caller_role := NULLIF(NULLIF(current_setting('role', true), 'none'), '');
    IF v_caller_role IS NULL THEN
        v_caller_role := session_user;
    END IF;

    IF v_caller_role = 'tessera_app_role'
       AND (app_current_org_id() IS NULL OR p_org_id IS DISTINCT FROM app_current_org_id())
    THEN
        RAISE EXCEPTION 'ERR_ORG_CONTEXT_MISMATCH: release storage quota requires p_org_id = app_current_org_id()'
            USING ERRCODE = '42501';
    END IF;

    IF p_bytes IS NULL OR p_bytes <= 0 THEN
        RETURN;
    END IF;

    UPDATE organizations
    SET reserved_storage_bytes = GREATEST(0, reserved_storage_bytes - p_bytes),
        updated_at             = NOW()
    WHERE id = p_org_id;
END;
$$;

CREATE OR REPLACE FUNCTION fn_commit_org_storage_quota(p_org_id UUID, p_reserved_bytes BIGINT, p_actual_bytes BIGINT)
RETURNS BOOLEAN
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
    v_caller_role TEXT;
    v_row_count   INTEGER;
BEGIN
    v_caller_role := NULLIF(NULLIF(current_setting('role', true), 'none'), '');
    IF v_caller_role IS NULL THEN
        v_caller_role := session_user;
    END IF;

    IF v_caller_role = 'tessera_app_role'
       AND (app_current_org_id() IS NULL OR p_org_id IS DISTINCT FROM app_current_org_id())
    THEN
        RAISE EXCEPTION 'ERR_ORG_CONTEXT_MISMATCH: commit storage quota requires p_org_id = app_current_org_id()'
            USING ERRCODE = '42501';
    END IF;

    IF p_reserved_bytes IS NULL OR p_actual_bytes IS NULL
       OR p_reserved_bytes < 0 OR p_actual_bytes < 0
    THEN
        RETURN FALSE;
    END IF;

    UPDATE organizations
    SET reserved_storage_bytes = GREATEST(0, reserved_storage_bytes - p_reserved_bytes),
        storage_used_bytes     = storage_used_bytes + p_actual_bytes,
        updated_at             = NOW()
    WHERE id = p_org_id
      AND storage_used_bytes + p_actual_bytes
          + GREATEST(0, reserved_storage_bytes - p_reserved_bytes) <= storage_quota_bytes;

    GET DIAGNOSTICS v_row_count = ROW_COUNT;
    RETURN v_row_count = 1;
END;
$$;

REVOKE ALL ON FUNCTION fn_reserve_org_storage_quota(UUID, BIGINT) FROM PUBLIC;
REVOKE ALL ON FUNCTION fn_release_org_storage_quota(UUID, BIGINT) FROM PUBLIC;
REVOKE ALL ON FUNCTION fn_commit_org_storage_quota(UUID, BIGINT, BIGINT) FROM PUBLIC;

GRANT EXECUTE ON FUNCTION fn_reserve_org_storage_quota(UUID, BIGINT)
    TO tessera_app_role, tessera_worker_role;
GRANT EXECUTE ON FUNCTION fn_release_org_storage_quota(UUID, BIGINT)
    TO tessera_app_role, tessera_worker_role;
GRANT EXECUTE ON FUNCTION fn_commit_org_storage_quota(UUID, BIGINT, BIGINT)
    TO tessera_app_role, tessera_worker_role;

-- -----------------------------------------------------------------------------
-- 5. Password Reset, Refresh Context & TOTP Replay DB Functions
--    (`AUDIT-P1-03`, `AUDIT-P1-07`, `AUDIT-P1-14`, `SA1-16`)
-- -----------------------------------------------------------------------------
ALTER TABLE users ADD COLUMN IF NOT EXISTS totp_last_used_step BIGINT;

CREATE UNIQUE INDEX IF NOT EXISTS uq_users_email_lower ON users (lower(email));

-- Password reset request: email lookup without exposing full password hashes/secret columns
CREATE OR REPLACE FUNCTION fn_auth_lookup_for_password_reset(p_email TEXT)
RETURNS TABLE (
    id      UUID,
    status  user_status_enum
)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT u.id, u.status
    FROM users u
    WHERE lower(u.email) = lower(trim(p_email))
    LIMIT 1;
$$;

REVOKE ALL ON FUNCTION fn_auth_lookup_for_password_reset(TEXT) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_auth_lookup_for_password_reset(TEXT) TO tessera_app_role;

-- Password reset verify / refresh context status check by user id
CREATE OR REPLACE FUNCTION fn_auth_lookup_user_status_by_id(p_user_id UUID)
RETURNS TABLE (
    id      UUID,
    status  user_status_enum
)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT u.id, u.status
    FROM users u
    WHERE u.id = p_user_id
    LIMIT 1;
$$;

REVOKE ALL ON FUNCTION fn_auth_lookup_user_status_by_id(UUID) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_auth_lookup_user_status_by_id(UUID) TO tessera_app_role;

-- Password reset completion: ACTIVE-only atomic update and honest rows-affected result
CREATE OR REPLACE FUNCTION fn_auth_complete_password_reset(p_user_id UUID, p_password_hash TEXT)
RETURNS BOOLEAN
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
    v_row_count INTEGER;
BEGIN
    UPDATE users
    SET password_hash = p_password_hash,
        updated_at    = NOW()
    WHERE id = p_user_id
      AND status = 'ACTIVE';

    GET DIAGNOSTICS v_row_count = ROW_COUNT;
    RETURN v_row_count = 1;
END;
$$;

REVOKE ALL ON FUNCTION fn_auth_complete_password_reset(UUID, TEXT) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_auth_complete_password_reset(UUID, TEXT) TO tessera_app_role;

-- Atomic single-use TOTP step consumption (monotonic replay protection)
CREATE OR REPLACE FUNCTION fn_auth_consume_totp_step(p_user_id UUID, p_step BIGINT)
RETURNS BOOLEAN
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
    v_row_count INTEGER;
BEGIN
    UPDATE users
    SET totp_last_used_step = p_step,
        updated_at          = NOW()
    WHERE id = p_user_id
      AND (totp_last_used_step IS NULL OR totp_last_used_step < p_step);

    GET DIAGNOSTICS v_row_count = ROW_COUNT;
    RETURN v_row_count = 1;
END;
$$;

REVOKE ALL ON FUNCTION fn_auth_consume_totp_step(UUID, BIGINT) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_auth_consume_totp_step(UUID, BIGINT) TO tessera_app_role;

-- Refresh handler re-validates user status, org membership/role and approval capability
CREATE OR REPLACE FUNCTION fn_auth_lookup_refresh_context(p_user_id UUID, p_org_id UUID)
RETURNS TABLE (
    user_status         user_status_enum,
    org_role            org_role_enum,
    can_approve_release BOOLEAN,
    member_status       member_status_enum,
    totp_enabled        BOOLEAN
)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT
        u.status AS user_status,
        om.role AS org_role,
        COALESCE(
            (
                SELECT bool_or(wm.can_approve_release)
                FROM workspace_members wm
                WHERE wm.org_id = om.org_id
                  AND wm.user_id = om.user_id
                  AND wm.status = 'ACTIVE'
            ),
            FALSE
        ) AS can_approve_release,
        om.status AS member_status,
        u.totp_enabled
    FROM users u
    JOIN organization_members om
      ON om.user_id = u.id
     AND om.org_id = p_org_id
    WHERE u.id = p_user_id
    LIMIT 1;
$$;

REVOKE ALL ON FUNCTION fn_auth_lookup_refresh_context(UUID, UUID) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_auth_lookup_refresh_context(UUID, UUID) TO tessera_app_role;

-- -----------------------------------------------------------------------------
-- 6. Asset Version Immutability Hardening (`AUDIT-P1-11`)
--    - Validation status cannot change once it has left PENDING (no cycling).
--    - Initial metrics may only be written on PENDING -> VALIDATED by the worker.
-- -----------------------------------------------------------------------------
CREATE OR REPLACE FUNCTION fn_guard_asset_version_immutability()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
DECLARE
    v_allow_initial_metrics BOOLEAN;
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
       OR NEW.created_by IS DISTINCT FROM OLD.created_by
       OR NEW.created_at IS DISTINCT FROM OLD.created_at
    THEN
        RAISE EXCEPTION 'ERR_ASSET_VERSION_IMMUTABLE: Immutable source attributes of asset_versions cannot be modified (id=%)', OLD.id
            USING ERRCODE = 'P0001';
    END IF;

    -- Block VALIDATED/FAILED -> PENDING or any post-PENDING status cycling.
    IF OLD.validation_status <> 'PENDING'
       AND NEW.validation_status IS DISTINCT FROM OLD.validation_status
    THEN
        RAISE EXCEPTION 'ERR_ASSET_VERSION_IMMUTABLE: validation_status cannot change after leaving PENDING (id=%)', OLD.id
            USING ERRCODE = 'P0001';
    END IF;

    v_allow_initial_metrics := (
        OLD.validation_status = 'PENDING'
        AND NEW.validation_status = 'VALIDATED'
        AND current_user = 'tessera_worker_role'
    );

    IF NOT v_allow_initial_metrics AND (
        NEW.triangle_count IS DISTINCT FROM OLD.triangle_count
        OR NEW.vertex_count IS DISTINCT FROM OLD.vertex_count
        OR NEW.draw_calls IS DISTINCT FROM OLD.draw_calls
        OR NEW.max_texture_dimension IS DISTINCT FROM OLD.max_texture_dimension
        OR NEW.estimated_vram_mb IS DISTINCT FROM OLD.estimated_vram_mb
        OR NEW.has_skinning IS DISTINCT FROM OLD.has_skinning
        OR NEW.has_morph_targets IS DISTINCT FROM OLD.has_morph_targets
    ) THEN
        RAISE EXCEPTION 'ERR_ASSET_VERSION_IMMUTABLE: Asset metrics can only be set once on PENDING -> VALIDATED transition by tessera_worker_role (id=%)', OLD.id
            USING ERRCODE = 'P0001';
    END IF;

    NEW.updated_at := NOW();
    RETURN NEW;
END;
$$;

-- -----------------------------------------------------------------------------
-- 7. Locked-Branch Triggers & Release Approvals Immutability
--    (`AUDIT-P1-16`, `AUDIT-P1-20`)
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
    v_old_branch_id UUID;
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

    -- Allow terminal cleanup transitions on `asset_upload_sessions` even when
    -- the branch has been release-locked (prevents global reaper aborts), while
    -- forbidding changes to immutable upload identity/accounting columns.
    IF TG_TABLE_NAME = 'asset_upload_sessions' AND TG_OP = 'UPDATE' THEN
        IF NEW.status IN ('EXPIRED', 'FAILED')
           AND NEW.id IS NOT DISTINCT FROM OLD.id
           AND NEW.org_id IS NOT DISTINCT FROM OLD.org_id
           AND NEW.scene_id IS NOT DISTINCT FROM OLD.scene_id
           AND NEW.branch_id IS NOT DISTINCT FROM OLD.branch_id
           AND NEW.s3_multipart_upload_id IS NOT DISTINCT FROM OLD.s3_multipart_upload_id
           AND NEW.raw_storage_key IS NOT DISTINCT FROM OLD.raw_storage_key
           AND NEW.expected_size_bytes IS NOT DISTINCT FROM OLD.expected_size_bytes
           AND NEW.reserved_bytes IS NOT DISTINCT FROM OLD.reserved_bytes
        THEN
            RETURN NEW;
        END IF;
    END IF;

    -- Resolve target (org_id, scene_id, branch_id) for child write paths
    IF TG_OP = 'DELETE' THEN
        v_org_id := OLD.org_id;
        v_scene_id := OLD.scene_id;
    ELSE
        v_org_id := NEW.org_id;
        v_scene_id := NEW.scene_id;
    END IF;

    IF TG_TABLE_NAME = 'branch_merge_requests' THEN
        IF TG_OP = 'DELETE' THEN
            v_branch_id := OLD.target_branch_id;
        ELSE
            v_branch_id := NEW.target_branch_id;
        END IF;
    ELSIF TG_TABLE_NAME IN ('asset_artifacts', 'asset_processing_jobs') THEN
        -- Resolve branch via the owning asset version (authoritative for both).
        IF TG_OP = 'DELETE' THEN
            SELECT av.branch_id INTO v_branch_id
            FROM asset_versions av
            WHERE av.org_id = OLD.org_id
              AND av.scene_id = OLD.scene_id
              AND av.id = OLD.asset_version_id;
        ELSE
            SELECT av.branch_id INTO v_branch_id
            FROM asset_versions av
            WHERE av.org_id = NEW.org_id
              AND av.scene_id = NEW.scene_id
              AND av.id = NEW.asset_version_id;
        END IF;
    ELSE
        IF TG_OP = 'DELETE' THEN
            v_branch_id := OLD.branch_id;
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

    -- For asset-version-linked rows on UPDATE, also reject reassignment away
    -- from a release-locked source branch (OLD row).
    IF TG_OP = 'UPDATE'
       AND TG_TABLE_NAME IN ('asset_artifacts', 'asset_processing_jobs', 'asset_versions', 'release_approvals')
    THEN
        v_old_branch_id := OLD.branch_id;
        IF v_old_branch_id IS DISTINCT FROM v_branch_id THEN
            SELECT sb.is_release_locked
            INTO v_is_locked
            FROM scene_branches sb
            WHERE sb.org_id = OLD.org_id
              AND sb.scene_id = OLD.scene_id
              AND sb.id = v_old_branch_id;

            IF COALESCE(v_is_locked, FALSE) THEN
                RAISE EXCEPTION 'ERR_BRANCH_RELEASE_LOCKED: Write operation % on % rejected because source branch % is release-locked',
                    TG_OP, TG_TABLE_NAME, v_old_branch_id
                    USING ERRCODE = 'P0001';
            END IF;
        END IF;
    END IF;

    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END;
$$;

-- Path 3: asset_versions now guarded on INSERT, UPDATE and DELETE
DROP TRIGGER IF EXISTS trg_guard_locked_asset_versions ON asset_versions;
CREATE TRIGGER trg_guard_locked_asset_versions
    BEFORE INSERT OR UPDATE OR DELETE ON asset_versions
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_locked_branch_mutations();

-- Path 4: asset_artifacts
DROP TRIGGER IF EXISTS trg_guard_locked_asset_artifacts ON asset_artifacts;
CREATE TRIGGER trg_guard_locked_asset_artifacts
    BEFORE INSERT OR UPDATE OR DELETE ON asset_artifacts
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_locked_branch_mutations();

-- Path 5: asset_processing_jobs
DROP TRIGGER IF EXISTS trg_guard_locked_asset_processing_jobs ON asset_processing_jobs;
CREATE TRIGGER trg_guard_locked_asset_processing_jobs
    BEFORE INSERT OR UPDATE OR DELETE ON asset_processing_jobs
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_locked_branch_mutations();

-- Path 6: release_approvals locked-branch guard (INSERT happens before lock flip)
DROP TRIGGER IF EXISTS trg_guard_locked_release_approvals ON release_approvals;
CREATE TRIGGER trg_guard_locked_release_approvals
    BEFORE INSERT OR UPDATE OR DELETE ON release_approvals
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_locked_branch_mutations();

-- Release approvals are WORM sign-off records: forbid UPDATE/DELETE at both
-- privilege and trigger layers.
CREATE OR REPLACE FUNCTION fn_guard_release_approvals_immutability()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'ERR_RELEASE_APPROVAL_IMMUTABLE: % on release_approvals is permanently forbidden', TG_OP
        USING ERRCODE = '42501';
END;
$$;

DROP TRIGGER IF EXISTS trg_guard_release_approvals_immutability ON release_approvals;
CREATE TRIGGER trg_guard_release_approvals_immutability
    BEFORE UPDATE OR DELETE ON release_approvals
    FOR EACH ROW
    EXECUTE FUNCTION fn_guard_release_approvals_immutability();

REVOKE UPDATE, DELETE ON release_approvals FROM tessera_app_role, tessera_worker_role;

-- -----------------------------------------------------------------------------
-- 8. Guest Asset Lookup Hardening (`AUDIT-P1-10`, `AUDIT-P2-18`)
-- -----------------------------------------------------------------------------
CREATE OR REPLACE FUNCTION fn_lookup_guest_branch_asset(p_token_hash CHAR(64), p_branch_id UUID)
RETURNS TABLE (
    raw_storage_key     TEXT,
    derived_storage_key TEXT
)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT
        av.raw_storage_key,
        (
            SELECT aa.storage_key
            FROM asset_artifacts aa
            WHERE aa.org_id = av.org_id
              AND aa.asset_version_id = av.id
              AND aa.artifact_type IN ('MESHOPT_GLB', 'DRACO_GLB')
            ORDER BY CASE aa.artifact_type WHEN 'MESHOPT_GLB' THEN 0 ELSE 1 END,
                     aa.created_at ASC
            LIMIT 1
        ) AS derived_storage_key
    FROM guest_share_links g
    JOIN scene_branches b
      ON b.org_id = g.org_id
     AND b.scene_id = g.scene_id
     AND b.id = g.branch_id
    JOIN asset_versions av
      ON av.org_id = b.org_id
     AND av.scene_id = b.scene_id
     AND av.branch_id = b.id
     AND av.id = b.active_asset_version_id
    WHERE g.token_hash = p_token_hash
      AND g.branch_id = p_branch_id
      AND g.revoked_at IS NULL
      AND g.expires_at > NOW()
      AND g.view_count < g.max_views
    LIMIT 1;
$$;

REVOKE ALL ON FUNCTION fn_lookup_guest_branch_asset(CHAR(64), UUID) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_lookup_guest_branch_asset(CHAR(64), UUID) TO tessera_app_role;

-- Resolves the asset for a single-use Redis ticket minted during
-- `fn_redeem_guest_share_link`; intentionally allows the final allowed view
-- (`view_count == max_views`) because the ticket itself is single-use.
CREATE OR REPLACE FUNCTION fn_lookup_guest_branch_asset_by_link_id(p_link_id UUID, p_branch_id UUID)
RETURNS TABLE (
    raw_storage_key     TEXT,
    derived_storage_key TEXT
)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT
        av.raw_storage_key,
        (
            SELECT aa.storage_key
            FROM asset_artifacts aa
            WHERE aa.org_id = av.org_id
              AND aa.asset_version_id = av.id
              AND aa.artifact_type IN ('MESHOPT_GLB', 'DRACO_GLB')
            ORDER BY CASE aa.artifact_type WHEN 'MESHOPT_GLB' THEN 0 ELSE 1 END,
                     aa.created_at ASC
            LIMIT 1
        ) AS derived_storage_key
    FROM guest_share_links g
    JOIN scene_branches b
      ON b.org_id = g.org_id
     AND b.scene_id = g.scene_id
     AND b.id = g.branch_id
    JOIN asset_versions av
      ON av.org_id = b.org_id
     AND av.scene_id = b.scene_id
     AND av.branch_id = b.id
     AND av.id = b.active_asset_version_id
    WHERE g.id = p_link_id
      AND g.branch_id = p_branch_id
      AND g.revoked_at IS NULL
      AND g.expires_at > NOW()
    LIMIT 1;
$$;

REVOKE ALL ON FUNCTION fn_lookup_guest_branch_asset_by_link_id(UUID, UUID) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_lookup_guest_branch_asset_by_link_id(UUID, UUID) TO tessera_app_role;
