-- =============================================================================
-- TESSERA v3.1 — Migration 0003
-- Asset Pipeline, Real-Time CRDT & Locking, 3-Way Merge, Spatial Annotations,
-- Release Approvals, Transactional Outbox, & Cryptographic Audit Ledger
-- (Entities 9–23 of 23)
-- =============================================================================

-- 9. asset_upload_sessions (Tenant table #8)
CREATE TABLE asset_upload_sessions (
    id                      UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id                  UUID NOT NULL,
    scene_id                UUID NOT NULL,
    branch_id               UUID NOT NULL,
    uploaded_by             UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    s3_multipart_upload_id  TEXT NOT NULL,
    raw_storage_key         TEXT NOT NULL,
    original_filename       TEXT NOT NULL,
    expected_size_bytes     BIGINT NOT NULL,
    expected_sha256         CHAR(64) NOT NULL,
    part_size_bytes         INTEGER NOT NULL DEFAULT 5242880, -- >= 5 MiB S3 minimum
    total_parts             INTEGER NOT NULL,
    status                  upload_status_enum NOT NULL DEFAULT 'INITIATED',
    expires_at              TIMESTAMPTZ NOT NULL,
    completed_at            TIMESTAMPTZ,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_asset_upload_sessions_org_branch_id UNIQUE (org_id, scene_id, branch_id, id),
    CONSTRAINT fk_asset_upload_sessions_branch
        FOREIGN KEY (org_id, scene_id, branch_id)
        REFERENCES scene_branches(org_id, scene_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT chk_upload_sessions_sizes CHECK (
        expected_size_bytes > 0
        AND part_size_bytes >= 5242880
        AND total_parts > 0
    )
);

-- 10. asset_versions (Tenant table #9 — Immutable source version; derived artifacts live separately)
CREATE TABLE asset_versions (
    id                      UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id                  UUID NOT NULL,
    scene_id                UUID NOT NULL,
    branch_id               UUID NOT NULL,
    upload_session_id       UUID,
    version_number          INTEGER NOT NULL,
    raw_storage_key         TEXT NOT NULL,
    actual_size_bytes       BIGINT NOT NULL,
    sha256_hash             CHAR(64) NOT NULL,
    triangle_count          INTEGER NOT NULL DEFAULT 0,
    vertex_count            INTEGER NOT NULL DEFAULT 0,
    draw_calls              INTEGER NOT NULL DEFAULT 0,
    max_texture_dimension   INTEGER NOT NULL DEFAULT 0,
    estimated_vram_mb       NUMERIC(10, 2) NOT NULL DEFAULT 0,
    has_skinning            BOOLEAN NOT NULL DEFAULT FALSE,
    has_morph_targets       BOOLEAN NOT NULL DEFAULT FALSE,
    validation_status       validation_status_enum NOT NULL DEFAULT 'PENDING',
    budget_status           budget_status_enum NOT NULL DEFAULT 'PENDING',
    processing_status       processing_status_enum NOT NULL DEFAULT 'PENDING',
    budget_override_pct     NUMERIC(5, 2),
    budget_override_reason  TEXT,
    budget_override_by      UUID REFERENCES users(id) ON DELETE RESTRICT,
    created_by              UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_asset_versions_branch_ver UNIQUE (org_id, scene_id, branch_id, version_number),
    CONSTRAINT uq_asset_versions_org_branch_id UNIQUE (org_id, scene_id, branch_id, id),
    CONSTRAINT fk_asset_versions_branch
        FOREIGN KEY (org_id, scene_id, branch_id)
        REFERENCES scene_branches(org_id, scene_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT fk_asset_versions_upload_session
        FOREIGN KEY (org_id, scene_id, branch_id, upload_session_id)
        REFERENCES asset_upload_sessions(org_id, scene_id, branch_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT chk_asset_versions_metrics_non_negative CHECK (
        version_number > 0
        AND actual_size_bytes > 0
        AND triangle_count >= 0
        AND vertex_count >= 0
        AND draw_calls >= 0
        AND max_texture_dimension >= 0
        AND estimated_vram_mb >= 0
    ),
    -- Bounded Admin Override: strictly capped at +25% with mandatory written reason
    CONSTRAINT chk_asset_versions_bounded_override CHECK (
        (budget_override_pct IS NULL AND budget_override_reason IS NULL AND budget_override_by IS NULL)
        OR (
            budget_override_pct > 0
            AND budget_override_pct <= 25.00
            AND budget_override_reason IS NOT NULL
            AND length(trim(budget_override_reason)) >= 10
            AND budget_override_by IS NOT NULL
        )
    )
);

-- 11. asset_artifacts (Tenant table #10 — Derived Meshopt/Draco/KTX2/LOD/Thumbnail artifacts)
CREATE TABLE asset_artifacts (
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id              UUID NOT NULL,
    scene_id            UUID NOT NULL,
    branch_id           UUID NOT NULL,
    asset_version_id    UUID NOT NULL,
    artifact_type       artifact_type_enum NOT NULL,
    storage_key         TEXT NOT NULL,
    size_bytes          BIGINT NOT NULL,
    sha256_hash         CHAR(64) NOT NULL,
    compression_codec   TEXT,
    lod_level           SMALLINT,
    metadata            JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_asset_artifacts_version_type UNIQUE (org_id, asset_version_id, artifact_type),
    CONSTRAINT fk_asset_artifacts_version
        FOREIGN KEY (org_id, scene_id, branch_id, asset_version_id)
        REFERENCES asset_versions(org_id, scene_id, branch_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT chk_asset_artifacts_size_positive CHECK (size_bytes > 0),
    CONSTRAINT chk_asset_artifacts_lod_range CHECK (lod_level IS NULL OR (lod_level >= 0 AND lod_level <= 4))
);

-- 12. asset_processing_jobs (Tenant table #11 — Lease-monitored SKIP LOCKED worker queue)
CREATE TABLE asset_processing_jobs (
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id              UUID NOT NULL,
    scene_id            UUID NOT NULL,
    branch_id           UUID NOT NULL,
    asset_version_id    UUID NOT NULL,
    job_type            job_type_enum NOT NULL,
    status              job_status_enum NOT NULL DEFAULT 'QUEUED',
    priority            SMALLINT NOT NULL DEFAULT 100,
    attempt_count       SMALLINT NOT NULL DEFAULT 0,
    max_attempts        SMALLINT NOT NULL DEFAULT 3,
    worker_id           TEXT,
    worker_attempt_id   UUID,
    lease_expires_at    TIMESTAMPTZ,
    last_heartbeat_at   TIMESTAMPTZ,
    next_retry_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    error_message       TEXT,
    started_at          TIMESTAMPTZ,
    completed_at        TIMESTAMPTZ,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_asset_jobs_version_type UNIQUE (org_id, asset_version_id, job_type),
    CONSTRAINT fk_asset_jobs_version
        FOREIGN KEY (org_id, scene_id, branch_id, asset_version_id)
        REFERENCES asset_versions(org_id, scene_id, branch_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT chk_asset_jobs_attempts CHECK (attempt_count >= 0 AND max_attempts > 0),
    CONSTRAINT chk_asset_jobs_running_lease CHECK (
        status <> 'RUNNING'
        OR (worker_id IS NOT NULL AND worker_attempt_id IS NOT NULL AND lease_expires_at IS NOT NULL)
    )
);

-- 13. crdt_snapshots (Tenant table #12 — Immutable Yrs state snapshots with parent lineage)
CREATE TABLE crdt_snapshots (
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id              UUID NOT NULL,
    scene_id            UUID NOT NULL,
    branch_id           UUID NOT NULL,
    parent_snapshot_id  UUID,
    branch_sequence     BIGINT NOT NULL DEFAULT 0,
    state_vector        BYTEA NOT NULL,
    snapshot_payload    BYTEA NOT NULL,
    payload_sha256      CHAR(64) NOT NULL,
    reason              snapshot_reason_enum NOT NULL DEFAULT 'PERIODIC',
    created_by          UUID REFERENCES users(id) ON DELETE RESTRICT,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_crdt_snapshots_org_scene_id UNIQUE (org_id, scene_id, id),
    CONSTRAINT uq_crdt_snapshots_org_branch_id UNIQUE (org_id, scene_id, branch_id, id),
    CONSTRAINT fk_crdt_snapshots_branch
        FOREIGN KEY (org_id, scene_id, branch_id)
        REFERENCES scene_branches(org_id, scene_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT fk_crdt_snapshots_parent
        FOREIGN KEY (org_id, scene_id, parent_snapshot_id)
        REFERENCES crdt_snapshots(org_id, scene_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT chk_crdt_snapshots_no_self_parent
        CHECK (parent_snapshot_id IS NULL OR parent_snapshot_id <> id),
    CONSTRAINT chk_crdt_snapshots_seq_non_negative
        CHECK (branch_sequence >= 0)
);

-- Attach deferred Composite FKs on scene_branches now that crdt_snapshots & asset_versions exist
ALTER TABLE scene_branches
    ADD CONSTRAINT fk_scene_branches_base_snapshot
        FOREIGN KEY (org_id, scene_id, base_snapshot_id)
        REFERENCES crdt_snapshots(org_id, scene_id, id)
        ON DELETE RESTRICT,
    ADD CONSTRAINT fk_scene_branches_head_snapshot
        FOREIGN KEY (org_id, scene_id, head_snapshot_id)
        REFERENCES crdt_snapshots(org_id, scene_id, id)
        ON DELETE RESTRICT,
    ADD CONSTRAINT fk_scene_branches_active_asset_version
        FOREIGN KEY (org_id, scene_id, id, active_asset_version_id)
        REFERENCES asset_versions(org_id, scene_id, branch_id, id)
        ON DELETE RESTRICT;

-- 14. crdt_update_log (Tenant table #13 — Durable ordered Yrs deltas + idempotency key)
CREATE TABLE crdt_update_log (
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id              UUID NOT NULL,
    scene_id            UUID NOT NULL,
    branch_id           UUID NOT NULL,
    branch_sequence     BIGINT NOT NULL,
    client_op_id        UUID NOT NULL,
    payload_hash        CHAR(64) NOT NULL,
    update_payload      BYTEA NOT NULL,
    actor_user_id       UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    actor_session_id    UUID NOT NULL,
    fencing_tokens      JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_crdt_update_log_branch_seq UNIQUE (org_id, scene_id, branch_id, branch_sequence),
    CONSTRAINT uq_crdt_update_log_client_op UNIQUE (org_id, scene_id, branch_id, client_op_id),
    CONSTRAINT fk_crdt_update_log_branch
        FOREIGN KEY (org_id, scene_id, branch_id)
        REFERENCES scene_branches(org_id, scene_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT chk_crdt_update_log_seq_positive CHECK (branch_sequence > 0)
);

-- 15. scene_node_locks (Tenant table #14 — Pessimistic 15s lease + exact-match fencing token)
CREATE TABLE scene_node_locks (
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id              UUID NOT NULL,
    scene_id            UUID NOT NULL,
    branch_id           UUID NOT NULL,
    node_id             TEXT NOT NULL,
    holder_user_id      UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    holder_session_id   UUID NOT NULL,
    acquire_request_id  UUID NOT NULL,
    fencing_token       BIGINT NOT NULL DEFAULT nextval('node_lock_fencing_seq'),
    acquired_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    renewed_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at          TIMESTAMPTZ NOT NULL,
    released_at         TIMESTAMPTZ,
    CONSTRAINT uq_scene_node_locks_branch_node UNIQUE (org_id, scene_id, branch_id, node_id),
    CONSTRAINT fk_scene_node_locks_branch
        FOREIGN KEY (org_id, scene_id, branch_id)
        REFERENCES scene_branches(org_id, scene_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT chk_scene_node_locks_token_positive CHECK (fencing_token > 0),
    CONSTRAINT chk_scene_node_locks_expiry CHECK (expires_at > acquired_at)
);

-- 16. branch_merge_requests (Tenant table #15 — 3-Way Semantic Merge tracking)
CREATE TABLE branch_merge_requests (
    id                          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id                      UUID NOT NULL,
    scene_id                    UUID NOT NULL,
    source_branch_id            UUID NOT NULL,
    target_branch_id            UUID NOT NULL,
    common_ancestor_snapshot_id UUID NOT NULL,
    source_snapshot_id          UUID NOT NULL,
    target_snapshot_id          UUID NOT NULL,
    result_snapshot_id          UUID,
    status                      merge_status_enum NOT NULL DEFAULT 'OPEN',
    conflict_report             JSONB NOT NULL DEFAULT '[]'::jsonb,
    conflict_resolutions        JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_by                  UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    merged_by                   UUID REFERENCES users(id) ON DELETE RESTRICT,
    merged_at                   TIMESTAMPTZ,
    created_at                  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at                  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT fk_merge_req_source_branch
        FOREIGN KEY (org_id, scene_id, source_branch_id)
        REFERENCES scene_branches(org_id, scene_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT fk_merge_req_target_branch
        FOREIGN KEY (org_id, scene_id, target_branch_id)
        REFERENCES scene_branches(org_id, scene_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT fk_merge_req_ancestor_snapshot
        FOREIGN KEY (org_id, scene_id, common_ancestor_snapshot_id)
        REFERENCES crdt_snapshots(org_id, scene_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT fk_merge_req_source_snapshot
        FOREIGN KEY (org_id, scene_id, source_snapshot_id)
        REFERENCES crdt_snapshots(org_id, scene_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT fk_merge_req_target_snapshot
        FOREIGN KEY (org_id, scene_id, target_snapshot_id)
        REFERENCES crdt_snapshots(org_id, scene_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT fk_merge_req_result_snapshot
        FOREIGN KEY (org_id, scene_id, result_snapshot_id)
        REFERENCES crdt_snapshots(org_id, scene_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT chk_merge_req_distinct_branches
        CHECK (source_branch_id <> target_branch_id)
);

-- 17. spatial_annotations (Tenant table #16 — 3D surface pins with exclusive actor CHECK)
CREATE TABLE spatial_annotations (
    id                      UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id                  UUID NOT NULL,
    scene_id                UUID NOT NULL,
    branch_id               UUID NOT NULL,
    asset_version_id        UUID NOT NULL,
    pin_number              INTEGER NOT NULL,
    pos_x                   DOUBLE PRECISION NOT NULL,
    pos_y                   DOUBLE PRECISION NOT NULL,
    pos_z                   DOUBLE PRECISION NOT NULL,
    norm_x                  DOUBLE PRECISION NOT NULL,
    norm_y                  DOUBLE PRECISION NOT NULL,
    norm_z                  DOUBLE PRECISION NOT NULL,
    cam_pos_x               DOUBLE PRECISION NOT NULL,
    cam_pos_y               DOUBLE PRECISION NOT NULL,
    cam_pos_z               DOUBLE PRECISION NOT NULL,
    cam_target_x            DOUBLE PRECISION NOT NULL,
    cam_target_y            DOUBLE PRECISION NOT NULL,
    cam_target_z            DOUBLE PRECISION NOT NULL,
    title                   TEXT NOT NULL,
    body                    TEXT NOT NULL,
    severity                annotation_severity_enum NOT NULL DEFAULT 'MINOR',
    status                  annotation_status_enum NOT NULL DEFAULT 'OPEN',
    author_user_id          UUID REFERENCES users(id) ON DELETE RESTRICT,
    author_guest_link_id    UUID,
    guest_display_name      TEXT,
    resolved_by             UUID REFERENCES users(id) ON DELETE RESTRICT,
    resolved_at             TIMESTAMPTZ,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_spatial_annotations_branch_pin UNIQUE (org_id, scene_id, branch_id, pin_number),
    CONSTRAINT uq_spatial_annotations_org_branch_id UNIQUE (org_id, scene_id, branch_id, id),
    CONSTRAINT fk_spatial_annotations_version
        FOREIGN KEY (org_id, scene_id, branch_id, asset_version_id)
        REFERENCES asset_versions(org_id, scene_id, branch_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT fk_spatial_annotations_guest_link
        FOREIGN KEY (org_id, scene_id, branch_id, author_guest_link_id)
        REFERENCES guest_share_links(org_id, scene_id, branch_id, id)
        ON DELETE RESTRICT,
    -- Exclusive actor constraint: exactly ONE of author_user_id or author_guest_link_id
    CONSTRAINT chk_spatial_annotations_exclusive_actor CHECK (
        ((author_user_id IS NOT NULL)::INT + (author_guest_link_id IS NOT NULL)::INT) = 1
        AND (author_guest_link_id IS NULL OR (guest_display_name IS NOT NULL AND length(trim(guest_display_name)) > 0))
    )
);

-- 18. annotation_comments (Tenant table #17 — Threaded replies with exclusive actor CHECK)
CREATE TABLE annotation_comments (
    id                      UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id                  UUID NOT NULL,
    scene_id                UUID NOT NULL,
    branch_id               UUID NOT NULL,
    annotation_id           UUID NOT NULL,
    body                    TEXT NOT NULL,
    author_user_id          UUID REFERENCES users(id) ON DELETE RESTRICT,
    author_guest_link_id    UUID,
    guest_display_name      TEXT,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT fk_annotation_comments_annotation
        FOREIGN KEY (org_id, scene_id, branch_id, annotation_id)
        REFERENCES spatial_annotations(org_id, scene_id, branch_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT fk_annotation_comments_guest_link
        FOREIGN KEY (org_id, scene_id, branch_id, author_guest_link_id)
        REFERENCES guest_share_links(org_id, scene_id, branch_id, id)
        ON DELETE RESTRICT,
    -- Exclusive actor constraint: exactly ONE of author_user_id or author_guest_link_id
    CONSTRAINT chk_annotation_comments_exclusive_actor CHECK (
        ((author_user_id IS NOT NULL)::INT + (author_guest_link_id IS NOT NULL)::INT) = 1
        AND (author_guest_link_id IS NULL OR (guest_display_name IS NOT NULL AND length(trim(guest_display_name)) > 0))
    )
);

-- 19. release_approvals (Tenant table #18 — 6-Gate snapshot & MFA sign-off record)
CREATE TABLE release_approvals (
    id                      UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id                  UUID NOT NULL,
    scene_id                UUID NOT NULL,
    branch_id               UUID NOT NULL,
    asset_version_id        UUID NOT NULL,
    release_snapshot_id     UUID NOT NULL,
    approver_user_id        UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    approver_session_id     UUID NOT NULL,
    decision                approval_decision_enum NOT NULL,
    mfa_verified_at         TIMESTAMPTZ NOT NULL,
    gate_snapshot           JSONB NOT NULL,
    notes                   TEXT,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT fk_release_approvals_branch
        FOREIGN KEY (org_id, scene_id, branch_id)
        REFERENCES scene_branches(org_id, scene_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT fk_release_approvals_version
        FOREIGN KEY (org_id, scene_id, branch_id, asset_version_id)
        REFERENCES asset_versions(org_id, scene_id, branch_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT fk_release_approvals_snapshot
        FOREIGN KEY (org_id, scene_id, branch_id, release_snapshot_id)
        REFERENCES crdt_snapshots(org_id, scene_id, branch_id, id)
        ON DELETE RESTRICT
);

-- 20. outbox_events (Tenant table #19 — Transactional Outbox for reliable event dispatch)
CREATE TABLE outbox_events (
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id              UUID NOT NULL REFERENCES organizations(id) ON DELETE RESTRICT,
    aggregate_type      TEXT NOT NULL,
    aggregate_id        UUID NOT NULL,
    event_type          TEXT NOT NULL,
    payload             JSONB NOT NULL,
    status              outbox_status_enum NOT NULL DEFAULT 'PENDING',
    attempt_count       SMALLINT NOT NULL DEFAULT 0,
    next_retry_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_error          TEXT,
    published_at        TIMESTAMPTZ,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT chk_outbox_events_attempts CHECK (attempt_count >= 0)
);

-- 21. audit_chain_heads (Tenant table #20 — Per-organization FOR UPDATE hash chain anchor)
CREATE TABLE audit_chain_heads (
    org_id                  UUID PRIMARY KEY REFERENCES organizations(id) ON DELETE RESTRICT,
    last_chain_sequence     BIGINT NOT NULL DEFAULT 0,
    last_event_hash         CHAR(64) NOT NULL DEFAULT repeat('0', 64),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT chk_audit_chain_heads_seq_non_negative CHECK (last_chain_sequence >= 0)
);

-- 22. audit_hash_checkpoints (Tenant table #21 — Periodic KMS-signed Merkle Root WORM anchors)
CREATE TABLE audit_hash_checkpoints (
    id                      UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id                  UUID NOT NULL REFERENCES organizations(id) ON DELETE RESTRICT,
    start_chain_sequence    BIGINT NOT NULL,
    end_chain_sequence      BIGINT NOT NULL,
    event_count             INTEGER NOT NULL,
    merkle_root             CHAR(64) NOT NULL,
    kms_key_id              TEXT NOT NULL,
    signature_b64           TEXT NOT NULL,
    worm_bucket             TEXT NOT NULL,
    worm_object_key         TEXT NOT NULL,
    worm_version_id         TEXT,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_audit_checkpoints_org_range UNIQUE (org_id, start_chain_sequence, end_chain_sequence),
    CONSTRAINT chk_audit_checkpoints_range CHECK (
        start_chain_sequence > 0
        AND end_chain_sequence >= start_chain_sequence
        AND event_count = (end_chain_sequence - start_chain_sequence + 1)
    )
);

-- 23. audit_logs (Tenant table #22 — Append-only, quarterly range-partitioned hash-chained ledger)
CREATE TABLE audit_logs (
    id                      UUID NOT NULL DEFAULT gen_random_uuid(),
    global_seq              BIGINT NOT NULL DEFAULT nextval('audit_log_seq'),
    org_id                  UUID NOT NULL REFERENCES organizations(id) ON DELETE RESTRICT,
    chain_sequence          BIGINT NOT NULL,
    actor_type              audit_actor_enum NOT NULL,
    actor_user_id           UUID REFERENCES users(id) ON DELETE RESTRICT,
    actor_guest_link_id     UUID,
    actor_session_id        UUID,
    action                  TEXT NOT NULL,
    resource_type           TEXT NOT NULL,
    resource_id             UUID,
    branch_id               UUID,
    before_state            JSONB,
    after_state             JSONB,
    metadata                JSONB NOT NULL DEFAULT '{}'::jsonb,
    prev_hash               CHAR(64) NOT NULL,
    event_hash              CHAR(64) NOT NULL,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (org_id, chain_sequence, created_at),
    CONSTRAINT uq_audit_logs_id_created UNIQUE (id, created_at),
    CONSTRAINT fk_audit_logs_guest_link
        FOREIGN KEY (org_id, actor_guest_link_id)
        REFERENCES guest_share_links(org_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT fk_audit_logs_branch
        FOREIGN KEY (org_id, branch_id)
        REFERENCES scene_branches(org_id, id)
        ON DELETE RESTRICT,
    CONSTRAINT chk_audit_logs_chain_seq_positive CHECK (chain_sequence > 0)
) PARTITION BY RANGE (created_at);

-- Quarterly Partitions (2026 Q1 – 2027 Q4) + Default Fallback Partition
CREATE TABLE audit_logs_2026_q1 PARTITION OF audit_logs
    FOR VALUES FROM ('2026-01-01 00:00:00+00') TO ('2026-04-01 00:00:00+00');
CREATE TABLE audit_logs_2026_q2 PARTITION OF audit_logs
    FOR VALUES FROM ('2026-04-01 00:00:00+00') TO ('2026-07-01 00:00:00+00');
CREATE TABLE audit_logs_2026_q3 PARTITION OF audit_logs
    FOR VALUES FROM ('2026-07-01 00:00:00+00') TO ('2026-10-01 00:00:00+00');
CREATE TABLE audit_logs_2026_q4 PARTITION OF audit_logs
    FOR VALUES FROM ('2026-10-01 00:00:00+00') TO ('2027-01-01 00:00:00+00');
CREATE TABLE audit_logs_2027_q1 PARTITION OF audit_logs
    FOR VALUES FROM ('2027-01-01 00:00:00+00') TO ('2027-04-01 00:00:00+00');
CREATE TABLE audit_logs_2027_q2 PARTITION OF audit_logs
    FOR VALUES FROM ('2027-04-01 00:00:00+00') TO ('2027-07-01 00:00:00+00');
CREATE TABLE audit_logs_2027_q3 PARTITION OF audit_logs
    FOR VALUES FROM ('2027-07-01 00:00:00+00') TO ('2027-10-01 00:00:00+00');
CREATE TABLE audit_logs_2027_q4 PARTITION OF audit_logs
    FOR VALUES FROM ('2027-10-01 00:00:00+00') TO ('2028-01-01 00:00:00+00');
CREATE TABLE audit_logs_default PARTITION OF audit_logs DEFAULT;
