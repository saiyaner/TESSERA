-- =============================================================================
-- TESSERA v3.1 — Migration 0002
-- Core Identity, Organization, Workspace, Scene, Branch, & Guest Link Entities
-- (Entities 1–8 of 23)
-- =============================================================================

-- 1. users (Global identity table; protected by dedicated self/org-peer RLS)
CREATE TABLE users (
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    email               TEXT NOT NULL UNIQUE,
    display_name        TEXT NOT NULL,
    password_hash       TEXT NOT NULL,
    totp_secret_enc     BYTEA,
    totp_enabled        BOOLEAN NOT NULL DEFAULT FALSE,
    totp_verified_at    TIMESTAMPTZ,
    status              user_status_enum NOT NULL DEFAULT 'ACTIVE',
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT chk_users_totp_consistency
        CHECK (NOT totp_enabled OR totp_secret_enc IS NOT NULL)
);

-- 2. organizations (Tenant root #1 of 22 RLS tenant tables)
CREATE TABLE organizations (
    id                      UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name                    TEXT NOT NULL,
    slug                    TEXT NOT NULL UNIQUE,
    tier                    org_tier_enum NOT NULL DEFAULT 'PRO',
    status                  org_status_enum NOT NULL DEFAULT 'ACTIVE',
    storage_quota_bytes     BIGINT NOT NULL DEFAULT 107374182400, -- 100 GiB
    storage_used_bytes      BIGINT NOT NULL DEFAULT 0,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT chk_orgs_storage_bounds
        CHECK (storage_quota_bytes > 0 AND storage_used_bytes >= 0)
);

-- 3. organization_members (Tenant table #2)
CREATE TABLE organization_members (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id          UUID NOT NULL REFERENCES organizations(id) ON DELETE RESTRICT,
    user_id         UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    role            org_role_enum NOT NULL DEFAULT 'MEMBER',
    status          member_status_enum NOT NULL DEFAULT 'ACTIVE',
    invited_by      UUID REFERENCES users(id) ON DELETE SET NULL,
    joined_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_org_members_org_user UNIQUE (org_id, user_id),
    CONSTRAINT uq_org_members_org_id UNIQUE (org_id, id)
);

-- 4. workspaces (Tenant table #3)
CREATE TABLE workspaces (
    id                      UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id                  UUID NOT NULL REFERENCES organizations(id) ON DELETE RESTRICT,
    name                    TEXT NOT NULL,
    slug                    TEXT NOT NULL,
    default_max_poly_budget INTEGER NOT NULL DEFAULT 150000,
    default_max_vram_mb     INTEGER NOT NULL DEFAULT 128,
    default_max_draw_calls  INTEGER NOT NULL DEFAULT 120,
    default_max_texture_res INTEGER NOT NULL DEFAULT 2048,
    created_by              UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_workspaces_org_slug UNIQUE (org_id, slug),
    CONSTRAINT uq_workspaces_org_id UNIQUE (org_id, id),
    CONSTRAINT chk_workspaces_budgets_positive CHECK (
        default_max_poly_budget > 0
        AND default_max_vram_mb > 0
        AND default_max_draw_calls > 0
        AND default_max_texture_res > 0
    )
);

-- 5. workspace_members (Tenant table #4)
CREATE TABLE workspace_members (
    id                      UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id                  UUID NOT NULL,
    workspace_id            UUID NOT NULL,
    user_id                 UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    role                    workspace_role_enum NOT NULL DEFAULT 'TECH_ARTIST',
    can_approve_release     BOOLEAN NOT NULL DEFAULT FALSE,
    status                  member_status_enum NOT NULL DEFAULT 'ACTIVE',
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_workspace_members_ws_user UNIQUE (org_id, workspace_id, user_id),
    CONSTRAINT fk_workspace_members_workspace
        FOREIGN KEY (org_id, workspace_id)
        REFERENCES workspaces(org_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT fk_workspace_members_org_member
        FOREIGN KEY (org_id, user_id)
        REFERENCES organization_members(org_id, user_id)
        ON DELETE RESTRICT
);

-- 6. scenes (Tenant table #5)
CREATE TABLE scenes (
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id              UUID NOT NULL,
    workspace_id        UUID NOT NULL,
    name                TEXT NOT NULL,
    slug                TEXT NOT NULL,
    description         TEXT,
    max_poly_budget     INTEGER NOT NULL DEFAULT 150000,
    max_vram_mb         INTEGER NOT NULL DEFAULT 128,
    max_draw_calls      INTEGER NOT NULL DEFAULT 120,
    max_texture_res     INTEGER NOT NULL DEFAULT 2048,
    created_by          UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_scenes_workspace_slug UNIQUE (org_id, workspace_id, slug),
    CONSTRAINT uq_scenes_org_id UNIQUE (org_id, id),
    CONSTRAINT fk_scenes_workspace
        FOREIGN KEY (org_id, workspace_id)
        REFERENCES workspaces(org_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT chk_scenes_budgets_positive CHECK (
        max_poly_budget > 0
        AND max_vram_mb > 0
        AND max_draw_calls > 0
        AND max_texture_res > 0
    )
);

-- 7. scene_branches (Tenant table #6)
--    Composite FKs for base_snapshot_id, head_snapshot_id, and active_asset_version_id
--    are attached in migration 0003 after crdt_snapshots & asset_versions exist.
CREATE TABLE scene_branches (
    id                          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id                      UUID NOT NULL,
    scene_id                    UUID NOT NULL,
    name                        TEXT NOT NULL,
    is_main                     BOOLEAN NOT NULL DEFAULT FALSE,
    parent_branch_id            UUID,
    base_snapshot_id            UUID,
    head_snapshot_id            UUID,
    active_asset_version_id     UUID,
    status                      branch_status_enum NOT NULL DEFAULT 'OPEN',
    review_status               review_status_enum NOT NULL DEFAULT 'WIP',
    is_release_locked           BOOLEAN NOT NULL DEFAULT FALSE,
    release_locked_at           TIMESTAMPTZ,
    created_by                  UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    created_at                  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at                  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_scene_branches_scene_name UNIQUE (org_id, scene_id, name),
    CONSTRAINT uq_scene_branches_org_scene_id UNIQUE (org_id, scene_id, id),
    CONSTRAINT uq_scene_branches_org_id UNIQUE (org_id, id),
    CONSTRAINT fk_scene_branches_scene
        FOREIGN KEY (org_id, scene_id)
        REFERENCES scenes(org_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT fk_scene_branches_parent
        FOREIGN KEY (org_id, scene_id, parent_branch_id)
        REFERENCES scene_branches(org_id, scene_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT chk_scene_branches_no_self_parent
        CHECK (parent_branch_id IS NULL OR parent_branch_id <> id),
    CONSTRAINT chk_scene_branches_lock_timestamp
        CHECK (NOT is_release_locked OR release_locked_at IS NOT NULL)
);

-- 8. guest_share_links (Tenant table #7)
CREATE TABLE guest_share_links (
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id              UUID NOT NULL,
    scene_id            UUID NOT NULL,
    branch_id           UUID NOT NULL,
    token_hash          CHAR(64) NOT NULL UNIQUE,
    label               TEXT NOT NULL,
    watermark_text      TEXT NOT NULL,
    allow_commenting    BOOLEAN NOT NULL DEFAULT FALSE,
    max_views           INTEGER NOT NULL DEFAULT 50,
    view_count          INTEGER NOT NULL DEFAULT 0,
    expires_at          TIMESTAMPTZ NOT NULL,
    revoked_at          TIMESTAMPTZ,
    created_by          UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_guest_share_links_org_branch_id UNIQUE (org_id, scene_id, branch_id, id),
    CONSTRAINT uq_guest_share_links_org_id UNIQUE (org_id, id),
    CONSTRAINT fk_guest_share_links_branch
        FOREIGN KEY (org_id, scene_id, branch_id)
        REFERENCES scene_branches(org_id, scene_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT chk_guest_share_links_views
        CHECK (max_views > 0 AND view_count >= 0 AND view_count <= max_views)
);
