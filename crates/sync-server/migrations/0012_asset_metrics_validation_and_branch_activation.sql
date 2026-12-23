-- =============================================================================
-- TESSERA — Migration 0012
-- 1. Soft-archive column on `scenes` (`archived_at`) to preserve audit/asset FKs
-- 2. One-time server-validated asset metrics write (PENDING -> VALIDATED)
-- 3. Least-privilege worker grant to activate `scene_branches.active_asset_version_id`
-- 4. Anonymous guest share link asset lookup (`fn_lookup_guest_branch_asset`)
-- =============================================================================

-- 1. Soft-archive support on scenes
ALTER TABLE scenes
    ADD COLUMN IF NOT EXISTS archived_at TIMESTAMPTZ;

CREATE INDEX IF NOT EXISTS idx_scenes_org_active
    ON scenes (org_id, workspace_id, created_at DESC)
    WHERE archived_at IS NULL;

-- 2. Allow geometry/VRAM metrics to be recorded EXACTLY ONCE during
--    `validation_status: PENDING -> VALIDATED` (closes the +25% override bypass),
--    while keeping all other source fields and post-VALIDATED metrics permanently immutable.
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

    v_allow_initial_metrics := (
        OLD.validation_status = 'PENDING'
        AND NEW.validation_status = 'VALIDATED'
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
        RAISE EXCEPTION 'ERR_ASSET_VERSION_IMMUTABLE: Asset metrics can only be set once on PENDING -> VALIDATED transition (id=%)', OLD.id
            USING ERRCODE = 'P0001';
    END IF;

    NEW.updated_at := NOW();
    RETURN NEW;
END;
$$;

-- 3. Grant worker least-privilege column update to activate branch asset after SERVER_VALIDATE
GRANT UPDATE (active_asset_version_id, updated_at) ON scene_branches TO tessera_worker_role;

-- 4. Guest share link asset resolver for anonymous `GET /api/v1/guest-reviews/branches/{bid}/asset?token=...`
CREATE OR REPLACE FUNCTION fn_lookup_guest_branch_asset(
    p_token_hash CHAR(64),
    p_branch_id  UUID
)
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
              AND aa.artifact_type = 'MESHOPT_GLB'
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
      AND g.view_count <= g.max_views
    LIMIT 1;
$$;

REVOKE ALL ON FUNCTION fn_lookup_guest_branch_asset(CHAR(64), UUID) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_lookup_guest_branch_asset(CHAR(64), UUID) TO tessera_app_role;
