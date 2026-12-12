-- =============================================================================
-- TESSERA v3.1 — Migration 0004
-- B-Tree Multi-Tenant Indexes & 7 High-Selectivity Partial Indexes
-- =============================================================================

-- -----------------------------------------------------------------------------
-- 1. Required Partial Indexes (7)
-- -----------------------------------------------------------------------------

-- Enforce at most one `main` branch per scene within an organization
CREATE UNIQUE INDEX uq_partial_scenes_single_main_branch
    ON scene_branches (org_id, scene_id)
    WHERE is_main = TRUE;

-- Fast SKIP LOCKED worker claim scan over queued jobs ordered by priority & retry time
CREATE INDEX idx_partial_jobs_runnable
    ON asset_processing_jobs (priority DESC, next_retry_at ASC, created_at ASC)
    WHERE status = 'QUEUED';

-- Fast Job Reaper scan for crashed/timed-out workers whose 45s lease expired
CREATE INDEX idx_partial_jobs_expired_leases
    ON asset_processing_jobs (lease_expires_at ASC)
    WHERE status = 'RUNNING';

-- Fast Transactional Outbox publisher scan for undispatched events
CREATE INDEX idx_partial_outbox_pending
    ON outbox_events (next_retry_at ASC, created_at ASC)
    WHERE status IN ('PENDING', 'FAILED');

-- Fast Pre-Release Gate #4 evaluation (must have 0 open/in-progress BLOCKER pins)
CREATE INDEX idx_partial_annotations_open_blockers
    ON spatial_annotations (org_id, scene_id, branch_id)
    WHERE severity = 'BLOCKER' AND status IN ('OPEN', 'IN_PROGRESS');

-- Fast Lock Reaper scan for expired active node leases (runs every 3s)
CREATE INDEX idx_partial_node_locks_expires
    ON scene_node_locks (expires_at ASC, org_id, branch_id)
    WHERE released_at IS NULL;

-- Fast cleanup scan for expired multipart upload sessions (1h TTL)
CREATE INDEX idx_partial_upload_sessions_expiring
    ON asset_upload_sessions (expires_at ASC)
    WHERE status IN ('INITIATED', 'UPLOADING');

-- -----------------------------------------------------------------------------
-- 2. Tenant-Scoped B-Tree Indexes (leading `org_id` for RLS predicate pushdown)
-- -----------------------------------------------------------------------------

CREATE INDEX idx_org_members_user_id
    ON organization_members (user_id, org_id);

CREATE INDEX idx_workspace_members_user_org
    ON workspace_members (org_id, user_id, workspace_id);

CREATE INDEX idx_scenes_org_workspace
    ON scenes (org_id, workspace_id, created_at DESC);

CREATE INDEX idx_scene_branches_org_scene_status
    ON scene_branches (org_id, scene_id, status, review_status);

CREATE INDEX idx_scene_branches_parent
    ON scene_branches (org_id, scene_id, parent_branch_id)
    WHERE parent_branch_id IS NOT NULL;

CREATE INDEX idx_guest_share_links_org_branch
    ON guest_share_links (org_id, scene_id, branch_id)
    WHERE revoked_at IS NULL;

CREATE INDEX idx_asset_versions_org_branch_created
    ON asset_versions (org_id, scene_id, branch_id, created_at DESC);

CREATE INDEX idx_asset_artifacts_org_version
    ON asset_artifacts (org_id, asset_version_id, artifact_type);

CREATE INDEX idx_asset_jobs_org_version_status
    ON asset_processing_jobs (org_id, asset_version_id, status);

CREATE INDEX idx_crdt_snapshots_org_branch_seq
    ON crdt_snapshots (org_id, scene_id, branch_id, branch_sequence DESC);

CREATE INDEX idx_crdt_update_log_org_branch_seq
    ON crdt_update_log (org_id, scene_id, branch_id, branch_sequence ASC);

CREATE INDEX idx_scene_node_locks_holder
    ON scene_node_locks (org_id, holder_user_id, holder_session_id);

CREATE INDEX idx_branch_merge_requests_target_open
    ON branch_merge_requests (org_id, scene_id, target_branch_id)
    WHERE status IN ('OPEN', 'CONFLICT_DETECTED', 'READY_TO_MERGE');

CREATE INDEX idx_spatial_annotations_org_branch_status
    ON spatial_annotations (org_id, scene_id, branch_id, status, severity);

CREATE INDEX idx_annotation_comments_org_annotation
    ON annotation_comments (org_id, annotation_id, created_at ASC);

CREATE INDEX idx_release_approvals_org_branch_created
    ON release_approvals (org_id, scene_id, branch_id, created_at DESC);

CREATE INDEX idx_outbox_events_org_aggregate
    ON outbox_events (org_id, aggregate_type, aggregate_id, created_at DESC);

CREATE INDEX idx_audit_checkpoints_org_end_seq
    ON audit_hash_checkpoints (org_id, end_chain_sequence DESC);

CREATE INDEX idx_audit_logs_org_created_desc
    ON audit_logs (org_id, created_at DESC);

CREATE INDEX idx_audit_logs_org_resource
    ON audit_logs (org_id, resource_type, resource_id, created_at DESC);

CREATE INDEX idx_audit_logs_org_branch
    ON audit_logs (org_id, branch_id, created_at DESC)
    WHERE branch_id IS NOT NULL;
