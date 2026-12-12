-- =============================================================================
-- TESSERA v3.1 — Migration 0007
-- `scene_branches.last_crdt_sequence`, Bounded Override Reason >= 20 chars,
-- and Least-Privilege Auth / Guest Redemption Functions under FORCE RLS
-- =============================================================================

-- 1. Authoritative contiguous CRDT sequence counter per branch (Step 6 of WS Hub)
ALTER TABLE scene_branches
    ADD COLUMN IF NOT EXISTS last_crdt_sequence BIGINT NOT NULL DEFAULT 0;

ALTER TABLE scene_branches
    DROP CONSTRAINT IF EXISTS chk_scene_branches_last_crdt_seq_non_negative;

ALTER TABLE scene_branches
    ADD CONSTRAINT chk_scene_branches_last_crdt_seq_non_negative
    CHECK (last_crdt_sequence >= 0);

-- 2. Tighten Bounded Budget Override reason length to >= 20 characters
ALTER TABLE asset_versions
    DROP CONSTRAINT IF EXISTS chk_asset_versions_bounded_override;

ALTER TABLE asset_versions
    ADD CONSTRAINT chk_asset_versions_bounded_override CHECK (
        (budget_override_pct IS NULL AND budget_override_reason IS NULL AND budget_override_by IS NULL)
        OR (
            budget_override_pct > 0
            AND budget_override_pct <= 25.00
            AND budget_override_reason IS NOT NULL
            AND length(trim(budget_override_reason)) >= 20
            AND budget_override_by IS NOT NULL
        )
    );

-- 3. Controlled login lookup function so `tessera_app_role` can authenticate by email
--    without weakening `FORCE ROW LEVEL SECURITY` on `users`.
CREATE OR REPLACE FUNCTION fn_auth_lookup_user_by_email(p_email TEXT)
RETURNS TABLE (
    id              UUID,
    email           TEXT,
    display_name    TEXT,
    password_hash   TEXT,
    totp_secret_enc BYTEA,
    totp_enabled    BOOLEAN,
    status          user_status_enum,
    created_at      TIMESTAMPTZ
)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT u.id, u.email, u.display_name, u.password_hash,
           u.totp_secret_enc, u.totp_enabled, u.status, u.created_at
    FROM users u
    WHERE lower(u.email) = lower(trim(p_email))
    LIMIT 1;
$$;

REVOKE ALL ON FUNCTION fn_auth_lookup_user_by_email(TEXT) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_auth_lookup_user_by_email(TEXT) TO tessera_app_role;

-- 4. Atomic Guest Share Link redemption (`view_count = view_count + 1` where valid)
--    using SHA-256 token hash only; preserves FORCE RLS isolation across tenants.
CREATE OR REPLACE FUNCTION fn_redeem_guest_share_link(p_token_hash CHAR(64))
RETURNS TABLE (
    id                  UUID,
    org_id              UUID,
    scene_id            UUID,
    branch_id           UUID,
    scene_name          TEXT,
    branch_name         TEXT,
    watermark_text      TEXT,
    allow_commenting    BOOLEAN,
    max_views           INTEGER,
    view_count          INTEGER,
    expires_at          TIMESTAMPTZ
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
BEGIN
    RETURN QUERY
    WITH updated AS (
        UPDATE guest_share_links g
        SET view_count = g.view_count + 1
        WHERE g.token_hash = p_token_hash
          AND g.revoked_at IS NULL
          AND g.expires_at > NOW()
          AND g.view_count < g.max_views
        RETURNING g.*
    )
    SELECT
        u.id,
        u.org_id,
        u.scene_id,
        u.branch_id,
        s.name AS scene_name,
        b.name AS branch_name,
        u.watermark_text,
        u.allow_commenting,
        u.max_views,
        u.view_count,
        u.expires_at
    FROM updated u
    JOIN scenes s ON s.org_id = u.org_id AND s.id = u.scene_id
    JOIN scene_branches b ON b.org_id = u.org_id AND b.scene_id = u.scene_id AND b.id = u.branch_id;
END;
$$;

REVOKE ALL ON FUNCTION fn_redeem_guest_share_link(CHAR(64)) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_redeem_guest_share_link(CHAR(64)) TO tessera_app_role;
