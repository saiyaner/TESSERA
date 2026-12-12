-- =============================================================================
-- TESSERA v3.1 — Migration 0006
-- FORCE ROW LEVEL SECURITY (22 Tenant Tables + `users` + `audit_logs`)
-- and Least-Privilege Role Grants / Audit Revocations (`AC-03`, `AC-02`)
-- =============================================================================

-- -----------------------------------------------------------------------------
-- 1. Safe Session Context Helpers (return NULL when unset -> 0 rows under RLS)
-- -----------------------------------------------------------------------------
CREATE OR REPLACE FUNCTION app_current_org_id()
RETURNS UUID
LANGUAGE sql
STABLE
AS $$
    SELECT NULLIF(current_setting('app.current_org_id', true), '')::UUID;
$$;

CREATE OR REPLACE FUNCTION app_current_user_id()
RETURNS UUID
LANGUAGE sql
STABLE
AS $$
    SELECT NULLIF(current_setting('app.current_user_id', true), '')::UUID;
$$;

-- -----------------------------------------------------------------------------
-- 2. Enable & FORCE ROW LEVEL SECURITY on `users` + All 22 Tenant Tables
-- -----------------------------------------------------------------------------

-- Global `users` table: self-access or peer visibility within active organization
ALTER TABLE users ENABLE ROW LEVEL SECURITY;
ALTER TABLE users FORCE ROW LEVEL SECURITY;

CREATE POLICY users_select_self_or_org_peer ON users
    FOR SELECT
    TO tessera_app_role, tessera_worker_role
    USING (
        id = app_current_user_id()
        OR EXISTS (
            SELECT 1
            FROM organization_members om
            WHERE om.user_id = users.id
              AND om.org_id = app_current_org_id()
        )
    );

CREATE POLICY users_insert_registration ON users
    FOR INSERT
    TO tessera_app_role
    WITH CHECK (
        app_current_user_id() IS NULL OR id = app_current_user_id()
    );

CREATE POLICY users_update_self ON users
    FOR UPDATE
    TO tessera_app_role
    USING (id = app_current_user_id())
    WITH CHECK (id = app_current_user_id());

-- Tenant Table #1: `organizations` (keyed by `id = app_current_org_id()`)
ALTER TABLE organizations ENABLE ROW LEVEL SECURITY;
ALTER TABLE organizations FORCE ROW LEVEL SECURITY;

CREATE POLICY organizations_tenant_isolation ON organizations
    FOR ALL
    TO tessera_app_role, tessera_worker_role
    USING (id = app_current_org_id())
    WITH CHECK (id = app_current_org_id());

CREATE POLICY organizations_auditor_select ON organizations
    FOR SELECT
    TO tessera_auditor_role
    USING (id = app_current_org_id());

-- Tenant Tables #2–#21: Uniform `org_id = app_current_org_id()` isolation
DO $$
DECLARE
    v_tbl TEXT;
    v_tenant_tables TEXT[] := ARRAY[
        'organization_members',
        'workspaces',
        'workspace_members',
        'scenes',
        'scene_branches',
        'guest_share_links',
        'asset_upload_sessions',
        'asset_versions',
        'asset_artifacts',
        'asset_processing_jobs',
        'crdt_snapshots',
        'crdt_update_log',
        'scene_node_locks',
        'branch_merge_requests',
        'spatial_annotations',
        'annotation_comments',
        'release_approvals',
        'outbox_events',
        'audit_chain_heads',
        'audit_hash_checkpoints'
    ];
BEGIN
    FOREACH v_tbl IN ARRAY v_tenant_tables LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', v_tbl);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', v_tbl);
        EXECUTE format(
            'CREATE POLICY %I ON %I FOR ALL TO tessera_app_role, tessera_worker_role USING (org_id = app_current_org_id()) WITH CHECK (org_id = app_current_org_id())',
            v_tbl || '_tenant_isolation',
            v_tbl
        );
    END LOOP;
END
$$;

-- Auditor read/checkpoint policies on `audit_chain_heads` & `audit_hash_checkpoints`
CREATE POLICY audit_chain_heads_auditor_select ON audit_chain_heads
    FOR SELECT
    TO tessera_auditor_role
    USING (org_id = app_current_org_id());

CREATE POLICY audit_hash_checkpoints_auditor_select ON audit_hash_checkpoints
    FOR SELECT
    TO tessera_auditor_role
    USING (org_id = app_current_org_id());

CREATE POLICY audit_hash_checkpoints_auditor_insert ON audit_hash_checkpoints
    FOR INSERT
    TO tessera_auditor_role
    WITH CHECK (org_id = app_current_org_id());

-- Tenant Table #22: `audit_logs` (Append-only RLS: SELECT + INSERT only, zero UPDATE/DELETE policies)
ALTER TABLE audit_logs ENABLE ROW LEVEL SECURITY;
ALTER TABLE audit_logs FORCE ROW LEVEL SECURITY;

CREATE POLICY audit_logs_tenant_select ON audit_logs
    FOR SELECT
    TO tessera_app_role, tessera_worker_role, tessera_auditor_role
    USING (org_id = app_current_org_id());

CREATE POLICY audit_logs_tenant_insert ON audit_logs
    FOR INSERT
    TO tessera_app_role, tessera_worker_role
    WITH CHECK (org_id = app_current_org_id());

-- -----------------------------------------------------------------------------
-- 3. Least-Privilege Role Grants & Immutable Audit Revocations
-- -----------------------------------------------------------------------------
GRANT USAGE ON SCHEMA public TO tessera_app_role, tessera_worker_role, tessera_auditor_role;

GRANT USAGE, SELECT ON SEQUENCE node_lock_fencing_seq, audit_log_seq
    TO tessera_app_role, tessera_worker_role;

GRANT EXECUTE ON FUNCTION app_current_org_id(), app_current_user_id()
    TO tessera_app_role, tessera_worker_role, tessera_auditor_role;

-- `tessera_app_role`: runtime application role (sync-server)
GRANT SELECT, INSERT, UPDATE, DELETE ON
    users,
    organizations,
    organization_members,
    workspaces,
    workspace_members,
    scenes,
    scene_branches,
    guest_share_links,
    asset_upload_sessions,
    asset_versions,
    asset_artifacts,
    asset_processing_jobs,
    crdt_snapshots,
    crdt_update_log,
    scene_node_locks,
    branch_merge_requests,
    spatial_annotations,
    annotation_comments,
    release_approvals,
    outbox_events
TO tessera_app_role;

GRANT SELECT, INSERT ON audit_logs TO tessera_app_role;
GRANT SELECT ON audit_chain_heads, audit_hash_checkpoints TO tessera_app_role;

-- `tessera_worker_role`: out-of-process worker role (asset-worker)
GRANT SELECT ON
    users,
    organizations,
    organization_members,
    workspaces,
    scenes,
    scene_branches,
    asset_upload_sessions,
    audit_chain_heads
TO tessera_worker_role;

GRANT SELECT, INSERT, UPDATE ON
    asset_versions,
    asset_artifacts,
    asset_processing_jobs,
    crdt_snapshots,
    outbox_events,
    audit_hash_checkpoints
TO tessera_worker_role;

GRANT SELECT, INSERT, UPDATE, DELETE ON scene_node_locks TO tessera_worker_role;
GRANT SELECT, INSERT ON audit_logs TO tessera_worker_role;

-- `tessera_auditor_role`: read-only verifier + WORM Merkle checkpoint writer
GRANT SELECT ON
    organizations,
    audit_logs,
    audit_chain_heads,
    audit_hash_checkpoints
TO tessera_auditor_role;

GRANT INSERT ON audit_hash_checkpoints TO tessera_auditor_role;

-- Explicit Immutability Revocations on Audit Tables & Partitions
REVOKE UPDATE, DELETE, TRUNCATE ON audit_logs
    FROM PUBLIC, tessera_app_role, tessera_worker_role, tessera_auditor_role;

REVOKE UPDATE, DELETE, TRUNCATE ON
    audit_logs_2026_q1,
    audit_logs_2026_q2,
    audit_logs_2026_q3,
    audit_logs_2026_q4,
    audit_logs_2027_q1,
    audit_logs_2027_q2,
    audit_logs_2027_q3,
    audit_logs_2027_q4,
    audit_logs_default
    FROM PUBLIC, tessera_app_role, tessera_worker_role, tessera_auditor_role;

REVOKE DELETE, TRUNCATE ON audit_chain_heads, audit_hash_checkpoints
    FROM PUBLIC, tessera_app_role, tessera_worker_role, tessera_auditor_role;
