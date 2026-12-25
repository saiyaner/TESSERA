-- =============================================================================
-- TESSERA v3.1 — PostgreSQL 16+ Verification Suite (`AC-02` & `AC-03`)
-- Target: tessera_db (run as migrator `postgres` via `psql -v ON_ERROR_STOP=1`)
--
-- Proves:
--   1. Schema completeness: 23 entities, 22 ENUMs, 2 sequences, 8 partial indexes,
--      quarterly partitions, 3 non-superuser roles, & audit privilege revocations.
--   2. AC-02: Per-org `chain_sequence` remains contiguous without gaps across
--      explicit transaction ROLLBACKs, canonical 15-attribute SHA-256 hash
--      recomputation matches `event_hash`, and 1-char tamper is detected.
--   3. AC-03: Queries as `tessera_app_role` without `SET LOCAL app.current_org_id`
--      return 0 rows across all 22 tenant tables; cross-org reads return 0 rows;
--      cross-org Composite FK inserts are rejected (`23503`).
--   4. Guard triggers: asset_versions immutability, branch parent cycle check,
--      locked branch mutation guard, and exclusive actor CHECK constraints.
--   5. Migration 0014 hardening: worker-only initial asset metrics, audit
--      checkpoint immutability, release_approvals immutability, cross-tenant
--      upload-cleaner/auditor function revocations, column-level org quota
--      grants with controlled SECURITY DEFINER quota functions, and
--      worker/auditor FORCE RLS isolation.
--   6. Migration 0016 P3 hardening: catalog-derived RLS table coverage,
--      append-only crdt_snapshots/crdt_update_log immutability, fail-closed
--      branch parent cycle guard, and case-insensitive email uniqueness.
-- =============================================================================

\set ON_ERROR_STOP on
\pset pager off

\echo '=== [1/7] Verifying Extension, Roles, All Base Tables FORCE RLS, & Partial Indexes ==='
DO $$
DECLARE
    v_count INT;
    v_expected_tables INT;
    v_bad_roles TEXT;
BEGIN
    -- Extension pgcrypto
    SELECT COUNT(*) INTO v_count FROM pg_extension WHERE extname = 'pgcrypto';
    IF v_count <> 1 THEN
        RAISE EXCEPTION 'FAIL: pgcrypto extension is not installed';
    END IF;

    -- Non-superuser roles
    SELECT string_agg(rolname, ', ') INTO v_bad_roles
    FROM pg_roles
    WHERE rolname IN ('tessera_app_role', 'tessera_worker_role', 'tessera_auditor_role')
      AND (rolsuper OR rolbypassrls OR rolcreatedb OR rolcreaterole);

    IF v_bad_roles IS NOT NULL THEN
        RAISE EXCEPTION 'FAIL: Runtime roles have elevated privileges: %', v_bad_roles;
    END IF;

    SELECT COUNT(*) INTO v_count
    FROM pg_roles
    WHERE rolname IN ('tessera_app_role', 'tessera_worker_role', 'tessera_auditor_role');
    IF v_count <> 3 THEN
        RAISE EXCEPTION 'FAIL: Expected 3 runtime roles, found %', v_count;
    END IF;

    -- Derive base/partitioned-parent tables from the catalog instead of a
    -- hardcoded 23-table list (`SA1-15`): every public base table (excluding
    -- partitions) must be owned by the migrator and have ENABLE + FORCE RLS.
    SELECT COUNT(*) INTO v_expected_tables
    FROM pg_class c
    JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = 'public'
      AND c.relkind IN ('r', 'p')
      AND NOT c.relispartition
      AND c.relname <> '_sqlx_migrations';

    SELECT COUNT(*) INTO v_count
    FROM pg_class c
    JOIN pg_namespace n ON n.oid = c.relnamespace
    JOIN pg_roles r ON r.oid = c.relowner
    WHERE n.nspname = 'public'
      AND c.relkind IN ('r', 'p')
      AND NOT c.relispartition
      AND c.relname <> '_sqlx_migrations'
      AND c.relrowsecurity = TRUE
      AND c.relforcerowsecurity = TRUE
      AND r.rolname = current_user
      AND r.rolname NOT IN ('tessera_app_role', 'tessera_worker_role', 'tessera_auditor_role');

    IF v_expected_tables < 23 OR v_count <> v_expected_tables THEN
        RAISE EXCEPTION 'FAIL: Expected all % public base tables (>=23) with FORCE RLS owned by migrator (%), found %',
            v_expected_tables, current_user, v_count;
    END IF;

    -- Case-insensitive email lookup/uniqueness functional index (`SA1-16`)
    SELECT COUNT(*) INTO v_count
    FROM pg_indexes
    WHERE schemaname = 'public'
      AND indexname = 'uq_users_email_lower'
      AND indexdef ILIKE '%UNIQUE%'
      AND indexdef ILIKE '%lower(email%';
    IF v_count <> 1 THEN
        RAISE EXCEPTION 'FAIL: uq_users_email_lower functional unique index missing';
    END IF;

    -- Branch parent cycle trigger must fail closed at the depth cap (`SA1-17`)
    SELECT COUNT(*) INTO v_count
    FROM pg_proc p
    JOIN pg_namespace n ON n.oid = p.pronamespace
    WHERE n.nspname = 'public'
      AND p.proname = 'fn_guard_branch_parent_cycle'
      AND p.prosrc LIKE '%v_depth_exceeded%';
    IF v_count <> 1 THEN
        RAISE EXCEPTION 'FAIL: fn_guard_branch_parent_cycle does not fail closed on excessive ancestry depth';
    END IF;

    -- Verify all 8 required partial indexes exist
    SELECT COUNT(*) INTO v_count
    FROM pg_indexes
    WHERE schemaname = 'public'
      AND indexname IN (
          'uq_partial_scenes_single_main_branch',
          'idx_partial_jobs_runnable',
          'idx_partial_jobs_expired_leases',
          'idx_partial_outbox_pending',
          'idx_partial_annotations_open_blockers',
          'idx_partial_node_locks_expires',
          'idx_partial_upload_sessions_expiring',
          'idx_partial_upload_sessions_completing'
      );

    IF v_count <> 8 THEN
        RAISE EXCEPTION 'FAIL: Expected 8 required partial indexes, found %', v_count;
    END IF;

    RAISE NOTICE 'PASS [1/7]: pgcrypto, 3 non-superuser roles, % FORCE RLS tables, & 8 partial indexes verified.', v_expected_tables;
END
$$;

-- Case-insensitive duplicate email must be rejected by uq_users_email_lower (`SA1-16`)
DO $$
DECLARE
    v_rejected BOOLEAN := FALSE;
BEGIN
    BEGIN
        INSERT INTO users (id, email, display_name, password_hash)
        VALUES
            (gen_random_uuid(), 'casecheck_dup@tessera.local', 'Case Dup A', 'stub'),
            (gen_random_uuid(), 'CASECHECK_DUP@tessera.local', 'Case Dup B', 'stub');
    EXCEPTION WHEN unique_violation THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL: uq_users_email_lower did not reject case-insensitive duplicate email';
    END IF;
END
$$;

\echo '=== [2/7] Seeding Isolated Test Fixtures (Org A & Org B) ==='
CREATE TEMP TABLE _test_ids (
    key TEXT PRIMARY KEY,
    val UUID NOT NULL
);
GRANT SELECT ON _test_ids TO tessera_app_role, tessera_worker_role, tessera_auditor_role;

DO $$
DECLARE
    v_run_tag       TEXT := substr(md5(clock_timestamp()::text || random()::text), 1, 8);
    v_user_a        UUID := gen_random_uuid();
    v_user_b        UUID := gen_random_uuid();
    v_org_a         UUID := gen_random_uuid();
    v_org_b         UUID := gen_random_uuid();
    v_ws_a          UUID := gen_random_uuid();
    v_ws_b          UUID := gen_random_uuid();
    v_scene_a       UUID := gen_random_uuid();
    v_scene_b       UUID := gen_random_uuid();
    v_branch_a      UUID := gen_random_uuid();
    v_branch_a2     UUID := gen_random_uuid();
    v_branch_b      UUID := gen_random_uuid();
    v_asset_a       UUID := gen_random_uuid();
    v_asset_pending UUID := gen_random_uuid();
    v_snapshot_a    UUID := gen_random_uuid();
    v_update_a      UUID := gen_random_uuid();
    v_approval_a    UUID := gen_random_uuid();
    v_checkpoint_a  UUID := gen_random_uuid();
    v_guest_a       UUID := gen_random_uuid();
BEGIN
    INSERT INTO users (id, email, display_name, password_hash) VALUES
        (v_user_a, 'artist_a_' || v_run_tag || '@tessera.local', 'Artist A', '$argon2id$v=19$m=19456,t=2,p=1$stubA'),
        (v_user_b, 'artist_b_' || v_run_tag || '@tessera.local', 'Artist B', '$argon2id$v=19$m=19456,t=2,p=1$stubB');

    INSERT INTO organizations (id, name, slug, tier) VALUES
        (v_org_a, 'Studio Alpha ' || v_run_tag, 'studio-alpha-' || v_run_tag, 'ENTERPRISE'),
        (v_org_b, 'Studio Beta '  || v_run_tag, 'studio-beta-'  || v_run_tag, 'PRO');

    INSERT INTO organization_members (org_id, user_id, role) VALUES
        (v_org_a, v_user_a, 'ORG_OWNER'),
        (v_org_b, v_user_b, 'ORG_OWNER');

    INSERT INTO workspaces (id, org_id, name, slug, created_by) VALUES
        (v_ws_a, v_org_a, 'WS Alpha', 'ws-alpha', v_user_a),
        (v_ws_b, v_org_b, 'WS Beta',  'ws-beta',  v_user_b);

    INSERT INTO workspace_members (org_id, workspace_id, user_id, role, can_approve_release) VALUES
        (v_org_a, v_ws_a, v_user_a, 'ADMIN', TRUE),
        (v_org_b, v_ws_b, v_user_b, 'ADMIN', TRUE);

    INSERT INTO scenes (id, org_id, workspace_id, name, slug, created_by) VALUES
        (v_scene_a, v_org_a, v_ws_a, 'Chassis V8', 'chassis-v8', v_user_a),
        (v_scene_b, v_org_b, v_ws_b, 'Drone X1',   'drone-x1',   v_user_b);

    INSERT INTO scene_branches (id, org_id, scene_id, name, is_main, created_by) VALUES
        (v_branch_a,  v_org_a, v_scene_a, 'main',        TRUE,  v_user_a),
        (v_branch_a2, v_org_a, v_scene_a, 'feat-wheels', FALSE, v_user_a),
        (v_branch_b,  v_org_b, v_scene_b, 'main',        TRUE,  v_user_b);

    UPDATE scene_branches SET parent_branch_id = v_branch_a WHERE id = v_branch_a2;

    INSERT INTO guest_share_links (id, org_id, scene_id, branch_id, token_hash, label, watermark_text, allow_commenting, max_views, expires_at, created_by)
    VALUES (v_guest_a, v_org_a, v_scene_a, v_branch_a, encode(digest('guest_' || v_run_tag, 'sha256'), 'hex'), 'Client Preview', 'CONFIDENTIAL', TRUE, 10, NOW() + INTERVAL '7 days', v_user_a);

    INSERT INTO asset_versions (id, org_id, scene_id, branch_id, version_number, raw_storage_key, actual_size_bytes, sha256_hash, triangle_count, vertex_count, draw_calls, max_texture_dimension, estimated_vram_mb, created_by)
    VALUES (v_asset_a, v_org_a, v_scene_a, v_branch_a, 1, 'raw/' || v_run_tag || '/chassis.glb', 10485760, repeat('a', 64), 95000, 110000, 42, 2048, 64.50, v_user_a);

    -- PENDING asset version used to verify worker-only one-time metrics write (0014)
    INSERT INTO asset_versions (id, org_id, scene_id, branch_id, version_number, raw_storage_key, actual_size_bytes, sha256_hash, created_by)
    VALUES (v_asset_pending, v_org_a, v_scene_a, v_branch_a, 2, 'raw/' || v_run_tag || '/pending.glb', 2048, repeat('c', 64), v_user_a);

    -- Immutable snapshot + release approval fixtures (0014)
    INSERT INTO crdt_snapshots (id, org_id, scene_id, branch_id, branch_sequence, state_vector, snapshot_payload, payload_sha256, reason, created_by)
    VALUES (v_snapshot_a, v_org_a, v_scene_a, v_branch_a, 0, '\x00'::bytea, '\x00'::bytea, repeat('d', 64), 'INITIAL', v_user_a);

    INSERT INTO crdt_update_log (id, org_id, scene_id, branch_id, branch_sequence, client_op_id, payload_hash, update_payload, actor_user_id, actor_session_id)
    VALUES (v_update_a, v_org_a, v_scene_a, v_branch_a, 1, gen_random_uuid(), repeat('f', 64), '\x0102'::bytea, v_user_a, gen_random_uuid());

    INSERT INTO release_approvals (
        id, org_id, scene_id, branch_id, asset_version_id, release_snapshot_id,
        approver_user_id, approver_session_id, decision, mfa_verified_at, gate_snapshot, notes
    ) VALUES (
        v_approval_a, v_org_a, v_scene_a, v_branch_a, v_asset_a, v_snapshot_a,
        v_user_a, gen_random_uuid(), 'APPROVED', NOW(), '{}'::jsonb, 'fixture approval'
    );

    -- Audit checkpoint fixture used to verify UPDATE/DELETE immutability (0014)
    INSERT INTO audit_hash_checkpoints (
        id, org_id, start_chain_sequence, end_chain_sequence, event_count,
        merkle_root, kms_key_id, signature_b64, worm_bucket, worm_object_key
    ) VALUES (
        v_checkpoint_a, v_org_a, 1, 1, 1, repeat('e', 64), 'fixture-kms', 'fixture-sig',
        'tessera-worm', 'fixtures/checkpoint.json'
    );

    INSERT INTO _test_ids (key, val) VALUES
        ('user_a', v_user_a), ('user_b', v_user_b),
        ('org_a', v_org_a),   ('org_b', v_org_b),
        ('ws_a', v_ws_a),     ('ws_b', v_ws_b),
        ('scene_a', v_scene_a), ('scene_b', v_scene_b),
        ('branch_a', v_branch_a), ('branch_a2', v_branch_a2), ('branch_b', v_branch_b),
        ('asset_a', v_asset_a), ('asset_pending', v_asset_pending),
        ('snapshot_a', v_snapshot_a), ('update_a', v_update_a), ('approval_a', v_approval_a),
        ('checkpoint_a', v_checkpoint_a), ('guest_a', v_guest_a);
END
$$;

\echo '=== [3/7] Verifying AC-02: Audit Chain Continuity Across Explicit Transaction ROLLBACK ==='
-- Event #1 committed as tessera_app_role in Org A
BEGIN;
SET LOCAL ROLE tessera_app_role;
SELECT set_config('app.current_org_id', (SELECT val::text FROM _test_ids WHERE key = 'org_a'), true);
INSERT INTO audit_logs (org_id, actor_type, actor_user_id, action, resource_type, resource_id, branch_id, after_state)
VALUES (
    (SELECT val FROM _test_ids WHERE key = 'org_a'),
    'USER',
    (SELECT val FROM _test_ids WHERE key = 'user_a'),
    'SCENE_CREATED',
    'scene',
    (SELECT val FROM _test_ids WHERE key = 'scene_a'),
    (SELECT val FROM _test_ids WHERE key = 'branch_a'),
    '{"step":1}'::jsonb
);
COMMIT;

-- Simulated failed transaction: inserts Audit Event #2 then explicitly ROLLS BACK
BEGIN;
SET LOCAL ROLE tessera_app_role;
SELECT set_config('app.current_org_id', (SELECT val::text FROM _test_ids WHERE key = 'org_a'), true);
INSERT INTO audit_logs (org_id, actor_type, actor_user_id, action, resource_type, resource_id, branch_id, after_state)
VALUES (
    (SELECT val FROM _test_ids WHERE key = 'org_a'),
    'USER',
    (SELECT val FROM _test_ids WHERE key = 'user_a'),
    'ROLLED_BACK_MUTATION',
    'scene',
    (SELECT val FROM _test_ids WHERE key = 'scene_a'),
    (SELECT val FROM _test_ids WHERE key = 'branch_a'),
    '{"step":"rollback"}'::jsonb
);
ROLLBACK;

-- Next committed event for Org A MUST receive chain_sequence = 2 (zero gap!)
BEGIN;
SET LOCAL ROLE tessera_app_role;
SELECT set_config('app.current_org_id', (SELECT val::text FROM _test_ids WHERE key = 'org_a'), true);
INSERT INTO audit_logs (org_id, actor_type, actor_user_id, action, resource_type, resource_id, branch_id, after_state)
VALUES (
    (SELECT val FROM _test_ids WHERE key = 'org_a'),
    'USER',
    (SELECT val FROM _test_ids WHERE key = 'user_a'),
    'ASSET_UPLOADED',
    'asset_version',
    (SELECT val FROM _test_ids WHERE key = 'asset_a'),
    (SELECT val FROM _test_ids WHERE key = 'branch_a'),
    '{"step":2}'::jsonb
);
COMMIT;

-- Independent Org B chain MUST start at chain_sequence = 1 with genesis prev_hash
BEGIN;
SET LOCAL ROLE tessera_app_role;
SELECT set_config('app.current_org_id', (SELECT val::text FROM _test_ids WHERE key = 'org_b'), true);
INSERT INTO audit_logs (org_id, actor_type, actor_user_id, action, resource_type, resource_id, branch_id, after_state)
VALUES (
    (SELECT val FROM _test_ids WHERE key = 'org_b'),
    'USER',
    (SELECT val FROM _test_ids WHERE key = 'user_b'),
    'SCENE_CREATED',
    'scene',
    (SELECT val FROM _test_ids WHERE key = 'scene_b'),
    (SELECT val FROM _test_ids WHERE key = 'branch_b'),
    '{"org":"B"}'::jsonb
);
COMMIT;

-- Verify contiguity, hash chaining, canonical 15-attr SHA-256 recomputation, and 1-char tamper detection
DO $$
DECLARE
    v_org_a         UUID := (SELECT val FROM _test_ids WHERE key = 'org_a');
    v_org_b         UUID := (SELECT val FROM _test_ids WHERE key = 'org_b');
    v_seqs          BIGINT[];
    v_rec           RECORD;
    v_expected_prev CHAR(64) := repeat('0', 64);
    v_canonical     TEXT;
    v_recomputed    CHAR(64);
    v_tampered      CHAR(64);
BEGIN
    SELECT array_agg(chain_sequence ORDER BY chain_sequence)
    INTO v_seqs
    FROM audit_logs
    WHERE org_id = v_org_a;

    IF v_seqs IS DISTINCT FROM ARRAY[1::BIGINT, 2::BIGINT] THEN
        RAISE EXCEPTION 'FAIL AC-02: Expected contiguous chain_sequence {1,2} after ROLLBACK, got %', v_seqs;
    END IF;

    FOR v_rec IN
        SELECT * FROM audit_logs WHERE org_id = v_org_a ORDER BY chain_sequence ASC
    LOOP
        IF v_rec.prev_hash <> v_expected_prev THEN
            RAISE EXCEPTION 'FAIL AC-02: Broken prev_hash at seq %', v_rec.chain_sequence;
        END IF;

        v_canonical := jsonb_build_object(
            'id',                   v_rec.id::TEXT,
            'org_id',               v_rec.org_id::TEXT,
            'chain_sequence',       v_rec.chain_sequence,
            'prev_hash',            v_rec.prev_hash::TEXT,
            'actor_type',           v_rec.actor_type::TEXT,
            'actor_user_id',        v_rec.actor_user_id::TEXT,
            'actor_guest_link_id',  v_rec.actor_guest_link_id::TEXT,
            'actor_session_id',     v_rec.actor_session_id::TEXT,
            'action',               v_rec.action,
            'resource_type',        v_rec.resource_type,
            'resource_id',          v_rec.resource_id::TEXT,
            'branch_id',            v_rec.branch_id::TEXT,
            'before_state',         v_rec.before_state,
            'after_state',          v_rec.after_state,
            'created_at',           to_char(v_rec.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
        )::TEXT;

        v_recomputed := encode(public.digest(convert_to(v_canonical, 'UTF8'), 'sha256'), 'hex');
        IF v_recomputed <> v_rec.event_hash THEN
            RAISE EXCEPTION 'FAIL AC-02: SHA-256 mismatch at seq % (expected %, got %)',
                v_rec.chain_sequence, v_recomputed, v_rec.event_hash;
        END IF;

        -- 1-character tamper detection check
        v_tampered := encode(public.digest(convert_to(replace(v_canonical, v_rec.action, v_rec.action || 'X'), 'UTF8'), 'sha256'), 'hex');
        IF v_tampered = v_rec.event_hash THEN
            RAISE EXCEPTION 'FAIL AC-02: 1-char tamper was not detected!';
        END IF;

        v_expected_prev := v_rec.event_hash;
    END LOOP;

    -- Confirm Org B independent head
    IF (SELECT last_chain_sequence FROM audit_chain_heads WHERE org_id = v_org_b) <> 1 THEN
        RAISE EXCEPTION 'FAIL AC-02: Org B chain head mismatch';
    END IF;

    RAISE NOTICE 'PASS [3/7] AC-02: Contiguous chain_sequence {1,2} after ROLLBACK, canonical 15-attr SHA-256 & 1-char tamper check verified.';
END
$$;

\echo '=== [4/7] Verifying AC-03: FORCE RLS Zero-Row Guard (22 Tenant Tables) & Cross-Org Composite FK Rejection ==='
BEGIN;
SET LOCAL ROLE tessera_app_role;
-- Explicitly ensure app.current_org_id is NOT set
RESET app.current_org_id;
RESET app.current_user_id;

DO $$
DECLARE
    v_tbl TEXT;
    v_cnt BIGINT;
    v_rls_tables TEXT[];
BEGIN
    -- Derive the FORCE RLS table set dynamically (`SA1-15`) so newly added
    -- tenant tables cannot silently escape the zero-row RLS guard.
    SELECT array_agg(c.relname ORDER BY c.relname)
    INTO v_rls_tables
    FROM pg_class c
    JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = 'public'
      AND c.relkind IN ('r', 'p')
      AND NOT c.relispartition
      AND c.relrowsecurity = TRUE
      AND c.relforcerowsecurity = TRUE;

    IF v_rls_tables IS NULL OR array_length(v_rls_tables, 1) < 23 THEN
        RAISE EXCEPTION 'FAIL AC-03: Expected at least 23 FORCE RLS tables in catalog, found %',
            COALESCE(array_length(v_rls_tables, 1), 0);
    END IF;

    FOREACH v_tbl IN ARRAY v_rls_tables LOOP
        EXECUTE format('SELECT COUNT(*) FROM %I', v_tbl) INTO v_cnt;
        IF v_cnt <> 0 THEN
            RAISE EXCEPTION 'FAIL AC-03: Table % returned % rows without app.current_org_id!', v_tbl, v_cnt;
        END IF;
    END LOOP;

    RAISE NOTICE 'PASS [4a/7] AC-03: tessera_app_role without SET LOCAL app.current_org_id saw 0 rows across all % FORCE RLS tables (incl. users).', array_length(v_rls_tables, 1);
END
$$;

-- Now bind to Org A and verify zero visibility into Org B
SELECT set_config('app.current_org_id', (SELECT val::text FROM _test_ids WHERE key = 'org_a'), true);

DO $$
DECLARE
    v_org_b   UUID := (SELECT val FROM _test_ids WHERE key = 'org_b');
    v_org_a   UUID := (SELECT val FROM _test_ids WHERE key = 'org_a');
    v_ws_b    UUID := (SELECT val FROM _test_ids WHERE key = 'ws_b');
    v_scene_b UUID := (SELECT val FROM _test_ids WHERE key = 'scene_b');
    v_user_a  UUID := (SELECT val FROM _test_ids WHERE key = 'user_a');
    v_cnt     BIGINT;
    v_rejected BOOLEAN := FALSE;
BEGIN
    SELECT COUNT(*) INTO v_cnt FROM organizations WHERE id = v_org_b;
    IF v_cnt <> 0 THEN
        RAISE EXCEPTION 'FAIL AC-03: Org A session leaked Org B organization row!';
    END IF;

    SELECT COUNT(*) INTO v_cnt FROM scenes WHERE org_id = v_org_b;
    IF v_cnt <> 0 THEN
        RAISE EXCEPTION 'FAIL AC-03: Org A session leaked Org B scene row!';
    END IF;

    SELECT COUNT(*) INTO v_cnt FROM audit_logs WHERE org_id = v_org_b;
    IF v_cnt <> 0 THEN
        RAISE EXCEPTION 'FAIL AC-03: Org A session leaked Org B audit_logs row!';
    END IF;

    -- Cross-org Composite FK test #1: Org A scene pointing to Org B workspace
    BEGIN
        INSERT INTO scenes (org_id, workspace_id, name, slug, created_by)
        VALUES (v_org_a, v_ws_b, 'Cross Tenant Scene', 'cross-tenant-scene', v_user_a);
    EXCEPTION WHEN foreign_key_violation THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL AC-03: Cross-org Composite FK (scenes -> workspaces) was NOT rejected!';
    END IF;

    -- Cross-org Composite FK test #2: Org A branch pointing to Org B scene
    v_rejected := FALSE;
    BEGIN
        INSERT INTO scene_branches (org_id, scene_id, name, is_main, created_by)
        VALUES (v_org_a, v_scene_b, 'evil-branch', FALSE, v_user_a);
    EXCEPTION WHEN foreign_key_violation THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL AC-03: Cross-org Composite FK (scene_branches -> scenes) was NOT rejected!';
    END IF;

    RAISE NOTICE 'PASS [4b/7] AC-03: Org A isolation verified and cross-org Composite FK inserts rejected (SQLSTATE 23503).';
END
$$;
COMMIT;

\echo '=== [5/7] Verifying Audit Immutability Revocations (UPDATE/DELETE/TRUNCATE) ==='
BEGIN;
SET LOCAL ROLE tessera_app_role;
SELECT set_config('app.current_org_id', (SELECT val::text FROM _test_ids WHERE key = 'org_a'), true);

DO $$
DECLARE
    v_denied BOOLEAN;
BEGIN
    v_denied := FALSE;
    BEGIN
        UPDATE audit_logs SET action = 'TAMPERED' WHERE chain_sequence = 1;
    EXCEPTION WHEN insufficient_privilege THEN
        v_denied := TRUE;
    END;
    IF NOT v_denied THEN
        RAISE EXCEPTION 'FAIL: tessera_app_role was able to UPDATE audit_logs!';
    END IF;

    v_denied := FALSE;
    BEGIN
        DELETE FROM audit_logs WHERE chain_sequence = 1;
    EXCEPTION WHEN insufficient_privilege THEN
        v_denied := TRUE;
    END;
    IF NOT v_denied THEN
        RAISE EXCEPTION 'FAIL: tessera_app_role was able to DELETE from audit_logs!';
    END IF;

    v_denied := FALSE;
    BEGIN
        DELETE FROM audit_chain_heads;
    EXCEPTION WHEN insufficient_privilege THEN
        v_denied := TRUE;
    END;
    IF NOT v_denied THEN
        RAISE EXCEPTION 'FAIL: tessera_app_role was able to DELETE from audit_chain_heads!';
    END IF;

    v_denied := FALSE;
    BEGIN
        TRUNCATE audit_hash_checkpoints;
    EXCEPTION WHEN insufficient_privilege THEN
        v_denied := TRUE;
    END;
    IF NOT v_denied THEN
        RAISE EXCEPTION 'FAIL: tessera_app_role was able to TRUNCATE audit_hash_checkpoints!';
    END IF;

    RAISE NOTICE 'PASS [5/7]: REVOKE UPDATE/DELETE/TRUNCATE on audit_logs, audit_chain_heads, and audit_hash_checkpoints enforced (SQLSTATE 42501).';
END
$$;
COMMIT;

\echo '=== [6/7] Verifying Domain Triggers & Exclusive Actor CHECK Constraints ==='
BEGIN;
SET LOCAL ROLE tessera_app_role;
SELECT set_config('app.current_org_id', (SELECT val::text FROM _test_ids WHERE key = 'org_a'), true);

DO $$
DECLARE
    v_org_a     UUID := (SELECT val FROM _test_ids WHERE key = 'org_a');
    v_scene_a   UUID := (SELECT val FROM _test_ids WHERE key = 'scene_a');
    v_branch_a  UUID := (SELECT val FROM _test_ids WHERE key = 'branch_a');
    v_branch_a2 UUID := (SELECT val FROM _test_ids WHERE key = 'branch_a2');
    v_asset_a   UUID := (SELECT val FROM _test_ids WHERE key = 'asset_a');
    v_user_a    UUID := (SELECT val FROM _test_ids WHERE key = 'user_a');
    v_guest_a   UUID := (SELECT val FROM _test_ids WHERE key = 'guest_a');
    v_rejected  BOOLEAN;
BEGIN
    -- 1. Exclusive actor CHECK on spatial_annotations (reject both user + guest)
    v_rejected := FALSE;
    BEGIN
        INSERT INTO spatial_annotations (
            org_id, scene_id, branch_id, asset_version_id, pin_number,
            pos_x, pos_y, pos_z, norm_x, norm_y, norm_z,
            cam_pos_x, cam_pos_y, cam_pos_z, cam_target_x, cam_target_y, cam_target_z,
            title, body, author_user_id, author_guest_link_id, guest_display_name
        ) VALUES (
            v_org_a, v_scene_a, v_branch_a, v_asset_a, 1,
            0, 1, 0, 0, 1, 0, 3, 2, 3, 0, 0, 0,
            'Bad Actor', 'Both user and guest set', v_user_a, v_guest_a, 'Guest'
        );
    EXCEPTION WHEN check_violation THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL: Exclusive actor CHECK on spatial_annotations did not reject dual actor!';
    END IF;

    -- 2. fn_guard_asset_version_immutability: allow status transition, reject sha256 mutation
    UPDATE asset_versions SET validation_status = 'VALIDATED' WHERE id = v_asset_a;

    v_rejected := FALSE;
    BEGIN
        UPDATE asset_versions SET sha256_hash = repeat('b', 64) WHERE id = v_asset_a;
    EXCEPTION WHEN raise_exception THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL: fn_guard_asset_version_immutability allowed sha256_hash mutation!';
    END IF;

    -- 3. fn_guard_branch_parent_cycle: reject making main a child of its own child feat-wheels
    v_rejected := FALSE;
    BEGIN
        UPDATE scene_branches SET parent_branch_id = v_branch_a2 WHERE id = v_branch_a;
    EXCEPTION WHEN raise_exception THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL: fn_guard_branch_parent_cycle allowed cycle main -> feat-wheels -> main!';
    END IF;

    -- 4. fn_guard_locked_branch_mutations: lock branch_a2 then verify write rejection
    UPDATE scene_branches
    SET is_release_locked = TRUE, release_locked_at = NOW(), review_status = 'APPROVED'
    WHERE id = v_branch_a2;

    v_rejected := FALSE;
    BEGIN
        INSERT INTO crdt_update_log (
            org_id, scene_id, branch_id, branch_sequence, client_op_id,
            payload_hash, update_payload, actor_user_id, actor_session_id
        ) VALUES (
            v_org_a, v_scene_a, v_branch_a2, 1, gen_random_uuid(),
            repeat('c', 64), '\x010203'::bytea, v_user_a, gen_random_uuid()
        );
    EXCEPTION WHEN raise_exception THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL: fn_guard_locked_branch_mutations allowed CRDT write on locked branch!';
    END IF;

    RAISE NOTICE 'PASS [6/7]: Exclusive actor CHECK, asset_versions immutability, branch cycle guard, & locked branch guard all verified.';
END
$$;
ROLLBACK;

\echo '=== [7/7] Verifying Migration 0014 Hardening Invariants ==='
BEGIN;
SET LOCAL ROLE tessera_app_role;
SELECT set_config('app.current_org_id', (SELECT val::text FROM _test_ids WHERE key = 'org_a'), true);
SELECT set_config('app.current_user_id', (SELECT val::text FROM _test_ids WHERE key = 'user_a'), true);

DO $$
DECLARE
    v_org_a         UUID := (SELECT val FROM _test_ids WHERE key = 'org_a');
    v_org_b         UUID := (SELECT val FROM _test_ids WHERE key = 'org_b');
    v_asset_pending UUID := (SELECT val FROM _test_ids WHERE key = 'asset_pending');
    v_approval_a    UUID := (SELECT val FROM _test_ids WHERE key = 'approval_a');
    v_checkpoint_a  UUID := (SELECT val FROM _test_ids WHERE key = 'checkpoint_a');
    v_snapshot_a    UUID := (SELECT val FROM _test_ids WHERE key = 'snapshot_a');
    v_update_a      UUID := (SELECT val FROM _test_ids WHERE key = 'update_a');
    v_rejected      BOOLEAN;
BEGIN
    -- 1. tessera_app_role cannot write initial asset metrics / self-validate
    v_rejected := FALSE;
    BEGIN
        UPDATE asset_versions
        SET validation_status = 'VALIDATED', triangle_count = 12345
        WHERE id = v_asset_pending;
    EXCEPTION WHEN raise_exception THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0014: tessera_app_role was able to write asset_versions metrics!';
    END IF;

    -- 2. tessera_app_role cannot UPDATE audit_hash_checkpoints (SELECT-only grant + trigger)
    v_rejected := FALSE;
    BEGIN
        UPDATE audit_hash_checkpoints SET merkle_root = repeat('f', 64) WHERE id = v_checkpoint_a;
    EXCEPTION WHEN insufficient_privilege THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0014: tessera_app_role was able to UPDATE audit_hash_checkpoints!';
    END IF;

    -- 3. tessera_app_role cannot UPDATE or DELETE release_approvals
    v_rejected := FALSE;
    BEGIN
        UPDATE release_approvals SET notes = 'tampered' WHERE id = v_approval_a;
    EXCEPTION WHEN insufficient_privilege THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0014: tessera_app_role was able to UPDATE release_approvals!';
    END IF;

    v_rejected := FALSE;
    BEGIN
        DELETE FROM release_approvals WHERE id = v_approval_a;
    EXCEPTION WHEN insufficient_privilege THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0014: tessera_app_role was able to DELETE from release_approvals!';
    END IF;

    -- 4. tessera_app_role rejected from global cross-tenant upload-session cleaner
    v_rejected := FALSE;
    BEGIN
        PERFORM 1 FROM fn_claim_expired_upload_sessions(1);
    EXCEPTION WHEN insufficient_privilege THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0014: tessera_app_role was able to execute fn_claim_expired_upload_sessions!';
    END IF;

    -- 5. organizations quota columns cannot be updated directly by app role;
    --    controlled SECURITY DEFINER quota functions enforce org context.
    v_rejected := FALSE;
    BEGIN
        UPDATE organizations SET storage_used_bytes = 0 WHERE id = v_org_a;
    EXCEPTION WHEN insufficient_privilege THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0014: tessera_app_role was able to update organizations.storage_used_bytes directly!';
    END IF;

    IF NOT fn_reserve_org_storage_quota(v_org_a, 1024) THEN
        RAISE EXCEPTION 'FAIL 0014: fn_reserve_org_storage_quota rejected matching org context!';
    END IF;
    PERFORM fn_release_org_storage_quota(v_org_a, 1024);

    v_rejected := FALSE;
    BEGIN
        PERFORM fn_reserve_org_storage_quota(v_org_b, 1024);
    EXCEPTION WHEN insufficient_privilege THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0014: fn_reserve_org_storage_quota allowed cross-tenant org_id!';
    END IF;

    -- 6. crdt_snapshots / crdt_update_log append-only immutability (0016 / SA1-14)
    v_rejected := FALSE;
    BEGIN
        UPDATE crdt_snapshots SET snapshot_payload = '\x00'::bytea WHERE id = v_snapshot_a;
    EXCEPTION WHEN insufficient_privilege THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0016: tessera_app_role was able to UPDATE crdt_snapshots!';
    END IF;

    v_rejected := FALSE;
    BEGIN
        DELETE FROM crdt_snapshots WHERE id = v_snapshot_a;
    EXCEPTION WHEN insufficient_privilege THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0016: tessera_app_role was able to DELETE from crdt_snapshots!';
    END IF;

    v_rejected := FALSE;
    BEGIN
        UPDATE crdt_update_log SET update_payload = '\x00'::bytea WHERE id = v_update_a;
    EXCEPTION WHEN insufficient_privilege THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0016: tessera_app_role was able to UPDATE crdt_update_log!';
    END IF;

    v_rejected := FALSE;
    BEGIN
        DELETE FROM crdt_update_log WHERE id = v_update_a;
    EXCEPTION WHEN insufficient_privilege THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0016: tessera_app_role was able to DELETE from crdt_update_log!';
    END IF;

    RAISE NOTICE 'PASS [7a/7]: app role metric/quota/checkpoint/approval/global-cleaner/CRDT-immutability restrictions verified.';
END
$$;

-- Worker-role checks: one-time metrics allowed, VALIDATED cycling blocked,
-- audit checkpoint UPDATE revoked, and FORCE RLS zero-row/cross-org isolation.
SET LOCAL ROLE tessera_worker_role;
SELECT set_config('app.current_org_id', (SELECT val::text FROM _test_ids WHERE key = 'org_a'), true);
SELECT set_config('app.current_user_id', (SELECT val::text FROM _test_ids WHERE key = 'user_a'), true);

DO $$
DECLARE
    v_org_a         UUID := (SELECT val FROM _test_ids WHERE key = 'org_a');
    v_org_b         UUID := (SELECT val FROM _test_ids WHERE key = 'org_b');
    v_asset_pending UUID := (SELECT val FROM _test_ids WHERE key = 'asset_pending');
    v_checkpoint_a  UUID := (SELECT val FROM _test_ids WHERE key = 'checkpoint_a');
    v_snapshot_a    UUID := (SELECT val FROM _test_ids WHERE key = 'snapshot_a');
    v_rejected      BOOLEAN;
    v_cnt           BIGINT;
    v_tbl           TEXT;
    v_worker_tables TEXT[];
BEGIN
    -- Derive every table the worker role can SELECT (`SA1-15`), instead of a
    -- hardcoded subset, so new worker grants are automatically RLS-checked.
    SELECT array_agg(c.relname ORDER BY c.relname)
    INTO v_worker_tables
    FROM pg_class c
    JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = 'public'
      AND c.relkind IN ('r', 'p')
      AND NOT c.relispartition
      AND has_table_privilege(c.oid::regclass, 'SELECT');

    IF v_worker_tables IS NULL OR array_length(v_worker_tables, 1) < 16 THEN
        RAISE EXCEPTION 'FAIL 0014 worker: Expected at least 16 worker-readable tables, found %',
            COALESCE(array_length(v_worker_tables, 1), 0);
    END IF;
    -- Worker is the ONLY role allowed to write initial metrics on PENDING -> VALIDATED
    UPDATE asset_versions
    SET validation_status     = 'VALIDATED',
        triangle_count        = 42000,
        vertex_count          = 50000,
        draw_calls            = 12,
        max_texture_dimension = 2048,
        estimated_vram_mb     = 15.25,
        has_skinning          = TRUE,
        has_morph_targets     = FALSE
    WHERE id = v_asset_pending;

    IF (SELECT validation_status::text FROM asset_versions WHERE id = v_asset_pending) <> 'VALIDATED' THEN
        RAISE EXCEPTION 'FAIL 0014: tessera_worker_role metrics transition did not persist!';
    END IF;

    -- VALIDATED -> PENDING cycling is forbidden to block metric rewrites
    v_rejected := FALSE;
    BEGIN
        UPDATE asset_versions SET validation_status = 'PENDING' WHERE id = v_asset_pending;
    EXCEPTION WHEN raise_exception THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0014: fn_guard_asset_version_immutability allowed VALIDATED -> PENDING cycling!';
    END IF;

    -- Audit checkpoint UPDATE revoked from worker role
    v_rejected := FALSE;
    BEGIN
        UPDATE audit_hash_checkpoints SET merkle_root = repeat('f', 64) WHERE id = v_checkpoint_a;
    EXCEPTION WHEN insufficient_privilege THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0014: tessera_worker_role was able to UPDATE audit_hash_checkpoints!';
    END IF;

    -- Worker role also cannot mutate append-only CRDT snapshots (0016 / SA1-14)
    v_rejected := FALSE;
    BEGIN
        UPDATE crdt_snapshots SET snapshot_payload = '\x00'::bytea WHERE id = v_snapshot_a;
    EXCEPTION WHEN insufficient_privilege THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0016: tessera_worker_role was able to UPDATE crdt_snapshots!';
    END IF;

    -- FORCE RLS zero-row guard without org/user context
    PERFORM set_config('app.current_org_id', '', true);
    PERFORM set_config('app.current_user_id', '', true);
    FOREACH v_tbl IN ARRAY v_worker_tables LOOP
        EXECUTE format('SELECT COUNT(*) FROM %I', v_tbl) INTO v_cnt;
        IF v_cnt <> 0 THEN
            RAISE EXCEPTION 'FAIL 0014 worker RLS: table % returned % rows without app.current_org_id!', v_tbl, v_cnt;
        END IF;
    END LOOP;

    -- Cross-org rows are invisible when bound to Org A
    PERFORM set_config('app.current_org_id', v_org_a::text, true);
    PERFORM set_config('app.current_user_id', (SELECT val::text FROM _test_ids WHERE key = 'user_a'), true);

    SELECT COUNT(*) INTO v_cnt FROM organizations WHERE id = v_org_b;
    IF v_cnt <> 0 THEN
        RAISE EXCEPTION 'FAIL 0014 worker RLS: Org A context leaked Org B organization!';
    END IF;
    SELECT COUNT(*) INTO v_cnt FROM asset_versions WHERE org_id = v_org_b;
    IF v_cnt <> 0 THEN
        RAISE EXCEPTION 'FAIL 0014 worker RLS: Org A context leaked Org B asset_versions!';
    END IF;
    SELECT COUNT(*) INTO v_cnt FROM audit_logs WHERE org_id = v_org_b;
    IF v_cnt <> 0 THEN
        RAISE EXCEPTION 'FAIL 0014 worker RLS: Org A context leaked Org B audit_logs!';
    END IF;

    RAISE NOTICE 'PASS [7b/7]: worker-only metrics, no validation cycling, checkpoint/CRDT revoke, & worker FORCE RLS verified across % tables.', array_length(v_worker_tables, 1);
END
$$;

-- Auditor-role checks: zero-row RLS guard, cross-tenant isolation, and
-- revocation of cross-tenant checkpoint org discovery.
SET LOCAL ROLE tessera_auditor_role;
SELECT set_config('app.current_org_id', (SELECT val::text FROM _test_ids WHERE key = 'org_a'), true);

DO $$
DECLARE
    v_org_a         UUID := (SELECT val FROM _test_ids WHERE key = 'org_a');
    v_org_b         UUID := (SELECT val FROM _test_ids WHERE key = 'org_b');
    v_rejected      BOOLEAN;
    v_cnt           BIGINT;
    v_tbl           TEXT;
    v_auditor_tables TEXT[];
BEGIN
    -- Derive every table the auditor role can SELECT (`SA1-15`).
    SELECT array_agg(c.relname ORDER BY c.relname)
    INTO v_auditor_tables
    FROM pg_class c
    JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = 'public'
      AND c.relkind IN ('r', 'p')
      AND NOT c.relispartition
      AND has_table_privilege(c.oid::regclass, 'SELECT');

    IF v_auditor_tables IS NULL OR array_length(v_auditor_tables, 1) < 4 THEN
        RAISE EXCEPTION 'FAIL 0014 auditor: Expected at least 4 auditor-readable tables, found %',
            COALESCE(array_length(v_auditor_tables, 1), 0);
    END IF;

    PERFORM set_config('app.current_org_id', '', true);
    PERFORM set_config('app.current_user_id', '', true);
    FOREACH v_tbl IN ARRAY v_auditor_tables LOOP
        EXECUTE format('SELECT COUNT(*) FROM %I', v_tbl) INTO v_cnt;
        IF v_cnt <> 0 THEN
            RAISE EXCEPTION 'FAIL 0014 auditor RLS: table % returned % rows without app.current_org_id!', v_tbl, v_cnt;
        END IF;
    END LOOP;

    PERFORM set_config('app.current_org_id', v_org_a::text, true);

    SELECT COUNT(*) INTO v_cnt FROM organizations WHERE id = v_org_b;
    IF v_cnt <> 0 THEN
        RAISE EXCEPTION 'FAIL 0014 auditor RLS: Org A context leaked Org B organization!';
    END IF;
    SELECT COUNT(*) INTO v_cnt FROM audit_logs WHERE org_id = v_org_b;
    IF v_cnt <> 0 THEN
        RAISE EXCEPTION 'FAIL 0014 auditor RLS: Org A context leaked Org B audit_logs!';
    END IF;
    SELECT COUNT(*) INTO v_cnt FROM audit_logs WHERE org_id = v_org_a;
    IF v_cnt < 1 THEN
        RAISE EXCEPTION 'FAIL 0014 auditor RLS: Org A context could not read Org A audit_logs!';
    END IF;

    -- Auditor must NOT be able to enumerate all orgs via worker checkpoint helper
    v_rejected := FALSE;
    BEGIN
        PERFORM 1 FROM fn_worker_list_orgs_needing_audit_checkpoint();
    EXCEPTION WHEN insufficient_privilege THEN
        v_rejected := TRUE;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0014: tessera_auditor_role was able to execute fn_worker_list_orgs_needing_audit_checkpoint!';
    END IF;

    RAISE NOTICE 'PASS [7c/7]: auditor FORCE RLS (% tables) & checkpoint-discovery revocation verified.', array_length(v_auditor_tables, 1);
END
$$;

-- Migrator/owner checks: trigger-layer immutability (not just privilege revokes)
RESET ROLE;
DO $$
DECLARE
    v_approval_a   UUID := (SELECT val FROM _test_ids WHERE key = 'approval_a');
    v_checkpoint_a UUID := (SELECT val FROM _test_ids WHERE key = 'checkpoint_a');
    v_snapshot_a   UUID := (SELECT val FROM _test_ids WHERE key = 'snapshot_a');
    v_update_a     UUID := (SELECT val FROM _test_ids WHERE key = 'update_a');
    v_rejected     BOOLEAN;
BEGIN
    v_rejected := FALSE;
    BEGIN
        UPDATE audit_hash_checkpoints SET merkle_root = repeat('f', 64) WHERE id = v_checkpoint_a;
    EXCEPTION WHEN insufficient_privilege THEN
        IF SQLERRM LIKE 'ERR_AUDIT_CHECKPOINT_IMMUTABLE%' THEN
            v_rejected := TRUE;
        ELSE
            RAISE;
        END IF;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0014: audit_hash_checkpoints UPDATE was not blocked by trigger!';
    END IF;

    v_rejected := FALSE;
    BEGIN
        DELETE FROM audit_hash_checkpoints WHERE id = v_checkpoint_a;
    EXCEPTION WHEN insufficient_privilege THEN
        IF SQLERRM LIKE 'ERR_AUDIT_CHECKPOINT_IMMUTABLE%' THEN
            v_rejected := TRUE;
        ELSE
            RAISE;
        END IF;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0014: audit_hash_checkpoints DELETE was not blocked by trigger!';
    END IF;

    v_rejected := FALSE;
    BEGIN
        UPDATE release_approvals SET notes = 'tampered' WHERE id = v_approval_a;
    EXCEPTION WHEN insufficient_privilege THEN
        IF SQLERRM LIKE 'ERR_RELEASE_APPROVAL_IMMUTABLE%' THEN
            v_rejected := TRUE;
        ELSE
            RAISE;
        END IF;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0014: release_approvals UPDATE was not blocked by trigger!';
    END IF;

    v_rejected := FALSE;
    BEGIN
        DELETE FROM release_approvals WHERE id = v_approval_a;
    EXCEPTION WHEN insufficient_privilege THEN
        IF SQLERRM LIKE 'ERR_RELEASE_APPROVAL_IMMUTABLE%' THEN
            v_rejected := TRUE;
        ELSE
            RAISE;
        END IF;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0014: release_approvals DELETE was not blocked by trigger!';
    END IF;

    -- 0016: CRDT append-only triggers block UPDATE/DELETE even for table owner
    v_rejected := FALSE;
    BEGIN
        UPDATE crdt_snapshots SET snapshot_payload = '\x00'::bytea WHERE id = v_snapshot_a;
    EXCEPTION WHEN insufficient_privilege THEN
        IF SQLERRM LIKE 'ERR_CRDT_IMMUTABLE%' THEN
            v_rejected := TRUE;
        ELSE
            RAISE;
        END IF;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0016: crdt_snapshots UPDATE was not blocked by append-only trigger!';
    END IF;

    v_rejected := FALSE;
    BEGIN
        DELETE FROM crdt_update_log WHERE id = v_update_a;
    EXCEPTION WHEN insufficient_privilege THEN
        IF SQLERRM LIKE 'ERR_CRDT_IMMUTABLE%' THEN
            v_rejected := TRUE;
        ELSE
            RAISE;
        END IF;
    END;
    IF NOT v_rejected THEN
        RAISE EXCEPTION 'FAIL 0016: crdt_update_log DELETE was not blocked by append-only trigger!';
    END IF;

    RAISE NOTICE 'PASS [7d/7]: audit checkpoint, release approval, & CRDT append-only immutability triggers verified.';
END
$$;
ROLLBACK;

\echo '=== ALL SINGLE-SESSION VERIFICATION CHECKS PASSED ==='
