-- =============================================================================
-- TESSERA v3.1 — Migration 0008
-- Controlled Worker Queue Claim (`SKIP LOCKED`), Job Reaper, Lock Reaper,
-- Outbox Relay, Expiring Upload Cleaner, & Audit Checkpoint Helpers
-- Preserves `FORCE ROW LEVEL SECURITY` (`AC-03`) for `tessera_worker_role`
-- =============================================================================

-- 1. Atomic Job Claim (`FOR UPDATE SKIP LOCKED`) allocating a fresh `worker_attempt_id`
--    and a 45-second lease. After claiming, the worker sets `SET LOCAL app.current_org_id`
--    so all data reads/writes remain strictly confined to the claimed job's tenant via FORCE RLS.
CREATE OR REPLACE FUNCTION fn_worker_claim_next_job(
    p_worker_id TEXT,
    p_lease_seconds INTEGER DEFAULT 45
)
RETURNS TABLE (
    job_id              UUID,
    org_id              UUID,
    scene_id            UUID,
    branch_id           UUID,
    asset_version_id    UUID,
    job_type            job_type_enum,
    attempt_count       SMALLINT,
    max_attempts        SMALLINT,
    worker_attempt_id   UUID,
    lease_expires_at    TIMESTAMPTZ
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
    v_job_id UUID;
BEGIN
    SELECT j.id
    INTO v_job_id
    FROM asset_processing_jobs j
    WHERE j.status = 'QUEUED'
      AND j.next_retry_at <= NOW()
    ORDER BY j.priority DESC, j.next_retry_at ASC, j.created_at ASC
    LIMIT 1
    FOR UPDATE SKIP LOCKED;

    IF v_job_id IS NULL THEN
        RETURN;
    END IF;

    RETURN QUERY
    UPDATE asset_processing_jobs j
    SET status            = 'RUNNING',
        attempt_count     = j.attempt_count + 1,
        worker_id         = p_worker_id,
        worker_attempt_id = gen_random_uuid(),
        started_at        = COALESCE(j.started_at, NOW()),
        last_heartbeat_at = NOW(),
        lease_expires_at  = NOW() + make_interval(secs => p_lease_seconds),
        updated_at        = NOW()
    WHERE j.id = v_job_id
    RETURNING
        j.id,
        j.org_id,
        j.scene_id,
        j.branch_id,
        j.asset_version_id,
        j.job_type,
        j.attempt_count,
        j.max_attempts,
        j.worker_attempt_id,
        j.lease_expires_at;
END;
$$;

REVOKE ALL ON FUNCTION fn_worker_claim_next_job(TEXT, INTEGER) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_worker_claim_next_job(TEXT, INTEGER) TO tessera_worker_role;

-- 2. Job Reaper (`idx_partial_jobs_expired_leases`): recovers expired `RUNNING` jobs
--    back to `QUEUED` with exponential backoff + jitter (`2^attempt * 10s + jitter`),
--    or transitions to `DEAD_LETTER` when `attempt_count >= max_attempts`.
--    Never deletes or alters `asset_versions.raw_storage_key`.
CREATE OR REPLACE FUNCTION fn_worker_reap_expired_leases(p_backoff_base_seconds DOUBLE PRECISION DEFAULT 10.0)
RETURNS TABLE (
    job_id          UUID,
    org_id          UUID,
    new_status      job_status_enum,
    attempt_count   SMALLINT,
    next_retry_at   TIMESTAMPTZ
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
BEGIN
    RETURN QUERY
    WITH expired AS (
        SELECT j.id, j.org_id, j.attempt_count, j.max_attempts
        FROM asset_processing_jobs j
        WHERE j.status = 'RUNNING'
          AND j.lease_expires_at <= NOW()
        FOR UPDATE SKIP LOCKED
    )
    UPDATE asset_processing_jobs j
    SET status = CASE
            WHEN e.attempt_count >= e.max_attempts THEN 'DEAD_LETTER'::job_status_enum
            ELSE 'QUEUED'::job_status_enum
        END,
        worker_id         = NULL,
        worker_attempt_id = NULL,
        lease_expires_at  = NULL,
        next_retry_at     = CASE
            WHEN e.attempt_count >= e.max_attempts THEN NOW()
            ELSE NOW() + make_interval(
                secs => (power(2.0, e.attempt_count::DOUBLE PRECISION) * p_backoff_base_seconds)
                      + (random() * (p_backoff_base_seconds * 0.5))
            )
        END,
        error_message     = COALESCE(j.error_message, 'worker lease expired; reaped by Job Reaper'),
        updated_at        = NOW()
    FROM expired e
    WHERE j.id = e.id
    RETURNING j.id, j.org_id, j.status, j.attempt_count, j.next_retry_at;
END;
$$;

REVOKE ALL ON FUNCTION fn_worker_reap_expired_leases(DOUBLE PRECISION) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_worker_reap_expired_leases(DOUBLE PRECISION) TO tessera_worker_role;

-- 3. Lock Reaper (`idx_partial_node_locks_expires`, runs every 3s): releases expired
--    active node leases and returns them for `NodeLockExpired` broadcast.
CREATE OR REPLACE FUNCTION fn_worker_reap_expired_node_locks()
RETURNS TABLE (
    org_id          UUID,
    branch_id       UUID,
    node_id         TEXT,
    fencing_token   BIGINT
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
BEGIN
    RETURN QUERY
    WITH expired AS (
        SELECT l.id
        FROM scene_node_locks l
        WHERE l.released_at IS NULL
          AND l.expires_at <= NOW()
        FOR UPDATE SKIP LOCKED
    )
    UPDATE scene_node_locks l
    SET released_at = NOW()
    FROM expired e
    WHERE l.id = e.id
    RETURNING l.org_id, l.branch_id, l.node_id, l.fencing_token;
END;
$$;

REVOKE ALL ON FUNCTION fn_worker_reap_expired_node_locks() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_worker_reap_expired_node_locks() TO tessera_worker_role;

-- 4. Outbox Relay claim (`idx_partial_outbox_pending`): atomically claims pending events
--    ordered by `(created_at, branch_sequence)` for Redis/WebSocket fan-out.
CREATE OR REPLACE FUNCTION fn_worker_claim_outbox_batch(p_limit INTEGER DEFAULT 50)
RETURNS TABLE (
    event_id        UUID,
    org_id          UUID,
    aggregate_type  TEXT,
    aggregate_id    UUID,
    event_type      TEXT,
    payload         JSONB
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
BEGIN
    RETURN QUERY
    WITH picked AS (
        SELECT o.id
        FROM outbox_events o
        WHERE o.status IN ('PENDING', 'FAILED')
          AND o.next_retry_at <= NOW()
        ORDER BY o.created_at ASC, COALESCE((o.payload->>'branch_sequence')::BIGINT, 0) ASC
        LIMIT p_limit
        FOR UPDATE SKIP LOCKED
    )
    UPDATE outbox_events o
    SET status        = 'PROCESSING',
        attempt_count = o.attempt_count + 1
    FROM picked p
    WHERE o.id = p.id
    RETURNING o.id, o.org_id, o.aggregate_type, o.aggregate_id, o.event_type, o.payload;
END;
$$;

REVOKE ALL ON FUNCTION fn_worker_claim_outbox_batch(INTEGER) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_worker_claim_outbox_batch(INTEGER) TO tessera_worker_role;

-- 5. Expiring Upload Sessions cleaner helper (`idx_partial_upload_sessions_expiring`, 15m interval)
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
        SELECT s.id
        FROM asset_upload_sessions s
        WHERE s.status IN ('INITIATED', 'UPLOADING')
          AND s.expires_at <= NOW()
        ORDER BY s.expires_at ASC
        LIMIT p_limit
        FOR UPDATE SKIP LOCKED
    )
    UPDATE asset_upload_sessions s
    SET status     = 'EXPIRED',
        updated_at = NOW()
    FROM expired e
    WHERE s.id = e.id
    RETURNING s.id, s.org_id, s.s3_multipart_upload_id, s.raw_storage_key;
END;
$$;

REVOKE ALL ON FUNCTION fn_claim_expired_upload_sessions(INTEGER) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_claim_expired_upload_sessions(INTEGER) TO tessera_app_role, tessera_worker_role;

-- 6. Audit Checkpointer org discovery: returns orgs that have uncheckpointed audit events
CREATE OR REPLACE FUNCTION fn_worker_list_orgs_needing_audit_checkpoint()
RETURNS TABLE (
    org_id                  UUID,
    last_checkpointed_seq   BIGINT,
    head_chain_sequence     BIGINT
)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT
        h.org_id,
        COALESCE(MAX(c.end_chain_sequence), 0) AS last_checkpointed_seq,
        h.last_chain_sequence AS head_chain_sequence
    FROM audit_chain_heads h
    LEFT JOIN audit_hash_checkpoints c ON c.org_id = h.org_id
    GROUP BY h.org_id, h.last_chain_sequence
    HAVING h.last_chain_sequence > COALESCE(MAX(c.end_chain_sequence), 0);
$$;

REVOKE ALL ON FUNCTION fn_worker_list_orgs_needing_audit_checkpoint() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_worker_list_orgs_needing_audit_checkpoint() TO tessera_worker_role, tessera_auditor_role;
