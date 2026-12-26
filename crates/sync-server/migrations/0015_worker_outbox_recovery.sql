-- =============================================================================
-- TESSERA v3.1 — Migration 0015
-- Worker Outbox Stale PROCESSING Recovery (`AUDIT-P1-22` / `SA5-04`)
-- =============================================================================

-- Track when an outbox event entered PROCESSING so crashed/stalled relays can be
-- reclaimed after 2 minutes without duplicating active in-flight publishes.
ALTER TABLE outbox_events
    ADD COLUMN IF NOT EXISTS processing_started_at TIMESTAMPTZ;

-- Backfill any pre-existing PROCESSING rows so they become reclaimable once stale.
UPDATE outbox_events
SET processing_started_at = COALESCE(processing_started_at, created_at)
WHERE status = 'PROCESSING'
  AND processing_started_at IS NULL;

-- Fast scan for stale PROCESSING outbox events (relay crash recovery).
CREATE INDEX IF NOT EXISTS idx_partial_outbox_processing_stale
    ON outbox_events (processing_started_at ASC)
    WHERE status = 'PROCESSING';

-- Atomically claim PENDING/FAILED due events OR reclaim stale PROCESSING rows
-- (older than 2 minutes), stamping processing_started_at on every claim.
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
        WHERE (
                (o.status IN ('PENDING', 'FAILED') AND o.next_retry_at <= NOW())
                OR (
                    o.status = 'PROCESSING'
                    AND o.processing_started_at <= NOW() - INTERVAL '2 minutes'
                )
              )
        ORDER BY o.created_at ASC, COALESCE((o.payload->>'branch_sequence')::BIGINT, 0) ASC
        LIMIT p_limit
        FOR UPDATE SKIP LOCKED
    )
    UPDATE outbox_events o
    SET status                = 'PROCESSING',
        attempt_count         = o.attempt_count + 1,
        processing_started_at = NOW()
    FROM picked p
    WHERE o.id = p.id
    RETURNING o.id, o.org_id, o.aggregate_type, o.aggregate_id, o.event_type, o.payload;
END;
$$;

REVOKE ALL ON FUNCTION fn_worker_claim_outbox_batch(INTEGER) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION fn_worker_claim_outbox_batch(INTEGER) TO tessera_worker_role;
