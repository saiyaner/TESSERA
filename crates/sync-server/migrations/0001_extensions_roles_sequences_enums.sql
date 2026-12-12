-- =============================================================================
-- TESSERA v3.1 — Migration 0001
-- Extensions, Non-Superuser Runtime Roles, Global Sequences, & 22 Domain ENUMs
-- =============================================================================

-- 1. Extensions
CREATE EXTENSION IF NOT EXISTS pgcrypto;

-- 2. Non-Superuser Runtime Roles (isolated from migrator/table owner `postgres`)
--    All tables remain owned by the migrator role so FORCE ROW LEVEL SECURITY
--    is strictly enforced for every runtime connection.
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'tessera_app_role') THEN
        CREATE ROLE tessera_app_role
            LOGIN
            NOSUPERUSER
            NOBYPASSRLS
            NOCREATEDB
            NOCREATEROLE
            NOREPLICATION
            PASSWORD 'change_me_app_password';
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'tessera_worker_role') THEN
        CREATE ROLE tessera_worker_role
            LOGIN
            NOSUPERUSER
            NOBYPASSRLS
            NOCREATEDB
            NOCREATEROLE
            NOREPLICATION
            PASSWORD 'change_me_worker_password';
    END IF;

    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'tessera_auditor_role') THEN
        CREATE ROLE tessera_auditor_role
            LOGIN
            NOSUPERUSER
            NOBYPASSRLS
            NOCREATEDB
            NOCREATEROLE
            NOREPLICATION
            PASSWORD 'change_me_auditor_password';
    END IF;
END
$$;

-- Tighten default schema privileges for least-privilege posture
REVOKE CREATE ON SCHEMA public FROM PUBLIC;

-- 3. Global Monotonic Sequences
CREATE SEQUENCE IF NOT EXISTS node_lock_fencing_seq
    AS BIGINT
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

CREATE SEQUENCE IF NOT EXISTS audit_log_seq
    AS BIGINT
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

-- 4. Domain ENUM Types (22 types)
CREATE TYPE user_status_enum AS ENUM (
    'ACTIVE',
    'SUSPENDED',
    'DEACTIVATED'
);

CREATE TYPE org_tier_enum AS ENUM (
    'FREE',
    'PRO',
    'ENTERPRISE'
);

CREATE TYPE org_status_enum AS ENUM (
    'ACTIVE',
    'SUSPENDED',
    'ARCHIVED'
);

CREATE TYPE org_role_enum AS ENUM (
    'ORG_OWNER',
    'ORG_ADMIN',
    'MEMBER'
);

CREATE TYPE member_status_enum AS ENUM (
    'INVITED',
    'ACTIVE',
    'SUSPENDED',
    'REMOVED'
);

CREATE TYPE workspace_role_enum AS ENUM (
    'ADMIN',
    'TECH_ARTIST',
    'REVIEWER',
    'VIEWER'
);

CREATE TYPE branch_status_enum AS ENUM (
    'OPEN',
    'MERGED',
    'ARCHIVED'
);

CREATE TYPE review_status_enum AS ENUM (
    'WIP',
    'QA_GATE',
    'CLIENT_REVIEW',
    'APPROVED',
    'REJECTED'
);

CREATE TYPE merge_status_enum AS ENUM (
    'OPEN',
    'CONFLICT_DETECTED',
    'READY_TO_MERGE',
    'MERGED',
    'CLOSED'
);

CREATE TYPE upload_status_enum AS ENUM (
    'INITIATED',
    'UPLOADING',
    'COMPLETED',
    'EXPIRED',
    'ABORTED',
    'FAILED'
);

CREATE TYPE artifact_type_enum AS ENUM (
    'MESHOPT_GLB',
    'DRACO_GLB',
    'KTX2_TEXTURES',
    'LOD0',
    'LOD1',
    'LOD2',
    'THUMBNAIL'
);

CREATE TYPE validation_status_enum AS ENUM (
    'PENDING',
    'VALIDATED',
    'FAILED'
);

CREATE TYPE budget_status_enum AS ENUM (
    'PENDING',
    'PASSED',
    'WARNING',
    'EXCEEDED',
    'OVERRIDDEN'
);

CREATE TYPE processing_status_enum AS ENUM (
    'PENDING',
    'PROCESSING',
    'COMPLETED',
    'FAILED'
);

CREATE TYPE job_type_enum AS ENUM (
    'SERVER_VALIDATE',
    'GEOMETRY_COMPRESS',
    'KTX2_TRANSCODE',
    'LOD_GENERATE',
    'THUMBNAIL_RENDER'
);

CREATE TYPE job_status_enum AS ENUM (
    'QUEUED',
    'RUNNING',
    'COMPLETED',
    'FAILED',
    'DEAD_LETTER'
);

CREATE TYPE snapshot_reason_enum AS ENUM (
    'INITIAL',
    'PERIODIC',
    'PRE_MERGE',
    'POST_MERGE',
    'RELEASE_LOCK',
    'MANUAL'
);

CREATE TYPE annotation_severity_enum AS ENUM (
    'INFO',
    'MINOR',
    'BLOCKER'
);

CREATE TYPE annotation_status_enum AS ENUM (
    'OPEN',
    'IN_PROGRESS',
    'RESOLVED',
    'WONT_FIX'
);

CREATE TYPE approval_decision_enum AS ENUM (
    'APPROVED',
    'REJECTED',
    'CHANGES_REQUESTED'
);

CREATE TYPE outbox_status_enum AS ENUM (
    'PENDING',
    'PROCESSING',
    'PUBLISHED',
    'FAILED',
    'DEAD_LETTER'
);

CREATE TYPE audit_actor_enum AS ENUM (
    'USER',
    'GUEST',
    'WORKER',
    'SYSTEM'
);
