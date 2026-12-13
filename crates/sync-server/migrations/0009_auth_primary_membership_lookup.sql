-- =============================================================================
-- TESSERA v3.1 — Migration 0009
-- Least-privilege primary organization membership lookup during login under FORCE RLS
-- =============================================================================

CREATE OR REPLACE FUNCTION fn_auth_lookup_primary_org(p_user_id UUID)
RETURNS TABLE (
    org_id              UUID,
    org_role            org_role_enum,
    can_approve_release BOOLEAN
)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT
        om.org_id,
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
        ) AS can_approve_release
    FROM organization_members om
    WHERE om.user_id = p_user_id
      AND om.status = 'ACTIVE'
    ORDER BY om.joined_at ASC
    LIMIT 1;
$$;

REVOKE ALL ON FUNCTION fn_auth_lookup_primary_org(UUID) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_auth_lookup_primary_org(UUID) TO tessera_app_role;
