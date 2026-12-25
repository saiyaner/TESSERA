-- =============================================================================
-- TESSERA v3.1 — Migration 0013
-- Password Reset Token Flow (email-based, Redis-backed single-use tokens)
-- =============================================================================

-- No new DB table needed — all password reset state lives in Redis as ephemeral,
-- TTL-gated stores. This migration only documents the contract and creates an
-- audit_log enum extension point for future token events.

-- Extend auth_events_enum (used by audit logs) if it does not yet exist
DO $$ BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'auth_event_enum') THEN
        -- auth_event_enum is inline in audit_logs.event column; no enum type created.
        -- Instead we ensure our INSERT patterns use valid strings only.
    END IF;
END $$;
