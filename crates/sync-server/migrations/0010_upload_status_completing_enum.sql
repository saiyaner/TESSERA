-- =============================================================================
-- TESSERA v3.1 — Migration 0010
-- Add 'COMPLETING' value to `upload_status_enum` for atomic completion claims
-- (Committed separately prior to Migration 0011 to avoid PostgreSQL 55P04)
-- =============================================================================

ALTER TYPE upload_status_enum ADD VALUE IF NOT EXISTS 'COMPLETING';
