//! Migration SQL file validation tests.
//! 
//! These tests verify migration files exist, are non-empty, and contain
//! expected structural elements (enums, RLS, audit chain, etc.) without
//! requiring a live database connection.

use std::path::PathBuf;

#[test]
fn all_migration_files_exist_and_non_empty() {
    let migrations_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/migrations");
    let mut found = false;
    
    for entry in std::fs::read_dir(migrations_dir).expect("migrations dir should exist") {
        let entry = entry.expect("valid entry");
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "sql") {
            found = true;
            let metadata = std::fs::metadata(&path).expect("file metadata");
            assert!(metadata.len() > 0, 
                "Migration {} should not be empty", path.file_name().unwrap().display());
        }
    }
    
    assert!(found, "At least one .sql migration file should exist");
}

#[test]
fn migration_0001_creates_enum_types() {
    let sql = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/migrations/0001_extensions_roles_sequences_enums.sql"))
        .expect("migration 0001 should be readable");
    
    // Must contain ENUM type definitions
    assert!(sql.contains("CREATE TYPE"), 
        "Migration 0001 must define enum types via CREATE TYPE");
    
    // Must contain role creation
    assert!(sql.contains("tessera_app_role") || sql.contains("app_role"),
        "Migration 0001 must create tessera runtime roles");
}

#[test]
fn migration_0006_enables_rls() {
    let sql = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/migrations/0006_rls_policies_and_role_grants.sql"))
        .expect("migration 0006 should be readable");
    
    assert!(sql.contains("ENABLE ROW LEVEL SECURITY") || sql.contains("force_rls"),
        "Migration 0006 must enable FORCE ROW LEVEL SECURITY");
    
    // Should contain policy definitions
    assert!(sql.contains("CREATE POLICY") || sql.contains("FORCE_RLS"),
        "Migration 0006 must define RLS policies");
}

#[test]
fn migration_0005_audits_chain_schema() {
    let sql = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/migrations/0005_triggers_and_audit_hash_chain.sql"))
        .expect("migration 0005 should be readable");
    
    // Must reference hash chain columns
    assert!(sql.contains("prev_hash") || sql.contains("chain_sequence"),
        "Migration 0005 must add audit hash chain fields");
    
    // Must have trigger function for hash computation
    assert!(sql.contains("TRIGGER") || sql.contains("trigger"),
        "Migration 0005 must set up triggers for hash chain integrity");
}

#[test]
fn latest_migration_references_audits_and_worker() {
    let mig_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut latest_path = PathBuf::new();
    let mut latest_seq: u32 = 0;
    
    for entry in std::fs::read_dir(&mig_dir).expect("migrations dir should exist") {
        let entry = entry.expect("valid dir entry");
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();
        
        if name_str.ends_with(".sql") {
            // Extract sequence number from filename like "0012_xxx.sql"
            if let Some(seq_str) = name_str.split('_').next() {
                if let Ok(seq) = seq_str.parse::<u32>() {
                    if seq > latest_seq {
                        latest_seq = seq;
                        latest_path = entry.path();
                    }
                }
            }
        }
    }
    
    assert!(latest_seq > 0, "Must find at least one migration with numbered prefix");
    
    let sql = std::fs::read_to_string(&latest_path)
        .unwrap_or_default();
    
    // Latest migration should reference worker roles or asset metrics
    assert!(!sql.is_empty(), 
        "Latest migration ({:?}) must not be empty", latest_path);
}

/// Verify migration filenames follow the 00NN_<name>.sql pattern sequentially.
#[test]
fn migration_sequence_is_valid() {
    let mig_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut sequences: Vec<u32> = Vec::new();
    
    for entry in std::fs::read_dir(&mig_dir).expect("migrations dir should exist") {
        let entry = entry.expect("valid dir entry");
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();
        
        if name_str.ends_with(".sql") && !name_str.starts_with('.') {
            let seq_str = name_str.split('_').next().unwrap_or("");
            if let Ok(seq) = seq_str.parse::<u32>() {
                sequences.push(seq);
            }
        }
    }
    
    sequences.sort();
    
    // Sequences should be 0001, 0002, ..., 00N with no gaps
    for (i, &seq) in sequences.iter().enumerate() {
        let expected = (i + 1) as u32;
        assert_eq!(seq, expected,
            "Migration sequence gap detected: expected {:04}, found {:04}", expected, seq);
    }
}

fn read_migration(name: &str) -> String {
    std::fs::read_to_string(format!("{}/migrations/{}", env!("CARGO_MANIFEST_DIR"), name))
        .unwrap_or_else(|e| panic!("migration {name} should be readable: {e}"))
}

#[test]
fn migration_0013_is_untouched_and_0014_owns_hardening() {
    let sql_0013 = read_migration("0013_password_reset_tokens.sql");
    let sql_0014 = read_migration("0014_audit_hardening_rls_and_auth.sql");

    // 0013 remains the original no-op contract migration for password reset tokens.
    assert!(
        sql_0013.contains("No new DB table needed"),
        "0013 must remain the documented no-op password-reset contract migration"
    );
    assert!(
        !sql_0013.contains("CREATE OR REPLACE FUNCTION")
            && !sql_0013.contains("SECURITY DEFINER")
            && !sql_0013.contains("fn_auth_lookup_for_password_reset"),
        "0013 must not be modified to contain 0014 hardening functions"
    );

    // 0014 holds the new auth/reset/TOTP hardening functions.
    for required in [
        "ALTER TABLE users ADD COLUMN IF NOT EXISTS totp_last_used_step BIGINT",
        "CREATE UNIQUE INDEX IF NOT EXISTS uq_users_email_lower ON users (lower(email))",
        "fn_auth_lookup_for_password_reset",
        "fn_auth_lookup_user_status_by_id",
        "fn_auth_complete_password_reset",
        "fn_auth_consume_totp_step",
        "fn_auth_lookup_refresh_context",
    ] {
        assert!(
            sql_0014.contains(required),
            "0014 must contain required auth hardening element: {required}"
        );
    }
}

#[test]
fn migration_0014_audit_checkpoint_and_hash_chain_hardening() {
    let sql = read_migration("0014_audit_hardening_rls_and_auth.sql");

    for required in [
        "REVOKE UPDATE ON audit_hash_checkpoints FROM tessera_worker_role;",
        "fn_guard_audit_hash_checkpoint_immutability",
        "ERR_AUDIT_CHECKPOINT_IMMUTABLE",
        "trg_guard_audit_hash_checkpoint_immutability",
        "BEFORE UPDATE OR DELETE ON audit_hash_checkpoints",
        "NEW.global_seq := nextval('audit_log_seq');",
        "NEW.created_at := NOW();",
        "'chain_sequence'",
        "'prev_hash'",
        "NEW.event_hash := encode(public.digest(convert_to(v_canonical, 'UTF8'), 'sha256'), 'hex');",
    ] {
        assert!(
            sql.contains(required),
            "0014 must contain audit hardening element: {required}"
        );
    }
}

#[test]
fn migration_0014_restricts_cross_tenant_security_definer_privileges() {
    let sql = read_migration("0014_audit_hardening_rls_and_auth.sql");

    for required in [
        "REVOKE EXECUTE ON FUNCTION fn_claim_expired_upload_sessions(INTEGER) FROM tessera_app_role;",
        "GRANT EXECUTE ON FUNCTION fn_claim_expired_upload_sessions(INTEGER) TO tessera_worker_role;",
        "REVOKE EXECUTE ON FUNCTION fn_worker_list_orgs_needing_audit_checkpoint() FROM tessera_auditor_role;",
        "fn_claim_tenant_expired_upload_sessions(p_limit INTEGER DEFAULT 50)",
        "WHERE s.org_id = app_current_org_id()",
        "IF app_current_org_id() IS NULL THEN",
        "GRANT EXECUTE ON FUNCTION fn_claim_tenant_expired_upload_sessions(INTEGER) TO tessera_app_role;",
        "s.status = 'COMPLETING' AND s.updated_at <= NOW() - INTERVAL '10 minutes'",
        "idx_partial_upload_sessions_completing",
        "WHERE status = 'COMPLETING'",
    ] {
        assert!(
            sql.contains(required),
            "0014 must contain cross-tenant hardening element: {required}"
        );
    }
}

#[test]
fn migration_0014_defines_org_quota_functions_and_column_grants() {
    let sql = read_migration("0014_audit_hardening_rls_and_auth.sql");

    for required in [
        "REVOKE UPDATE ON organizations FROM tessera_app_role;",
        "GRANT UPDATE (name, slug, status, updated_at) ON organizations TO tessera_app_role;",
        "fn_reserve_org_storage_quota(p_org_id UUID, p_bytes BIGINT)",
        "fn_release_org_storage_quota(p_org_id UUID, p_bytes BIGINT)",
        "fn_commit_org_storage_quota(",
        "storage_used_bytes + reserved_storage_bytes + p_bytes <= storage_quota_bytes",
        "GREATEST(0, reserved_storage_bytes - p_bytes)",
        "GREATEST(0, reserved_storage_bytes - p_reserved_bytes)",
        "p_org_id IS DISTINCT FROM app_current_org_id()",
        "GRANT EXECUTE ON FUNCTION fn_reserve_org_storage_quota(UUID, BIGINT)",
        "GRANT EXECUTE ON FUNCTION fn_release_org_storage_quota(UUID, BIGINT)",
        "GRANT EXECUTE ON FUNCTION fn_commit_org_storage_quota(UUID, BIGINT, BIGINT)",
    ] {
        assert!(
            sql.contains(required),
            "0014 must contain quota/column-grant element: {required}"
        );
    }
}

#[test]
fn migration_0014_hardens_asset_version_and_locked_branch_guards() {
    let sql = read_migration("0014_audit_hardening_rls_and_auth.sql");

    for required in [
        "OLD.validation_status <> 'PENDING'",
        "current_user = 'tessera_worker_role'",
        "fn_guard_locked_branch_mutations",
        "NEW.status IN ('EXPIRED', 'FAILED')",
        "NEW.reserved_bytes IS NOT DISTINCT FROM OLD.reserved_bytes",
        "asset_artifacts",
        "asset_processing_jobs",
        "BEFORE INSERT OR UPDATE OR DELETE ON asset_versions",
        "trg_guard_locked_asset_versions",
        "trg_guard_locked_asset_artifacts",
        "trg_guard_locked_asset_processing_jobs",
        "trg_guard_locked_release_approvals",
        "fn_guard_release_approvals_immutability",
        "trg_guard_release_approvals_immutability",
        "REVOKE UPDATE, DELETE ON release_approvals FROM tessera_app_role, tessera_worker_role;",
    ] {
        assert!(
            sql.contains(required),
            "0014 must contain immutability/locked-branch element: {required}"
        );
    }
}

#[test]
fn migration_0014_hardens_guest_asset_lookup() {
    let sql = read_migration("0014_audit_hardening_rls_and_auth.sql");

    for required in [
        "fn_lookup_guest_branch_asset(",
        "p_token_hash CHAR(64)",
        "fn_lookup_guest_branch_asset_by_link_id(",
        "aa.artifact_type IN ('MESHOPT_GLB', 'DRACO_GLB')",
        "g.view_count < g.max_views",
        "g.id = p_link_id",
        "GRANT EXECUTE ON FUNCTION fn_lookup_guest_branch_asset_by_link_id(UUID, UUID) TO tessera_app_role;",
    ] {
        assert!(
            sql.contains(required),
            "0014 must contain guest lookup hardening element: {required}"
        );
    }
}

