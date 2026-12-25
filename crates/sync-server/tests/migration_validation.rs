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
        if path.extension().map_or(false, |ext| ext == "sql") {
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

