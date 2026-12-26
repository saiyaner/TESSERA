#!/usr/bin/env bash
# =============================================================================
# TESSERA v3.1 Migration Verification Harness (`AUDIT-P2-05`)
#
# Migrations in `crates/sync-server/migrations/` are FORWARD-ONLY: there are no
# down/rollback SQL files. "Rollback" is a snapshot/PITR restore to a fresh
# database, not a reverse SQL script.
#
# This harness:
#   1. Runs static checks on every migration file (non-empty + required SQL
#      invariants for 0001/0005/0006/0013/0014).
#   2. When `MIGRATOR_DATABASE_URL` points at a DISPOSABLE PostgreSQL 16+
#      database owned by the migrator (`postgres`), applies all migrations with
#      `sqlx migrate run` and executes `tests/db_ac02_ac03_verify.sql`.
#   3. Refuses to run against runtime roles (`tessera_app_role`,
#      `tessera_worker_role`, `tessera_auditor_role`) and never claims to test
#      a non-existent down migration.
#
# Usage:
#   MIGRATOR_DATABASE_URL="postgres://postgres:pass@localhost:5432/tessera_free_test" \
#     ./scripts/test_migrate_rollback.sh
#
# Snapshot-restore verification (manual drill on a disposable host):
#   1. Take a snapshot of the pre-migration DB (`pg_dump -Fc` or volume/storage
#      snapshot) and record `SELECT MAX(version) FROM _sqlx_migrations`.
#   2. Run this harness to apply migrations to the disposable DB and verify it.
#   3. Restore the snapshot into a second disposable DB and confirm
#      `_sqlx_migrations` matches the pre-migration baseline, proving recovery.
# =============================================================================

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
MIGRATIONS_DIR="$ROOT_DIR/crates/sync-server/migrations"
VERIFY_SQL="$ROOT_DIR/tests/db_ac02_ac03_verify.sql"
DB_URL="${MIGRATOR_DATABASE_URL:-}"

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m' # No Color

PASSED=0
FAILED=0
SKIPPED=0

log_pass() { echo -e "${GREEN}PASS${NC}: $1"; PASSED=$((PASSED + 1)); }
log_fail() { echo -e "${RED}FAIL${NC}: $1"; FAILED=$((FAILED + 1)); }
log_skip() { echo -e "${YELLOW}SKIP${NC}: $1"; SKIPPED=$((SKIPPED + 1)); }
log_info() { echo -e "  -> $1"; }

get_migrations() {
    find "$MIGRATIONS_DIR" -maxdepth 1 -type f -name '*.sql' -print | sort
}

get_migration_name() {
    basename "$1" .sql
}

print_rollback_policy() {
    echo ""
    echo "Rollback policy (forward-only + snapshot restore):"
    echo "  - Migrations 0001-00NN have no down SQL; dropping tables is not a rollback test."
    echo "  - Production rollback = restore pre-migration PostgreSQL snapshot/PITR backup"
    echo "    into a fresh database and verify _sqlx_migrations matches the baseline."
    echo "  - To drill it: snapshot before migrating, run this harness on a disposable DB,"
    echo "    restore the snapshot into a second DB, and compare MAX(version) of _sqlx_migrations."
}

print_summary() {
    echo ""
    echo "==============================================="
    echo "Results: $PASSED passed, $FAILED failed, $SKIPPED skipped"
    echo "==============================================="
}

echo "==============================================="
echo "TESSERA Migration Verification Harness"
echo "==============================================="
echo ""

if [[ ! -d "$MIGRATIONS_DIR" ]]; then
    log_fail "Migrations directory not found: $MIGRATIONS_DIR"
    print_summary
    exit 1
fi

# -----------------------------------------------------------------------------
# 1. Static migration checks (no database required)
# -----------------------------------------------------------------------------
echo "--- Static Migration Validation ---"
MIG_COUNT=0
while IFS= read -r mig_file; do
    MIG_COUNT=$((MIG_COUNT + 1))
    local_name="$(get_migration_name "$mig_file")"
    if [[ -s "$mig_file" ]]; then
        log_pass "$local_name (non-empty: $(wc -l < "$mig_file") lines)"
    else
        log_fail "$local_name (empty file)"
    fi
done < <(get_migrations)

if [[ "$MIG_COUNT" -lt 1 ]]; then
    log_fail "No migration files found in $MIGRATIONS_DIR"
fi

echo ""
echo "--- Static Schema / Hardening Pattern Verification ---"

if grep -q "CREATE TYPE.*AS ENUM" "$MIGRATIONS_DIR"/0001*.sql; then
    log_pass "Migration 0001 contains ENUM type definitions"
else
    log_fail "Migration 0001 missing ENUM definitions"
fi

if grep -q "prev_hash\|event_hash\|chain_sequence" "$MIGRATIONS_DIR"/0005*.sql; then
    log_pass "Migration 0005 adds audit hash chain columns"
else
    log_fail "Migration 0005 missing audit hash chain"
fi

if grep -q "ALTER TABLE.*ENABLE ROW LEVEL SECURITY" "$MIGRATIONS_DIR"/0006*.sql; then
    log_pass "Migration 0006 enables RLS on tables"
else
    log_fail "Migration 0006 missing RLS statements"
fi

if grep -q "No new DB table needed" "$MIGRATIONS_DIR"/0013*.sql \
   && ! grep -q "CREATE OR REPLACE FUNCTION" "$MIGRATIONS_DIR"/0013*.sql; then
    log_pass "Migration 0013 remains the untouched no-op password-reset contract"
else
    log_fail "Migration 0013 was unexpectedly modified"
fi

if grep -q "fn_guard_audit_hash_checkpoint_immutability" "$MIGRATIONS_DIR"/0014*.sql \
   && grep -q "fn_auth_lookup_for_password_reset" "$MIGRATIONS_DIR"/0014*.sql \
   && grep -q "fn_claim_tenant_expired_upload_sessions" "$MIGRATIONS_DIR"/0014*.sql \
   && grep -q "fn_reserve_org_storage_quota" "$MIGRATIONS_DIR"/0014*.sql; then
    log_pass "Migration 0014 contains audit/auth/quota hardening functions"
else
    log_fail "Migration 0014 is missing required hardening functions"
fi

# -----------------------------------------------------------------------------
# 2. Disposable PostgreSQL verification (requires MIGRATOR_DATABASE_URL)
# -----------------------------------------------------------------------------
echo ""
echo "--- Disposable PostgreSQL Verification ---"

if [[ -z "$DB_URL" ]]; then
    log_skip "MIGRATOR_DATABASE_URL is not set; skipping sqlx migrate run + SQL verification"
    log_info "Set MIGRATOR_DATABASE_URL to a disposable DB owned by migrator/superuser (never tessera_app_role)."
    print_rollback_policy
    print_summary
    if [[ "$FAILED" -gt 0 ]]; then exit 1; fi
    exit 0
fi

MISSING_BINS=0
for bin in psql sqlx; do
    if ! command -v "$bin" >/dev/null 2>&1; then
        log_fail "Required CLI not found on PATH: $bin"
        MISSING_BINS=1
    fi
done
if [[ "$MISSING_BINS" -ne 0 ]]; then
    log_info "Install PostgreSQL client (psql) and sqlx-cli (cargo install sqlx-cli --no-default-features --features postgres)."
    print_rollback_policy
    print_summary
    exit 1
fi

if ! psql "$DB_URL" -Atqc "SELECT 1" >/dev/null 2>&1; then
    log_skip "PostgreSQL not reachable via MIGRATOR_DATABASE_URL; skipping live migration run"
    log_info "Start a disposable PostgreSQL 16+ database and retry."
    print_rollback_policy
    print_summary
    if [[ "$FAILED" -gt 0 ]]; then exit 1; fi
    exit 0
fi
log_pass "PostgreSQL connection OK via MIGRATOR_DATABASE_URL"

# Refuse runtime roles: migrations must run as the table-owner migrator identity.
DB_ROLE="$(psql "$DB_URL" -Atqc "SELECT current_user")"
case "$DB_ROLE" in
    tessera_app_role|tessera_worker_role|tessera_auditor_role)
        log_fail "MIGRATOR_DATABASE_URL must not connect as runtime role '$DB_ROLE'"
        log_info "Use the migrator/superuser connection string (e.g. postgres on a disposable DB)."
        print_rollback_policy
        print_summary
        exit 1
        ;;
    *)
        log_pass "MIGRATOR_DATABASE_URL connects as migrator role '$DB_ROLE' (not a runtime role)"
        ;;
esac

# Apply all forward-only migrations to the disposable database.
export DATABASE_URL="$DB_URL"
if sqlx migrate run --source "$MIGRATIONS_DIR"; then
    log_pass "sqlx migrate run applied migrations from $MIGRATIONS_DIR"
else
    log_fail "sqlx migrate run failed (see output above)"
fi

APPLIED_COUNT="$(psql "$DB_URL" -Atqc "SELECT COUNT(*) FROM _sqlx_migrations WHERE success = TRUE" 2>/dev/null || echo "missing")"
if [[ "$APPLIED_COUNT" == "$MIG_COUNT" ]]; then
    log_pass "_sqlx_migrations records all $MIG_COUNT successful migrations"
else
    log_fail "_sqlx_migrations count mismatch: expected $MIG_COUNT, found '$APPLIED_COUNT'"
fi

# Verify migration 0014 objects are actually installed in PostgreSQL catalogs.
TRIGGER_COUNT="$(psql "$DB_URL" -Atqc "
    SELECT COUNT(*)
    FROM pg_trigger t
    JOIN pg_class c ON c.oid = t.tgrelid
    JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = 'public'
      AND NOT t.tgisinternal
      AND t.tgname IN (
          'trg_guard_audit_hash_checkpoint_immutability',
          'trg_guard_locked_asset_versions',
          'trg_guard_locked_asset_artifacts',
          'trg_guard_locked_asset_processing_jobs',
          'trg_guard_locked_release_approvals',
          'trg_guard_release_approvals_immutability'
      )" 2>/dev/null || echo "0")"
if [[ "$TRIGGER_COUNT" == "6" ]]; then
    log_pass "Migration 0014 immutability & locked-branch triggers installed (6/6)"
else
    log_fail "Migration 0014 trigger check failed: expected 6, found '$TRIGGER_COUNT'"
fi

FUNCTION_COUNT="$(psql "$DB_URL" -Atqc "
    SELECT COUNT(*)
    FROM pg_proc p
    JOIN pg_namespace n ON n.oid = p.pronamespace
    WHERE n.nspname = 'public'
      AND p.proname IN (
          'fn_guard_audit_hash_checkpoint_immutability',
          'fn_audit_log_hash_chain',
          'fn_claim_expired_upload_sessions',
          'fn_claim_tenant_expired_upload_sessions',
          'fn_reserve_org_storage_quota',
          'fn_release_org_storage_quota',
          'fn_commit_org_storage_quota',
          'fn_auth_lookup_for_password_reset',
          'fn_auth_lookup_user_status_by_id',
          'fn_auth_complete_password_reset',
          'fn_auth_consume_totp_step',
          'fn_auth_lookup_refresh_context',
          'fn_guard_asset_version_immutability',
          'fn_guard_locked_branch_mutations',
          'fn_guard_release_approvals_immutability',
          'fn_lookup_guest_branch_asset',
          'fn_lookup_guest_branch_asset_by_link_id'
      )" 2>/dev/null || echo "0")"
if [[ "$FUNCTION_COUNT" == "17" ]]; then
    log_pass "Migration 0014 hardening functions installed (17/17)"
else
    log_fail "Migration 0014 function check failed: expected 17, found '$FUNCTION_COUNT'"
fi

# Run the SQL verification suite against the migrated disposable DB.
if [[ -f "$VERIFY_SQL" ]]; then
    if psql "$DB_URL" -v ON_ERROR_STOP=1 -f "$VERIFY_SQL"; then
        log_pass "tests/db_ac02_ac03_verify.sql passed against migrated DB"
    else
        log_fail "tests/db_ac02_ac03_verify.sql failed against migrated DB"
    fi
else
    log_skip "SQL verification file not found at $VERIFY_SQL"
fi

log_info "Latest migration: $(get_migration_name "$(get_migrations | tail -1)")"
print_rollback_policy
print_summary

if [[ "$FAILED" -gt 0 ]]; then
    exit 1
fi
exit 0
