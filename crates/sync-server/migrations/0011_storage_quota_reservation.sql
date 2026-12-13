-- =============================================================================
-- TESSERA v3.1 — Migration 0011
-- Atomic Storage Quota Reservation (`reserved_storage_bytes`) & Idempotent
-- Release on Upload Expiry / Failure / Completion
-- =============================================================================

-- 1. Add `reserved_storage_bytes` to `organizations` with strict upper-bound check
ALTER TABLE organizations
    ADD COLUMN IF NOT EXISTS reserved_storage_bytes BIGINT NOT NULL DEFAULT 0;

ALTER TABLE organizations
    DROP CONSTRAINT IF EXISTS chk_orgs_reserved_storage_bounds;

ALTER TABLE organizations
    ADD CONSTRAINT chk_orgs_reserved_storage_bounds
    CHECK (
        reserved_storage_bytes >= 0
        AND storage_used_bytes + reserved_storage_bytes <= storage_quota_bytes
    );

-- 2. Track exact reserved bytes & single-release marker per upload session
ALTER TABLE asset_upload_sessions
    ADD COLUMN IF NOT EXISTS reserved_bytes BIGINT NOT NULL DEFAULT 0;

ALTER TABLE asset_upload_sessions
    DROP CONSTRAINT IF EXISTS chk_upload_sessions_reserved_non_negative;

ALTER TABLE asset_upload_sessions
    ADD CONSTRAINT chk_upload_sessions_reserved_non_negative
    CHECK (reserved_bytes >= 0);

ALTER TABLE asset_upload_sessions
    ADD COLUMN IF NOT EXISTS reservation_released_at TIMESTAMPTZ;

-- 3. Upgrade expired session cleaner to idempotently release `reserved_storage_bytes`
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
        WHERE s.status IN ('INITIATED', 'UPLOADING')
          AND s.expires_at <= NOW()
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
GRANT EXECUTE ON FUNCTION fn_claim_expired_upload_sessions(INTEGER) TO tessera_app_role, tessera_worker_role;
