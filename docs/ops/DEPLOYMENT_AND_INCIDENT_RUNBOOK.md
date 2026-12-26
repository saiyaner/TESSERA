# TESSERA v3.1 — Production Deployment & Incident Response Runbook

Operational runbook for `sync-server`, `asset-worker`, PostgreSQL 16+, Redis 7+, and MinIO/S3
(WORM audit anchors). Every environment variable, SQL role, migration, function, CLI command,
error code, and timing constant below was checked against the repository source of truth:

- `crates/sync-server/migrations/0001`–`0016`
- `crates/sync-server/src/{main,lib,db,error,s3,telemetry}.rs`,
  `src/auth/*`, `src/governance/mod.rs`, `src/uploads/mod.rs`, `src/collab/ws_hub.rs`
- `crates/asset-worker/src/{main,worker,reapers,s3,error}.rs`
- `docker-compose.yml`, `.env.example`, `infra/otel/otel-collector-config.yaml`, `infra/verify-wasm.mjs`
- `tests/db_ac02_ac03_verify.sql`, `scripts/test_migrate_rollback.sh`

> **Naming correction (important).** The WORM checkpoint signing key environment variable read by
> `asset-worker` is **`WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM`** (paired with
> `WORM_CHECKPOINT_KEY_ID`). No code reads `WORM_SIGNING_KEY_PEM`; setting only that name leaves a
> production/release `asset-worker` failing closed at boot.

> **Deployment topology fact.** `docker-compose.yml` provides only backing services (`minio`,
> `redis`, `otel-collector`, and `postgres` behind the `db-bootstrap` profile). It does **not**
> define `sync-server` or `asset-worker` services. Run the Rust binaries
> (`cargo build --release -p sync-server -p asset-worker`, then `target/release/sync-server` and
> `target/release/asset-worker`) under your own process manager/container runtime, or run them
> directly with `cargo run --release -p <crate>`. Compose publishes every host port to
> `127.0.0.1` only.

> **Inline operator snippets.** SQL, shell, and short helper snippets marked "operator helper" are
> examples to run from a trusted operator workstation. They are **not** shipped repository scripts;
> only `scripts/test_migrate_rollback.sh`, `tests/db_ac02_ac03_verify.sql`, and the npm/cargo
> commands referenced below exist in the repository.

---

## 1. Zero-Downtime Database Migrations (`0001`–`0016`) & RLS/WORM Verification

### 1.1 Migration model and pre-flight

Migrations are **forward-only** (`crates/sync-server/migrations/*.sql`, 16 files); there are no down
migrations. "Rollback" is snapshot/PITR restore to a fresh database (see §1.6). Neither
`sync-server` nor `asset-worker` runs migrations automatically at boot; `sqlx migrate run` is an
explicit operator step.

Pre-flight (run as migrator/owner, e.g. `postgres`):

```bash
# 0) Tooling
command -v psql && command -v sqlx

# 1) Pre-migration backup + PITR marker (record the baseline before changing anything)
pg_dump "$DATABASE_URL" -Fc -f "tessera_pre_migration_$(date -u +%Y%m%dT%H%M%SZ).dump"
psql "$DATABASE_URL" -Atqc "SELECT COALESCE(MAX(version),0), COUNT(*) FROM _sqlx_migrations;"
psql "$DATABASE_URL" -Atqc "SELECT version, description, success FROM _sqlx_migrations ORDER BY version;"

# 2) Blocking-data pre-check for 0014 (uq_users_email_lower)
psql "$DATABASE_URL" -Atqc \
  "SELECT lower(email), COUNT(*) FROM users GROUP BY 1 HAVING COUNT(*) > 1;"

# 3) Confirm no runtime role owns tables / no elevated runtime role
psql "$DATABASE_URL" -Atqc \
  "SELECT rolname, rolsuper, rolbypassrls, rolcreatedb, rolcreaterole
     FROM pg_roles
    WHERE rolname IN ('tessera_app_role','tessera_worker_role','tessera_auditor_role')
    ORDER BY rolname;"
```

- Any row from step 2 must be de-duplicated (case-insensitive) before `0014` can create the unique
  functional index `uq_users_email_lower`.
- `_sqlx_migrations` does not exist on a brand-new database; skip the baseline queries there.

### 1.2 PostgreSQL roles, credential setup, and boot guards

`0001_extensions_roles_sequences_enums.sql` installs `pgcrypto`, creates two sequences
(`node_lock_fencing_seq`, `audit_log_seq`), 22 enum types, and three login roles with
`NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION`:

| Role | Intended use | Connection env var |
| :--- | :--- | :--- |
| table owner / migrator (`postgres` in `.env.example`) | `sqlx migrate run`, bootstrap, backup/restore, admin SQL | `DATABASE_URL` (never given to runtime services) |
| `tessera_app_role` | `sync-server` runtime (`FORCE RLS` enforced) | `APP_DATABASE_URL` |
| `tessera_worker_role` | `asset-worker` runtime; optional `sync-server` upload-cleaner pool | `WORKER_DATABASE_URL` |
| `tessera_auditor_role` | read-only audit/verification role (no shipped daemon uses it) | none |

`0001` creates the roles idempotently (`IF NOT EXISTS`) with placeholder passwords
`change_me_app_password`, `change_me_worker_password`, `change_me_auditor_password`. It does not
update them on re-run. Replace all three before production and put the real passwords in the URLs:

```sql
ALTER ROLE tessera_app_role     PASSWORD '<strong-app-password>';
ALTER ROLE tessera_worker_role  PASSWORD '<strong-worker-password>';
ALTER ROLE tessera_auditor_role PASSWORD '<strong-auditor-password>';
```

Boot guards enforced by code (startup fails if violated):

- `sync-server` (`db::verify_non_superuser_role` via `APP_DATABASE_URL`): rejects any role with
  `rolsuper` or `rolbypassrls`; returns error code **`ERR_UNSAFE_DB_ROLE`**. `WORKER_DATABASE_URL`,
  when set on `sync-server`, is also opened through `build_app_pool` (same non-superuser check).
- `asset-worker` (`worker::build_worker_pool` via `WORKER_DATABASE_URL`): rejects `rolsuper` or
  `rolbypassrls` with `WorkerError::UnsafeDbRole` (`asset-worker refuses to run as privileged
  role ...`).
- Both roles have pool hygiene hook `RESET ALL` on connection release, preventing tenant
  `app.current_org_id` / `app.current_user_id` leakage across requests.
- `0006` has already revoked `CREATE ON SCHEMA public FROM PUBLIC` and applied `FORCE ROW LEVEL
  SECURITY` to every base table (23 tables including `users` and `audit_logs`). Never grant runtime
  roles table ownership or `BYPASSRLS`.

### 1.3 Migration inventory and expand/contract ordering

Apply in exact filename order (`sqlx migrate run` sorts by version). Do not edit or reorder applied
files (`0013`–`0015` are frozen; `0013` is an intentional no-op verified by the test harness).

| File | Contents |
| :--- | :--- |
| `0001_extensions_roles_sequences_enums.sql` | `pgcrypto`, 3 runtime roles, 2 sequences, 22 enums |
| `0002_core_tenant_and_scene_tables.sql` | `users`, `organizations`, `organization_members`, `workspaces`, `workspace_members`, `scenes`, `scene_branches`, `guest_share_links` |
| `0003_assets_collaboration_governance_tables.sql` | upload/asset tables, CRDT tables, locks, merge requests, annotations, `release_approvals`, `outbox_events`, `audit_chain_heads`, `audit_hash_checkpoints`, partitioned `audit_logs` (2026 Q1–2027 Q4 + default) |
| `0004_indexes_and_partial_indexes.sql` | tenant B-tree indexes + 7 partial indexes |
| `0005_triggers_and_audit_hash_chain.sql` | asset/branch/lock/audit immutability triggers, audit hash chain (`chain_sequence`, `prev_hash`, `event_hash`) |
| `0006_rls_policies_and_role_grants.sql` | `FORCE RLS` policies on all 23 tables, least-privilege grants, audit `UPDATE/DELETE/TRUNCATE` revocations |
| `0007_sync_server_crdt_sequence_and_override.sql` | `scene_branches.last_crdt_sequence`, override reason ≥ 20 chars, login lookup & guest redemption `SECURITY DEFINER` functions |
| `0008_worker_queue_and_reaper_functions.sql` | job claim/reap, node-lock reaper, outbox claim, expired-upload cleaner, audit-checkpoint org discovery functions |
| `0009_auth_primary_membership_lookup.sql` | `fn_auth_lookup_primary_org` |
| `0010_upload_status_completing_enum.sql` | adds `'COMPLETING'` to `upload_status_enum` (separate migration to avoid PostgreSQL `55P04`) |
| `0011_storage_quota_reservation.sql` | `organizations.reserved_storage_bytes`, `asset_upload_sessions.reserved_bytes`, `reservation_released_at`, quota bound check, updated `fn_claim_expired_upload_sessions` |
| `0012_asset_metrics_validation_and_branch_activation.sql` | `scenes.archived_at`, metric transition trigger, worker column grant on `scene_branches`, guest asset lookup |
| `0013_password_reset_tokens.sql` | intentional no-op contract (Redis-only reset tokens); must remain untouched |
| `0014_audit_hardening_rls_and_auth.sql` | checkpoint/release-approval immutability, hardened audit trigger, worker-only global upload cleaner (revoked from app role) + tenant-scoped cleaner, stale `COMPLETING` reclaim (> 10 min) + partial index, quota reserve/release/commit functions + column-level org grants, `users.totp_last_used_step`, `uq_users_email_lower`, password-reset/refresh/TOTP `SECURITY DEFINER` functions, worker-only asset metrics, expanded locked-branch triggers, hard `release_approvals` revokes, guest asset lookups |
| `0015_worker_outbox_recovery.sql` | `outbox_events.processing_started_at`, backfill, `idx_partial_outbox_processing_stale`, replaces `fn_worker_claim_outbox_batch` to reclaim `PROCESSING` older than 2 minutes |
| `0016_p3_audit_hardening.sql` | revokes CRDT `UPDATE/DELETE/TRUNCATE` + append-only triggers (`ERR_CRDT_IMMUTABLE`), fail-closed branch parent cycle/depth trigger |

**Expand/contract discipline.** All 16 migrations are additive or tightening; none drops or renames
an existing column/table. For zero-downtime upgrades:

1. **Expand / harden first (single migrator):**
   - `0001`–`0012` add columns/functions/indexes that older binaries can ignore.
   - `0014`–`0016` add functions, triggers, and revokes required by the current binaries. Current
     `sync-server` requires `fn_reserve_org_storage_quota`, `fn_release_org_storage_quota`,
     `fn_commit_org_storage_quota`, `fn_claim_tenant_expired_upload_sessions`, and
     `fn_auth_consume_totp_step`; current `asset-worker` requires `0015`'s
     `processing_started_at` / outbox claim function. **Apply migrations before rolling out new
     binaries.**
2. **Deploy new binaries** (`sync-server`, then `asset-worker`) with health/drain checks.
3. **Contract later:** any future destructive change (dropping old columns, tightening `NOT NULL`,
   removing old functions) must be a separate migration released only after every running binary
   no longer references the old shape.
4. **Locking caveat:** `sqlx migrate run` runs each file in a transaction; `ALTER TABLE`,
   `CREATE TRIGGER`, and non-`CONCURRENTLY` `CREATE INDEX` statements take locks that can briefly
   block writes. Schedule migration windows during low traffic, especially on large
   `audit_logs`/`outbox_events`. Never merge `0010` into `0011` or run enum `ALTER TYPE ... ADD
   VALUE` and immediate use inside one transaction (`55P04`).

### 1.4 Exact migration command

```bash
export MIGRATOR_DATABASE_URL="postgres://postgres:<migrator-password>@<db-host>:5432/tessera_db"

# Applies all pending files in crates/sync-server/migrations (0001..0016)
sqlx migrate run \
  --source crates/sync-server/migrations \
  --database-url "$MIGRATOR_DATABASE_URL"
```

Verify recorded state:

```bash
psql "$MIGRATOR_DATABASE_URL" -Atqc \
  "SELECT COUNT(*) FILTER (WHERE success), COUNT(*), MAX(version)
     FROM _sqlx_migrations;"
# Expected on a fully migrated DB: 16 | 16 | 16
```

### 1.5 RLS / WORM SQL verification & rollback harness

**Disposable-database harness** (`scripts/test_migrate_rollback.sh`, requires `bash`, `psql`,
`sqlx` on `PATH`):

```bash
# Create a disposable PostgreSQL 16+ database owned by migrator (e.g. tessera_migrate_test),
# never point this at production or at a runtime-role URL.
MIGRATOR_DATABASE_URL="postgres://postgres:<pw>@<host>:5432/tessera_migrate_test" \
  bash scripts/test_migrate_rollback.sh
```

Expected all-pass signature with a reachable disposable DB:

- 16 non-empty migration files (starts with `PASS: 0001_...` … `PASS: 0016_...`);
- 5 static checks: `0001` enums, `0005` hash-chain columns, `0006` RLS statements, `0013` untouched
  no-op, `0014` hardening functions;
- DB checks: connection OK; current user is not one of `tessera_app_role`,
  `tessera_worker_role`, `tessera_auditor_role` (script **refuses** those runtime roles); `sqlx
  migrate run --source "$MIGRATIONS_DIR"` PASS; `_sqlx_migrations` count == 16; 6 immutability /
  locked-branch triggers (`trg_guard_audit_hash_checkpoint_immutability`,
  `trg_guard_locked_asset_versions`, `trg_guard_locked_asset_artifacts`,
  `trg_guard_locked_asset_processing_jobs`, `trg_guard_locked_release_approvals`,
  `trg_guard_release_approvals_immutability`); 17 hardening functions; SQL verification suite PASS;
- final line: `Results: 28 passed, 0 failed, 0 skipped` and `Latest migration:
  0016_p3_audit_hardening` (if `MIGRATOR_DATABASE_URL` is unset, it performs only the 21 static
  checks and reports `21 passed, 0 failed, 1 skipped`, exit 0).

**Direct SQL verification** (`tests/db_ac02_ac03_verify.sql`):

```bash
psql "$MIGRATOR_DATABASE_URL" -v ON_ERROR_STOP=1 -f tests/db_ac02_ac03_verify.sql
```

Expected assertions (each failure raises an exception, aborting with non-zero exit):

- `\echo '=== [1/7] ...'`: `pgcrypto` installed; exactly 3 runtime roles and **none** has
  `rolsuper`/`rolbypassrls`/`rolcreatedb`/`rolcreaterole`; every public base/partitioned-parent
  table except `_sqlx_migrations` (catalog count ≥ 23, currently 23) is owned by the current
  migrator role (not a runtime role) and has `ENABLE` + `FORCE ROW LEVEL SECURITY`;
  `uq_users_email_lower` is a unique functional `lower(email)` index;
  `fn_guard_branch_parent_cycle` contains `v_depth_exceeded`; all 8 required partial indexes exist
  (`uq_partial_scenes_single_main_branch`, `idx_partial_jobs_runnable`,
  `idx_partial_jobs_expired_leases`, `idx_partial_outbox_pending`,
  `idx_partial_annotations_open_blockers`, `idx_partial_node_locks_expires`,
  `idx_partial_upload_sessions_expiring`, `idx_partial_upload_sessions_completing`). A
  case-insensitive duplicate email insert must raise `unique_violation`.
- `[2/7]`: seeds isolated fixtures for Org A / Org B (`users`, `organizations`,
  `organization_members`, `workspaces`, `workspace_members`, `scenes`, `scene_branches`,
  `guest_share_links`, `asset_versions`, `crdt_snapshots`, `crdt_update_log`,
  `release_approvals`, `audit_hash_checkpoints`) and a temp `_test_ids` table.
- `[3/7]`: AC-02 — committed event #1 and #2 get contiguous `chain_sequence` `{1,2}` despite a
  rolled-back transaction between them; `prev_hash` chains from 64 zeros; canonical 15-attribute
  JSON SHA-256 recomputation matches `event_hash`; a 1-character tamper changes the digest; Org B
  chain head starts at `1`.
- `[4a/7]`: AC-03 — `tessera_app_role` with no `app.current_org_id` sees 0 rows across every FORCE
  RLS table (≥ 23 tables, includes `users`). `[4b/7]`: with Org A context, Org B rows are invisible
  and cross-tenant composite-FK inserts fail with `23503` (`foreign_key_violation`).
- `[5/7]`: `tessera_app_role` receives `insufficient_privilege` (`42501`) on `UPDATE/DELETE
  audit_logs`, `DELETE audit_chain_heads`, `TRUNCATE audit_hash_checkpoints`.
- `[6/7]`: dual-actor `spatial_annotations` insert fails `check_violation`; asset `sha256_hash`
  mutation rejected; branch cycle rejected; writes to a release-locked branch's
  `crdt_update_log` rejected; transaction rolled back at end.
- `[7a/7]`: app-role metric write, `audit_hash_checkpoints` UPDATE, `release_approvals`
  UPDATE/DELETE, global `fn_claim_expired_upload_sessions(1)` execute, and direct
  `organizations.storage_used_bytes` UPDATE are all rejected; matching-org
  `fn_reserve_org_storage_quota(v_org_a, 1024)` succeeds then releases; cross-org reserve raises
  `insufficient_privilege`; CRDT snapshot/update-log UPDATE/DELETE rejected (`0016`).
- `[7b/7]`: worker-role `PENDING -> VALIDATED` metric write succeeds; `VALIDATED -> PENDING`
  cycling rejected; checkpoint UPDATE and CRDT snapshot UPDATE rejected; FORCE RLS sees 0 rows
  without org context and no Org B rows in Org A context (≥ 16 worker-readable tables).
- `[7c/7]`: auditor-role RLS zero-row/cross-org isolation (≥ 4 auditor-readable tables) and
  `fn_worker_list_orgs_needing_audit_checkpoint()` execute denied.
- `[7d/7]`: as migrator (triggers, not just grants), `audit_hash_checkpoints` UPDATE/DELETE raise
  `ERR_AUDIT_CHECKPOINT_IMMUTABLE`, `release_approvals` UPDATE/DELETE raise
  `ERR_RELEASE_APPROVAL_IMMUTABLE`, `crdt_snapshots` UPDATE and `crdt_update_log` DELETE raise
  `ERR_CRDT_IMMUTABLE`; final `ROLLBACK`.
- Final echo: `=== ALL SINGLE-SESSION VERIFICATION CHECKS PASSED ===`.

**CRITICAL operational warning:** `tests/db_ac02_ac03_verify.sql` **commits** its seeded fixtures
and audit events (Section 2 runs in autocommit and Section 3 commits three audit inserts). Run it
only against a disposable database or a restored clone/staging snapshot — **never against
production**, where it would pollute tenant data and the audit chain.

### 1.6 Rollback / PITR drill

There is no down-migration path. To roll back a failed migration:

1. Stop `sync-server` and `asset-worker` (graceful `SIGTERM`).
2. Restore the pre-migration `pg_dump -Fc` or PITR backup into a **fresh** database (do not
   overwrite the evidence database in place).
3. Point `DATABASE_URL`/`APP_DATABASE_URL`/`WORKER_DATABASE_URL` at the restored database, restart
   services, and confirm `SELECT MAX(version) FROM _sqlx_migrations` matches the recorded baseline.
4. Drill per `scripts/test_migrate_rollback.sh` header: snapshot pre-migration DB; run the harness
   against a disposable DB; restore the snapshot into a second disposable DB; compare
   `_sqlx_migrations` against baseline before relying on the backup.

---

## 2. Cryptographic Key Rotation

| Env var | Read by | Format | Consumed at | Rotation effect |
| :--- | :--- | :--- | :--- | :--- |
| `JWT_ED25519_PRIVATE_KEY_PEM` | `sync-server` (`AuthService::from_env`) | PKCS#8 PEM (literal `\n` accepted) or 64-hex-char 32-byte seed | every boot, in-memory only | signs & verifies all EdDSA access JWTs; **no key-ID or multi-key ring exists** |
| `TOTP_AES_256_KEY_HEX` | `sync-server` (`AuthService::from_env`) | exactly 64 hex chars = 32 bytes | every boot, in-memory only | AES-256-GCM encrypt/decrypt of `users.totp_secret_enc`; **no key version stored in blob** |
| `WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM` | `asset-worker` (`reapers::load_worm_signing_key_from_env`) | PKCS#8 PEM (literal `\n` accepted) or 64-hex-char 32-byte seed | every boot, in-memory only | Ed25519 signs WORM Merkle checkpoints; key ID is metadata only |
| `WORM_CHECKPOINT_KEY_ID` | `asset-worker` (`main.rs`) | free-form label, default `local-kms-ed25519` | every boot | written to checkpoint JSON and `audit_hash_checkpoints.kms_key_id` |

Fail-closed key policy: in production (`TESSERA_ENV`, `APP_ENV`, or `RUST_ENV` = `production`/`prod`),
missing `JWT_ED25519_PRIVATE_KEY_PEM` or `TOTP_AES_256_KEY_HEX` fails `sync-server` boot, and
missing `WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM` fails `asset-worker` boot. A release build with
all env vars unset is treated as production by `sync-server` (unless explicit non-prod value or
`ALLOW_DEV_AUTH_KEYS=true`); `asset-worker` treats an unset env as non-prod for S3 config but its
WORM loader still fails closed on release builds unless `ALLOW_DEV_WORM_KEY=true` (non-production
only; production always fails). Always set `TESSERA_ENV=production` explicitly.

### 2.1 `JWT_ED25519_PRIVATE_KEY_PEM` (Ed25519 JWT signing key)

**Honest current mechanics:** `AuthService` holds one `EncodingKey` and one `DecodingKey` built from
the single env value. JWT headers carry no `kid`; there is no previous-key grace window and no
multi-key verification. Rotation therefore happens at the boot boundary.

Planned rotation (retains refresh sessions, avoids mixed-key flapping):

1. Generate a new keypair offline, e.g. `openssl genpkey -algorithm ED25519 -out jwt_ed25519_new.pem`
   (or generate a 64-hex seed with `openssl rand -hex 32`). Store the private key in your secret
   manager; keep the old key archived only for audit, not in production runtime env.
2. Update `JWT_ED25519_PRIVATE_KEY_PEM` on **all** `sync-server` replicas and restart/cut over all
   of them to the same key. Do not run a mixed fleet longer than necessary: an old-key instance
   rejects new tokens and can re-issue old-key tokens on refresh, causing intermittent 401s.
3. Expected session impact:
   - **Refresh sessions survive** — `tessera_refresh_token` cookies reference opaque hashes in
     Redis (`tessera:refresh:*`), and `POST /api/v1/auth/refresh` does not verify the old JWT; it
     rotates the refresh token and signs a new 15-minute access JWT with the new key.
   - Existing access JWTs (TTL `ACCESS_TOKEN_TTL_SECS = 900` seconds) become invalid immediately
     (401 `ERR_UNAUTHORIZED`). Clients transparently recover on the next refresh; others must
     refresh or log in again. If zero 401s is mandatory, implement a key ring/`kid` code change
     first — the current code cannot overlap keys.
4. Smoke test: `POST /api/v1/auth/login` (or refresh) returns a new token that validates against
   every replica (`GET /api/v1/scenes` with `Authorization: Bearer <token>`).

Emergency rotation (key compromise):

1. Generate and deploy a new key as above across all replicas immediately (old tokens become
   untrusted once every replica has restarted).
2. Revoke all refresh sessions and tickets held in Redis (rate-limit/session keys are prefixed
   `tessera:refresh:`, `tessera:sessions:`, `tessera:family:`, `tessera:ws_ticket:`,
   `tessera:pwd_reset:`, `tessera:guest_asset:`). No admin "revoke all" HTTP endpoint exists;
   either run the Redis deletion directly (e.g. `REDISCLI_AUTH="$REDIS_PASSWORD" redis-cli --scan
   --pattern 'tessera:refresh:*'` then `DEL` matching keys, plus `tessera:sessions:*` and
   `tessera:family:*`) or have affected users complete password reset (which calls
   `revoke_all_sessions`). Delete `tessera:pwd_reset:*` and `tessera:ws_ticket:*` too.
   - Note: `DELETE /api/v1/auth/sessions` revokes only the caller's current refresh family;
     `DELETE /api/v1/auth/sessions/{session_id}` revokes one of the caller's own sessions.
3. Consider password resets for privileged users, audit `audit_logs` for suspicious
   `RELEASE_APPROVED_AND_LOCKED` / upload / guest-link actions, and rotate `tessera_app_role`
   credentials if the host was compromised.

### 2.2 `TOTP_AES_256_KEY_HEX` (AES-256-GCM TOTP secret encryption)

**Honest current mechanics:** `users.totp_secret_enc` stores `nonce (12 bytes) || AES-256-GCM
ciphertext+tag` using the single 32-byte key from `TOTP_AES_256_KEY_HEX`, with no AAD and no key-ID
prefix. Decryption failure surfaces as `AppError::Unauthorized("failed to decrypt TOTP secret")`
(HTTP 401 `ERR_UNAUTHORIZED`) on login, MFA verify, or release approval. Rotating the env var
without re-encrypting rows makes every existing TOTP user unable to log in/approve.

**Therefore rotation requires offline re-encryption** (no shipped rotation CLI/multi-key fallback
exists; do not restart with a new key until data is re-encrypted):

1. Generate new key: `openssl rand -hex 32` (must be exactly 64 hex chars / 32 bytes).
2. Quiesce `sync-server` (stop instances / block auth traffic) so no new MFA enrollments or
   `totp_secret_enc` writes occur during the conversion, and take a backup of the affected column:
   ```bash
   pg_dump "$DATABASE_URL" -Fc -t users -f users_pre_totp_rotation.dump
   psql "$DATABASE_URL" -Atqc \
     "SELECT id, encode(totp_secret_enc,'hex') FROM users WHERE totp_secret_enc IS NOT NULL;" \
     > totp_secrets_old.hex.tsv
   ```
   Keep this backup in restricted storage; it contains encrypted secrets under the old key.
3. With a vetted AES-256-GCM implementation (e.g. the `aes-gcm` crate or an audited library), for
   every row with `totp_secret_enc IS NOT NULL`: split `blob[0..12]` as nonce and `blob[12..]` as
   ciphertext+tag; decrypt with the old key; re-encrypt the same plaintext with the new key and a
   fresh random 12-byte nonce; produce `new_nonce || new_ciphertext_and_tag`; verify by decrypting
   with the new key and comparing plaintext. Sanity check: blob length ≥ `12 + 16` (for the
   20-byte TOTP secret emitted by `generate_totp_enrollment`, length is 48 bytes).
4. Update rows in a single transaction as migrator (`UPDATE users SET totp_secret_enc = $1,
   updated_at = NOW() WHERE id = $2`), leaving `totp_enabled`, `totp_verified_at`, and
   `totp_last_used_step` unchanged (monotonic replay protection remains valid).
5. Re-encrypt a sample row first, verify in a staging clone, then run the batch; compare row counts
   and confirm every new blob decrypts under the new key.
6. Set `TOTP_AES_256_KEY_HEX=<new-key>` on all `sync-server` replicas and start them together.
7. Smoke test: TOTP login (`POST /api/v1/auth/login` with `totp_code`), `/api/v1/auth/mfa/verify`,
   and a release approval. Keep the old key + backup offline until verification completes; if a
   row fails, stop `sync-server`, restore `users.totp_secret_enc` from backup, and restart with the
   old key.

**No grace window exists.** Running old and new keys simultaneously is not supported. If the old
key is lost/corrupted, existing TOTP users cannot decrypt; recovery requires resetting
`totp_enabled = FALSE, totp_secret_enc = NULL` for affected users (as migrator) and having them
re-enroll via `POST /api/v1/auth/mfa/enroll` then `/mfa/verify` — note `enroll_mfa_handler` returns
`ERR_MFA_ALREADY_ENABLED` while `totp_enabled = TRUE`, so the reset is mandatory. This breaks MFA
continuity and should be incident-approved and audited.

Emergency rotation (TOTP key compromise): rotate to a new key as above, and because all historical
secrets must be assumed exposed, additionally invalidate the secrets: force re-enrollment for all
TOTP users (new random secrets via `/mfa/enroll` after clearing `totp_enabled`/`totp_secret_enc`
per policy), revoke all Redis refresh sessions (`tessera:refresh:*`, `tessera:sessions:*`,
`tessera:family:*`), and review release-approval and login audit events.

### 2.3 WORM checkpoint key (`WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM` + `WORM_CHECKPOINT_KEY_ID`)

**Honest current mechanics:** `asset-worker` signs checkpoints with one Ed25519 key from env; the
signed payload is `tessera-worm-v1:{org_id}:{start}:{end}:{merkle_root}` (no key ID inside the
payload). `WORM_CHECKPOINT_KEY_ID` is stored as metadata in the checkpoint JSON and in
`audit_hash_checkpoints.kms_key_id`; historical rows retain the key ID used then. The server does
not expose a signature-verification endpoint; verification is an operator/offline procedure (§3).

Planned rotation (historical anchors remain verifiable; no TOTP-style data corruption risk):

1. Generate a new Ed25519 keypair offline (`openssl genpkey -algorithm ED25519 -out
   worm_checkpoint_new.pem` or `openssl rand -hex 32` seed).
2. Choose a new unique `WORM_CHECKPOINT_KEY_ID` (e.g. `worm-ed25519-2026-12`). Do **not** reuse the
   old ID for new key material.
3. Update both env vars on `asset-worker` and restart (rolling restarts are acceptable: checkpoints
   are serialized per org with `pg_advisory_xact_lock(hashtext('audit_checkpoint:' || org_id))`
   and `ON CONFLICT (org_id, start_chain_sequence, end_chain_sequence) DO NOTHING`; rows record
   their own `kms_key_id` and `signature_b64`). New checkpoints use the new key; old checkpoints
   stay valid under the old public key.
4. Publish the new public key in your out-of-band verifier key registry mapped to the new
   `WORM_CHECKPOINT_KEY_ID`; retain all historical public keys indefinitely.
5. Verify the next checkpoint produced after restart has the new `kms_key_id` and a valid
   signature (§3).

Emergency rotation (WORM signing key compromise): rotate immediately and assign a new key ID.
Existing `audit_hash_checkpoints` rows and WORM objects cannot be changed (COMPLIANCE retention
default 365 days); preserve them as evidence. Because the old private key was compromised, any
checkpoint signed under the old key after the suspected exposure window must be treated as
untrusted and cross-checked against database history, WORM object metadata/retention/version IDs,
and backups. Never delete or rewrite WORM objects or audit rows.

---

## 3. WORM Merkle Checkpoint Verification & Tamper Incident Response

### 3.1 How `verify_audit_chain` works

- Endpoints:
  - `GET /api/v1/audit-logs/verify` (authenticated JWT; verifies caller's `claims.org_id`)
  - `POST /api/v1/orgs/{org_id}/audit-logs/verify` (returns `403 ERR_TENANT_MISMATCH` unless
    `org_id == claims.org_id`)
- Response DTO `AuditChainVerificationDto`:
  `org_id`, `verified_events`, `head_chain_sequence`, `head_event_hash`, `contiguous`,
  `hash_chain_valid`, `worm_anchor_verified`.
- It runs inside one tenant transaction under `FORCE RLS`, scans `audit_logs` in 1000-row keyset
  batches from sequence 1, checks sequence contiguity and `prev_hash` linkage (genesis
  `64*'0'`), recomputes the canonical 15-attribute SHA-256 `event_hash`, and for every
  `audit_hash_checkpoints` row in `audit_hash_checkpoints` recomputes the Merkle root over
  `event_hash` leaves in `[start_chain_sequence, end_chain_sequence]` (count must equal
  `end - start + 1`) and compares it to `merkle_root`.
- **Important limits (verified in code):**
  - It does **not** fetch the S3/WORM object, does **not** verify the Ed25519 signature, and does
    **not** compare against `audit_chain_heads`.
  - With zero checkpoints, `worm_anchor_verified` is `true` vacuously; with zero audit rows, all
    flags are `true` and `verified_events = 0`. Always cross-check `verified_events`,
    `head_chain_sequence`, `head_event_hash`, and checkpoint coverage separately.
  - Tail truncation after the last checkpoint is not caught by the Merkle anchor; compare
    `audit_chain_heads.last_chain_sequence` with `MAX(audit_logs.chain_sequence)`.

### 3.2 Checkpoint + WORM object verification procedure

Capture the API result:

```bash
curl -fsS -H "Authorization: Bearer $TOKEN" \
  "https://<api-host>/api/v1/audit-logs/verify" | tee audit_verify.json
# Require: contiguous=true, hash_chain_valid=true, worm_anchor_verified=true,
# verified_events == head_chain_sequence, and non-empty when the org has audit history.
```

Inspect checkpoints and coverage as migrator (superuser bypasses FORCE RLS; do not use a runtime
role without setting `app.current_org_id`):

```sql
-- Checkpoint inventory for the org
SELECT id, start_chain_sequence, end_chain_sequence, event_count, merkle_root,
       kms_key_id, signature_b64, worm_bucket, worm_object_key, worm_version_id, created_at
FROM audit_hash_checkpoints
WHERE org_id = '<org-uuid>'
ORDER BY start_chain_sequence;

-- Coverage: head chain position vs highest checkpointed sequence
WITH cp AS (
  SELECT org_id, MAX(end_chain_sequence) AS checkpointed_through
  FROM audit_hash_checkpoints
  GROUP BY org_id
)
SELECT h.org_id, h.last_chain_sequence, h.last_event_hash,
       COALESCE(cp.checkpointed_through, 0) AS checkpointed_through,
       h.last_chain_sequence - COALESCE(cp.checkpointed_through, 0) AS uncheckpointed_events
FROM audit_chain_heads h
LEFT JOIN cp ON cp.org_id = h.org_id
ORDER BY uncheckpointed_events DESC;

-- Head consistency: audit_chain_heads vs actual audit_logs maximum
SELECT h.org_id, h.last_chain_sequence, h.last_event_hash,
       COALESCE(MAX(l.chain_sequence), 0) AS max_log_sequence,
       COUNT(l.id) AS log_rows
FROM audit_chain_heads h
LEFT JOIN audit_logs l ON l.org_id = h.org_id
GROUP BY h.org_id, h.last_chain_sequence, h.last_event_hash;

-- Checkpoint range continuity (gaps/overlaps)
SELECT org_id, start_chain_sequence, end_chain_sequence,
       LAG(end_chain_sequence) OVER (PARTITION BY org_id ORDER BY start_chain_sequence) AS prev_end
FROM audit_hash_checkpoints
ORDER BY org_id, start_chain_sequence;
```

For each checkpoint row, verify the WORM anchor end to end:

1. **Fetch the WORM JSON object** from the bucket/key recorded in the row (`worm_bucket` should
   equal `MINIO_BUCKET_WORM`, default `tessera-audit-worm`; key format
   `{org_id}/checkpoints/seq_{start:012}_{end:012}.json`). Check Object Lock retention is
   `COMPLIANCE` (default 365 days configured at bucket creation and sent per-object by
   `put_object_with_worm_retention`):
   - With MinIO `mc` (not inside the distroless MinIO container): `mc stat --json
     myminio/<bucket>/<key>` and `mc retention info myminio/<bucket>/<key>`.
   - With AWS CLI pointed at `$MINIO_ENDPOINT`: `aws --endpoint-url "$MINIO_ENDPOINT" s3api
     head-object --bucket "$BUCKET" --key "$KEY" [--version-id "$WORM_VERSION_ID"]` and
     `s3api get-object-retention --bucket "$BUCKET" --key "$KEY" --version-id "$WORM_VERSION_ID"`.
2. **Compare the JSON document to the database row.** Anchor JSON fields are exactly:
   `org_id`, `start_chain_sequence`, `end_chain_sequence`, `event_count`, `merkle_root`,
   `kms_key_id`, `signature_b64`. They must match `audit_hash_checkpoints` (and
   `event_count = end - start + 1`). The JSON does not contain `worm_version_id` or `created_at`.
3. **Recompute the Merkle root** from `audit_logs.event_hash` leaves in the checkpoint range.
   Algorithm matches `compute_merkle_root_hex`: each leaf is `SHA256(ascii_bytes(trimmed_hex_hash))`
   (the ASCII hex string, **not** decoded bytes); pair adjacent 32-byte digests as
   `SHA256(left || right)`, duplicating the last node when a level has an odd count; root is
   lowercase hex. Extract leaves and compute with an operator helper:

   ```bash
   psql "$MIGRATOR_DATABASE_URL" -Atqc \
     "SELECT trim(event_hash) FROM audit_logs
       WHERE org_id = '<org-uuid>'
         AND chain_sequence BETWEEN <start> AND <end>
       ORDER BY chain_sequence ASC;" > leaves.txt
   ```

   ```python
   # Operator helper (not a shipped repo script); matches Rust compute_merkle_root_hex.
   import hashlib, sys
   leaves = [line.strip() for line in open(sys.argv[1]) if line.strip()]
   if not leaves:
       print("0" * 64); raise SystemExit
   level = [hashlib.sha256(h.encode("ascii")).digest() for h in leaves]
   while len(level) > 1:
       nxt = []
       for i in range(0, len(level), 2):
           a = level[i]
           b = level[i + 1] if i + 1 < len(level) else a
           nxt.append(hashlib.sha256(a + b).digest())
       level = nxt
   print(level[0].hex())
   ```

   The printed root must equal both `audit_hash_checkpoints.merkle_root` and the WORM JSON
   `merkle_root`. Also verify the leaf count equals `event_count`.
4. **Verify the Ed25519 signature** over the exact ASCII payload
   `tessera-worm-v1:{org_id}:{start}:{end}:{merkle_root}` (UUID lowercase hyphenated, decimal
   sequences, lowercase root; no trailing newline). `signature_b64` is standard base64 of the
   64-byte Ed25519 signature. Using the public key corresponding to the row's `kms_key_id`
   (retain old public keys across rotations):

   ```bash
   # If you only have the PKCS#8 PEM private key, derive the public key once (offline):
   openssl pkey -in worm_checkpoint_private.pem -pubout -out worm_checkpoint_public.pem

   printf '%s' "tessera-worm-v1:<org-uuid>:<start>:<end>:<merkle_root>" > worm_payload.bin
   printf '%s' "<signature_b64>" | base64 -d > worm_sig.bin   # GNU coreutils; use `openssl base64 -d`
   openssl pkeyutl -verify -pubin -inkey worm_checkpoint_public.pem \
     -rawin -in worm_payload.bin -sigfile worm_sig.bin
   # Require: "Signature Verified Successfully" and exit code 0 (OpenSSL 3.x for Ed25519 -rawin).
   ```

   Note: if `WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM` was supplied as a 64-hex seed, derive its
   Ed25519 public key with an Ed25519 library (e.g. the repo's `ed25519_dalek` dependency) rather
   than `openssl pkey` on the seed text.

   If the root or signature fails, stop: this is a tamper/integrity incident (§3.3), not a key-ID
   mismatch. Never "repair" `merkle_root`, `signature_b64`, `audit_logs`, or WORM objects.

5. **Verify checkpoint freshness:** `asset-worker` runs the checkpointer every 15 minutes
   (`AUDIT_CHECKPOINT_INTERVAL_SECONDS = 900`); in steady state `uncheckpointed_events` should be
   bounded by ≤ 15 minutes of audit traffic. Sustained growth means the checkpointer is failing
   (inspect `Audit Checkpointer tick failed` / per-org error logs) or WORM `PUT`/Object Lock is
   failing.

### 3.3 Tamper incident response playbook

**Detection signals:** verify API returns `contiguous=false`, `hash_chain_valid=false`, or
`worm_anchor_verified=false`; `verified_events`/`head_chain_sequence` disagrees with
`audit_chain_heads` or `MAX(audit_logs.chain_sequence)`; checkpoint root/signature/WORM JSON
mismatch; missing/extra triggers or `_sqlx_migrations` drift; unexpected `PROCESSING`/`DEAD_LETTER`
or audit anomalies.

**Step 1 — Preserve evidence (do this before changing anything):**

- Do **not** run `UPDATE/DELETE/TRUNCATE` on `audit_logs`, `audit_chain_heads`,
  `audit_hash_checkpoints`, `release_approvals`, `crdt_snapshots`, or `crdt_update_log`; do not
  disable triggers or change `session_replication_role`. Do not run
  `tests/db_ac02_ac03_verify.sql` against production.
- Take a read-only database snapshot/`pg_dump -Fc` of the affected database and export the
  affected org's `audit_logs`, `audit_chain_heads`, `audit_hash_checkpoints`,
  `_sqlx_migrations`, `pg_roles`, `pg_trigger`/`pg_proc` definitions (or `pg_dump --schema-only`),
  and PostgreSQL logs. Record exact query times and operator identities.
- Export every affected WORM JSON object plus its version ID, retention mode/retain-until date,
  ETag, and object metadata (see §3.2); preserve the WORM bucket untouched. Also preserve
  `sync-server`/`asset-worker` JSON logs and any reverse-proxy access logs; correlate by
  `request_id` (`x-request-id` header/response field) and `trace_id`.
- For each org, run `GET /api/v1/audit-logs/verify`, save the JSON, and record
  `verified_events`, `head_chain_sequence`, `head_event_hash`, and the three booleans.

**Step 2 — Contain:**

- If active tampering is suspected, isolate or stop `sync-server` to halt new commits; preserve the
  host/process state for forensics. Stop `asset-worker` only if its credentials/signing key are
  suspect (stopping it halts asset processing, outbox fan-out, and checkpoints).
- Rotate all potentially exposed secrets per §2: JWT key (all replicas together), TOTP key with
  re-encryption/re-enrollment as appropriate, WORM signing key with a new `WORM_CHECKPOINT_KEY_ID`,
  `tessera_app_role`/`tessera_worker_role`/`tessera_auditor_role` passwords (`ALTER ROLE ...
  PASSWORD`), `MINIO_ACCESS_KEY`/`MINIO_SECRET_KEY`, `REDIS_PASSWORD`/`REDIS_URL`, and
  `POSTGRES_PASSWORD`/`DATABASE_URL` owner credentials. Remove `ALLOW_DEV_AUTH_KEYS` /
  `ALLOW_DEV_WORM_KEY` from production env if present.
- Revoke Redis session state (`tessera:refresh:*`, `tessera:sessions:*`, `tessera:family:*`,
  `tessera:ws_ticket:*`, `tessera:pwd_reset:*`, `tessera:guest_asset:*`) if auth or host
  compromise is possible; force password resets for privileged accounts per policy.
- Restrict network access to PostgreSQL/Redis/S3 and the API; do not delete logs.

**Step 3 — Scope and root-cause:**

- Run the §3.2 SQL queries and Merkle/signature checks for every org; find the first divergent
  `chain_sequence` using window checks:
  ```sql
  WITH ordered AS (
    SELECT org_id, chain_sequence, prev_hash, event_hash,
           LAG(chain_sequence) OVER (PARTITION BY org_id ORDER BY chain_sequence) AS prev_seq,
           LAG(event_hash)   OVER (PARTITION BY org_id ORDER BY chain_sequence) AS prev_row_hash
    FROM audit_logs
  )
  SELECT org_id, chain_sequence, prev_seq, prev_hash, prev_row_hash
  FROM ordered
  WHERE (prev_seq IS NOT NULL AND chain_sequence <> prev_seq + 1)
     OR (prev_seq IS NULL AND chain_sequence <> 1)
     OR (prev_seq IS NOT NULL AND prev_hash <> prev_row_hash)
     OR (prev_seq IS NULL AND prev_hash <> repeat('0', 64));
  ```
  (Hash-content mismatches require recomputing the canonical 15-attribute hash; the verify API
  already performs that full recomputation. `verified_events=0` with a non-zero
  `audit_chain_heads.last_chain_sequence` is itself suspicious.)
- Check whether database protections were altered: expected triggers exist (`trg_audit_log_hash_chain`,
  `trg_guard_audit_log_immutability`, `trg_guard_audit_hash_checkpoint_immutability`,
  `trg_guard_release_approvals_immutability`, `trg_guard_crdt_snapshots_append_only`,
  `trg_guard_crdt_update_log_append_only`, `trg_guard_asset_version_immutability`,
  `trg_guard_locked_*`, `trg_guard_branch_parent_cycle`), expected RLS policies and revokes are
  present, `_sqlx_migrations` checksums match repo files, and no unexpected superuser/BYPASSRLS
  roles or disabled triggers exist. Note: a compromised superuser/migrator can bypass triggers/RLS;
  only WORM anchors outside the DB and clean backups are independent evidence.
- Compare the live database/checkpoints against a pre-incident backup/PITR clone; determine
  whether the divergence is DB-only (checkpoint root matches backup + WORM), WORM-only (anchor
  object/retention altered), or both (signing key compromise).
- Identify the blast radius: orgs, sequence ranges, checkpoints, releases (`release_approvals`,
  `is_release_locked` branches), uploads/assets, and guest links.

**Step 4 — Recover:**

- Restore the last known-good backup/PITR into a fresh database (never overwrite the evidence DB),
  point services at a clean environment, and re-run verification (§3.2) before returning to
  service. If only unanchored tail activity was lost, document the exact unverified range and
  preserve both the evidence snapshot and restored DB.
- Do not rewrite historical `audit_logs`, `audit_hash_checkpoints`, WORM objects, or
  `release_approvals`; they are immutable (`ERR_AUDIT_LOG_IMMUTABLE`,
  `ERR_AUDIT_CHECKPOINT_IMMUTABLE`, `ERR_RELEASE_APPROVAL_IMMUTABLE`, `ERR_CRDT_IMMUTABLE`) and
  WORM objects are `COMPLIANCE` locked for 365 days by default. New checkpoints continue signing
  forward under the new WORM key/key ID.
- After recovery, verify one fresh checkpoint end-to-end and confirm checkpoint lag returns to
  normal.

**Step 5 — Close out:** document timeline, root cause, affected orgs/sequences/anchors, key
rotations, notification/legal obligations per policy, and add regression checks (trigger/role
drift monitoring, periodic verify calls, WORM retention/freshness alarms).

### 3.4 Alert thresholds derived from code constants

No built-in alerting rules ship in this repository. Derive alerts from these exact code constants:

| Signal | Code constant / behavior | Suggested alert condition |
| :--- | :--- | :--- |
| Audit verify failure | `verify_audit_chain` booleans; no server alert | Any `contiguous=false`, `hash_chain_valid=false`, `worm_anchor_verified=false`; or `verified_events`/head mismatch with `audit_chain_heads` |
| Checkpoint lag | `AUDIT_CHECKPOINT_INTERVAL_SECONDS = 900` (15 min) | `last_chain_sequence > MAX(end_chain_sequence)` persistently > 30 min |
| Uncheckpointed growth | checkpointer claims up to 500 events per org per run (`LIMIT 500`) | Any error log `Audit Checkpointer tick failed` or uncheckpointed count growing across 2 ticks |
| Worker lease | `WORKER_LEASE_SECONDS = 45`; heartbeat 15 s; job reaper tick 10 s | Any `RUNNING` job with `lease_expires_at < NOW() - 10s` after a reaper tick (should self-heal within ~55 s) |
| Worker dead letters | `max_attempts` default 3; `DEAD_LETTER` terminal | Any increase in `DEAD_LETTER` jobs |
| Outbox stale | `OUTBOX_RELAY_INTERVAL_MS = 1000`, batch 50; stale `PROCESSING` reclaimed after 2 min; backoff capped 300 s | `PENDING`/`FAILED` backlog oldest > 5 min, or `PROCESSING` rows older than 2 min persisting |
| Uploads stuck | session TTL 3600 s; stale `COMPLETING` threshold 10 min (`updated_at <= NOW() - interval '10 minutes'`); cleaner tick 15 min | Any `COMPLETING` > 10 min after a cleaner tick, or `INITIATED/UPLOADING` past `expires_at` |
| Reserve/quota drift | check `chk_orgs_reserved_storage_bounds`; reserve/commit/release functions | `reserved_storage_bytes` or `storage_used_bytes` mismatch vs sums (§4.2) |
| Redis errors | `AppError::Redis` → HTTP 500 `ERR_REDIS`; rate limit → 429 `ERR_RATE_LIMITED` | Spike in `ERR_REDIS` 5xx or 429s; WS ticket/login failures during Redis outage |
| Lock expiry | node lock TTL 15 s; lock reaper tick 3 s | Persistent active locks with `expires_at <= NOW()` (worker down) |
| HTTP timeout | `REQUEST_TIMEOUT = 30s` → 408 `ERR_REQUEST_TIMEOUT` | Sustained timeout rate |

---

## 4. Incident Recovery Playbooks

### 4.1 `asset-worker` crash / SIGKILL: zombie lease recovery & outbox `0015` backlog replay

**Behavior in code:**

- Consumer lanes: `WORKER_CONCURRENCY` clamped `1..=8`, default 2. Claim via
  `fn_worker_claim_next_job(worker_id, 45)` (`FOR UPDATE SKIP LOCKED`, priority/retry time order)
  sets `status='RUNNING'`, increments `attempt_count`, allocates new `worker_attempt_id`, and sets
  `lease_expires_at = NOW() + 45s`. A parallel heartbeat extends the lease by 45 s every 15 s
  (`WORKER_HEARTBEAT_SECONDS = 15`).
- Job Reaper task runs every 10 s (`JOB_REAPER_INTERVAL_SECONDS = 10`) via
  `fn_worker_reap_expired_leases(10.0)`: reaps `RUNNING` rows with `lease_expires_at <= NOW()`:
  - `attempt_count >= max_attempts` (default `3`) → `DEAD_LETTER`;
  - otherwise → `QUEUED`, clearing `worker_id`/`worker_attempt_id`/`lease_expires_at`, setting
    `next_retry_at = NOW() + 2^attempt_count * 10s + random(0..5s)` and preserving
    `raw_storage_key` / `asset_versions` (never deletes source).
  - Reaper does not increment `attempt_count`; next claim does. Example: attempt 1 → reaped to
    QUEUED with ~20 s backoff; attempt 2 → ~40 s; attempt 3 → next reap moves to `DEAD_LETTER`.
- Zombie guard: completion (`execute_claimed_job` / `complete_job_conditionally`) updates only
  `WHERE worker_attempt_id = <current> AND status='RUNNING' AND lease_expires_at > NOW()`. A
  resumed/paused zombie gets 0 rows → `ZombieAttemptRejected`; orphan artifacts it uploaded are
  cleaned best-effort after checking `asset_artifacts.storage_key` references. Zombie failures are
  not recorded against the job.
- Terminal failures: sanitizer rejections (`WorkerError::SanitizerRejected`, e.g.
  `ERR_RAW_ASSET_SIZE_INVALID`, `ERR_RAW_SIZE_MISMATCH`, `ERR_RAW_SHA256_MISMATCH`, GLB parse
  errors) and `unknown job_type` go straight to `DEAD_LETTER` and mark the asset
  `validation_status = 'FAILED'` (only if still `PENDING`; trigger forbids post-PENDING changes)
  and `processing_status = 'FAILED'`. Transient errors (S3/DB) requeue to `QUEUED` with
  `2^max(attempt,1)*10s + 0..5s` backoff until `max_attempts`, then `DEAD_LETTER`.
- Graceful shutdown: `SIGTERM`/`SIGINT` sets the watch channel; background tasks finish their
  current iteration and join cleanly.

**Triage / recovery steps:**

```sql
-- Crash/stuck jobs
SELECT id, org_id, job_type::text, status::text, attempt_count, max_attempts,
       worker_id, lease_expires_at, next_retry_at, error_message, updated_at
FROM asset_processing_jobs
WHERE status IN ('RUNNING','QUEUED','DEAD_LETTER')
ORDER BY status, lease_expires_at NULLS FIRST, updated_at;
```

1. Restart the crashed worker (`asset-worker` refuses to boot only on bad config/DB/S3/Redis;
   check logs `worker_id`, `unsafe database role`, S3/WORM bucket errors). On boot, the reaper
   ticker fires immediately, then every 10 s.
2. Wait one lease + one reaper tick (≤ ~55 s from crash) and re-run the query: `RUNNING` rows
   whose old lease expired should become `QUEUED` (with `next_retry_at` backoff) or `DEAD_LETTER`.
   A healthy worker claims them (`attempt_count` increments). Look for logs `Job Reaper recovered
   expired leases`, `job execution failed`, `recorded worker job execution failure`.
3. `DEAD_LETTER` triage: inspect `error_message`. For deterministic upload/sanitizer defects,
   reject the asset and ask the user to re-upload corrected GLB (do not mutate `asset_versions`
   immutable fields). For transient errors that exhausted attempts, after fixing the cause
   (S3/quota/DB), an operator may requeue as migrator (`UPDATE asset_processing_jobs SET
   status='QUEUED', worker_id=NULL, worker_attempt_id=NULL, lease_expires_at=NULL,
   attempt_count=0, next_retry_at=NOW(), updated_at=NOW() WHERE id='<job-uuid>'`) — no requeue
   endpoint or CLI exists in the repo. Record the intervention in your incident log.
4. Verify `asset_versions.processing_status` transitions to `COMPLETED` once all 5 jobs per
   asset version (`SERVER_VALIDATE`, `GEOMETRY_COMPRESS`, `KTX2_TRANSCODE`, `LOD_GENERATE`,
   `THUMBNAIL_RENDER`) are `COMPLETED`.
5. **Outbox `0015` backlog replay:** Outbox Relay runs every 1 s (`OUTBOX_RELAY_INTERVAL_MS =
   1000`), claiming batches of 50 through `fn_worker_claim_outbox_batch(50)`. Migration `0015`
   makes it claim:
   - `PENDING`/`FAILED` where `next_retry_at <= NOW()`, and
   - `PROCESSING` where `processing_started_at <= NOW() - INTERVAL '2 minutes'` (stale relay crash
     recovery; `processing_started_at` is stamped on every claim).
   Publish failures mark `FAILED` with exponential retry `LEAST(300, 5 * 2^LEAST(attempt_count,6))`
   seconds (`last_error` records cause). There is no outbox `DEAD_LETTER` transition in current
   code; a poison event retries forever at ≤ 300 s intervals — inspect `last_error` and fix the
   underlying Redis/branch-frame problem. On success the row becomes `PUBLISHED` with
   `published_at`. Outbox events were written transactionally with the originating DB change
   (`CrdtUpdateCommitted`, `ReleaseApprovedAndLocked`, `ASSET_PROCESSING_COMPLETED`,
   `AssetUploadVerified`, `NodeLockExpired`), so replay is safe and idempotent for consumers.
   ```sql
   SELECT status::text, COUNT(*), MIN(created_at), MAX(processing_started_at)
   FROM outbox_events GROUP BY status ORDER BY status;
   SELECT id, org_id, event_type, attempt_count, next_retry_at, processing_started_at, last_error
   FROM outbox_events
   WHERE status IN ('PENDING','FAILED','PROCESSING')
   ORDER BY created_at ASC LIMIT 100;
   ```
   Restore Redis (if down) and keep `asset-worker` running; backlog drains at up to 50 events per
   second (order `created_at ASC, COALESCE(payload->>'branch_sequence',0) ASC`). Stale `PROCESSING`
   rows reclaim automatically after 2 minutes; no manual SQL is needed unless an event is poison.
6. Lock Reaper (3 s) releases expired `scene_node_locks` and publishes `NodeLockExpired`; if
   Redis publish fails it inserts a fallback outbox event for later replay. Node lock leases are
   15 s.

### 4.2 Stuck `COMPLETING` multipart uploads, S3 orphan reconciliation & quota accounting

**Lifecycle facts:**

- `POST /api/v1/branches/{bid}/uploads/initiate` validates RBAC (`ADMIN`/`TECH_ARTIST`), rejects
  release-locked branches (`409 ERR_BRANCH_RELEASE_LOCKED`), reserves `expected_size_bytes` via
  `fn_reserve_org_storage_quota` inside the tenant transaction (`413 ERR_STORAGE_QUOTA_EXCEEDED`
  if it fails), inserts `asset_upload_sessions` with status `INITIATED` and placeholder
  `s3_multipart_upload_id = 'PENDING_INIT'`, then creates the S3 multipart upload and persists the
  real upload ID (failures mark `FAILED` and release the reservation). Session TTL is 1 hour
  (`UPLOAD_SESSION_TTL_SECS = 3600`); raw key format is
  `{org_id}/{scene_id}/{branch_id}/{session_id}/{safe_filename}`.
- Complete (`POST /api/v1/uploads/{sid}/complete`) atomically claims
  `INITIATED`/`UPLOADING` and unexpired sessions into `COMPLETING`, validates parts, completes
  multipart in S3, verifies HEAD size and streaming SHA-256, then in one transaction moves
  `COMPLETING → COMPLETED`, calls `fn_commit_org_storage_quota(reserved, actual)` (moves reserved
  bytes to `storage_used_bytes`), inserts `asset_versions` + 5 jobs + outbox + audit. Any error
  after the `COMPLETING` claim runs `cleanup_failed_completion` (abort multipart, delete raw
  object, mark `FAILED`, release reservation idempotently via `reservation_released_at`).
- Expired / stale recovery is performed by cleaners every 15 minutes via
  `fn_claim_expired_upload_sessions(50)` (worker role only after `0014`; app role's global execute
  was revoked):
  - `INITIATED`/`UPLOADING` with `expires_at <= NOW()`, or
  - `COMPLETING` with `updated_at <= NOW() - INTERVAL '10 minutes'`.
  Claimed rows become `EXPIRED`; `reserved_storage_bytes` is decremented once per row
  (`reservation_released_at IS NULL` check). `sync-server` spawns a 15-minute cleaner only when
  `WORKER_DATABASE_URL` is set on it; that cleaner aborts the S3 multipart upload **and deletes the
  raw object key** (404-tolerant). Otherwise it logs `expired upload cleaner delegated to
  asset-worker`; `asset-worker`'s 15-minute cleaner calls the same function and aborts non-
  `PENDING_INIT` multipart uploads but does **not** delete finalized raw objects (important for
  the crash-after-complete-before-DB-commit case).
- Quota model: `organizations.storage_quota_bytes` (default `107374182400` = 100 GiB),
  `storage_used_bytes`, `reserved_storage_bytes` with constraint
  `chk_orgs_reserved_storage_bounds`: `reserved_storage_bytes >= 0 AND storage_used_bytes +
  reserved_storage_bytes <= storage_quota_bytes`. Quota functions are `SECURITY DEFINER` with
  org-context checks (`ERR_ORG_CONTEXT_MISMATCH`); direct updates to quota columns by
  `tessera_app_role` are revoked.

**Triage SQL:**

```sql
-- 1) Stuck / expired sessions
SELECT id, org_id, status::text, created_at, updated_at, expires_at, reserved_bytes,
       reservation_released_at, s3_multipart_upload_id, raw_storage_key
FROM asset_upload_sessions
WHERE status IN ('INITIATED','UPLOADING','COMPLETING')
  AND ((status IN ('INITIATED','UPLOADING') AND expires_at <= NOW())
       OR (status = 'COMPLETING' AND updated_at <= NOW() - INTERVAL '10 minutes'))
ORDER BY updated_at ASC;

-- 2) Quota ledger reconciliation (expected vs recorded)
SELECT o.id, o.name, o.storage_quota_bytes, o.storage_used_bytes, o.reserved_storage_bytes,
       COALESCE((SELECT SUM(av.actual_size_bytes) FROM asset_versions av WHERE av.org_id = o.id), 0)
         AS expected_used_bytes,
       COALESCE((SELECT SUM(s.reserved_bytes) FROM asset_upload_sessions s
                  WHERE s.org_id = o.id AND s.reservation_released_at IS NULL
                    AND s.status IN ('INITIATED','UPLOADING','COMPLETING')), 0)
         AS expected_reserved_bytes
FROM organizations o
WHERE o.storage_used_bytes <> COALESCE((SELECT SUM(av.actual_size_bytes) FROM asset_versions av WHERE av.org_id = o.id), 0)
   OR o.reserved_storage_bytes <> COALESCE((SELECT SUM(s.reserved_bytes) FROM asset_upload_sessions s
                  WHERE s.org_id = o.id AND s.reservation_released_at IS NULL
                    AND s.status IN ('INITIATED','UPLOADING','COMPLETING')), 0)
ORDER BY o.id;
```

**Recovery steps:**

1. **Trigger automatic recovery:** restart `asset-worker` (its cleaner's first tick runs
   immediately, then every 15 min) or ensure `sync-server` has `WORKER_DATABASE_URL` configured so
   its cleaner runs and can also delete finalized raw objects. Repeat if more than 50 sessions were
   stuck (each tick claims up to 50). Watch logs `aborted expired multipart uploads` /
   `Expired Upload Session Cleaner tick failed`.
2. **Manual fallback (only if app cleaners cannot run):** capture the rows from query 1; then as
   migrator you may call `SELECT * FROM fn_claim_expired_upload_sessions(50)` — this marks sessions
   `EXPIRED` and releases reservations idempotently, **but it does not touch S3**. Using the
   returned `s3_multipart_upload_id` and `raw_storage_key`, abort the multipart upload (unless
   `PENDING_INIT`) and delete the raw object through your S3 client (`AbortMultipartUpload`,
   `DeleteObject`; treat 404 as success). If you prefer app-path semantics, stop here and let the
   next cleaner tick handle S3.
3. **S3 orphan reconciliation (raw + artifacts + multipart):**
   - Raw bucket (`MINIO_BUCKET_RAW`): list `ListMultipartUploads` and `ListObjectsV2`. Authoritative
     references are `asset_upload_sessions.raw_storage_key` (for open/recent sessions, TTL 1 h)
     and `asset_versions.raw_storage_key` (immutable committed assets). Abort any multipart upload
     whose `UploadId` is not an active session's `s3_multipart_upload_id` (especially old
     `PENDING_INIT`/crash-between-create-and-persist orphans), and delete raw objects older than
     the 1-hour session TTL that match neither table. Match raw keys by session ID prefix
     (`{org_id}/{scene_id}/{branch_id}/{session_id}/...`) to be certain.
   - Artifacts bucket (`MINIO_BUCKET_ARTIFACTS`): authoritative references are
     `asset_artifacts.storage_key`; keys not referenced (and older than processing grace, e.g.
     1 hour) are orphans from interrupted worker attempts. Delete via S3 client. Worker zombie
     cleanup normally removes its own unreferenced artifacts.
   - **Never** reconcile/delete anything in the WORM bucket (`MINIO_BUCKET_WORM`); its objects are
     COMPLIANCE-locked audit anchors.
   - There is no shipped reconciliation CLI; use your S3 client/API with the queries above.
4. **Quota accounting repair:** if query 2 reports a mismatch after all sessions settle, confirm no
   in-flight uploads/workers, then repair as migrator in a reviewed transaction (record incident
   notes), e.g. set `storage_used_bytes` to the `SUM(asset_versions.actual_size_bytes)` and
   `reserved_storage_bytes` to open reservations; never bypass the check constraint by setting
   values outside `0 <= used + reserved <= quota`. Note derived artifacts are not counted in
   `storage_used_bytes`; only raw uploads committed via `fn_commit_org_storage_quota` are. If the
   check constraint blocks updates, fix the underlying ledger values before retrying.

### 4.3 Redis Pub/Sub outage / failover recovery

**Boot and failure behavior:**

- Both `sync-server` and `asset-worker` open a `redis::aio::ConnectionManager` at boot using
  `REDIS_URL` (default `redis://127.0.0.1:6379/0`). They fail to boot if Redis is unreachable.
  Compose Redis requires `--requirepass "$REDIS_PASSWORD"` and `--appendonly yes`; set
  `REDIS_URL=redis://:<REDIS_PASSWORD>@<host>:6379/0` (the `.env.example` comment documents this).
- **Rate limiter:** `AuthService::check_rate_limit` runs a Redis Lua token bucket. Redis errors
  are propagated as `AppError::Redis` → HTTP 500 `ERR_REDIS` (client message "internal server
  error"). There is **no in-memory fallback and no fail-open behavior**; Redis outage makes
  rate-limited endpoints fail closed with 500, not 429 (429 `ERR_RATE_LIMITED` is returned only
  when the bucket genuinely runs out). Rate-limited paths include `/auth/register`, `/auth/login`
  (email + IP), `/auth/refresh`, `/auth/mfa/enroll`, `/auth/mfa/verify`, `/auth/password-reset/*`
  (request/verify/complete + IP), `/ws-tickets`, guest redemption/annotation/asset endpoints, and
  release approval (`5` capacity / `0.05` refill for `release_approve:<user>`, plus TOTP consume
  in DB). Lua buckets expire after 120 s.
- **Auth/session state:** refresh tokens (`tessera:refresh:*`, `tessera:sessions:*`,
  `tessera:family:*`), one-time 30-second WS tickets (`tessera:ws_ticket:*`), password-reset
  tokens (`tessera:pwd_reset:*`), guest asset tickets (`tessera:guest_asset:*`, 120 s TTL) all
  live in Redis. Access JWT verification is local Ed25519 and does not touch Redis, so CRUD routes
  using a valid Bearer token can continue during a Redis outage; refresh/login/logout/session
  listing, WS ticket issuance (`POST /api/v1/ws-tickets`) and WS upgrade (`GET /ws/v1/branches/
  {branch_id}?ticket=...`, which calls Redis `GETDEL`) fail.
- **WebSocket/PubSub fan-out:**
  - Each active branch room runs a supervised Redis Pub/Sub subscriber for
    `tessera:branch:{branch_id}:durable` and `tessera:branch:{branch_id}:ephemeral`. On connect
    failure or stream end it retries with exponential backoff `500ms → 1s → 2s ... → max 15s`,
    resetting to 500 ms on successful subscribe.
  - After every successful subscribe/reconnect it calls `resync_room_after_subscribe`: loads DB
    branch head, catches up the in-memory `yrs::Doc` from `crdt_snapshots` + `crdt_update_log`
    (replaying missing deltas; full DB rehydration if gap/snapshot epoch change), and broadcasts
    `WsEvent::BranchUpdated { requires_full_reload: true, ... }` to room subscribers if rehydrated
    or sequence moved. Non-contiguous remote Pub/Sub deltas (`GapDetected`) trigger
    `resync_room_after_gap` with the same DB catch-up + reload broadcast; failure marks the room
    for rehydration on next access.
  - Clients can reconnect and request `ReplayFromSequence` (returns up to `REPLAY_PAGE_LIMIT = 500`
    durable deltas after `last_acked_branch_sequence`); slow consumers whose broadcast receiver
    lags (broadcast channel capacity 512) are disconnected (`RecvError::Lagged`) for replay resync.
  - Durable publish failures during outage: CRDT commit path retries with `RetryConfig::default()`
    (3 retries, base 100 ms, jitter 50 ms) then logs warning; local room still receives the frame,
    and an outbox row was committed in the same DB transaction (`CrdtUpdateCommitted`, etc.) so
    `asset-worker`'s outbox relay republishes after recovery. Release approval broadcasts similarly;
    failure is logged (`release committed but branch epoch reload/broadcast failed`) but the DB
    transaction is already committed. Ephemeral cursor frames are best-effort (dropped with warning
    after retries). Lock Reaper publish failures write a fallback `NodeLockExpired` outbox row.
  - `asset-worker`'s job consumers and WORM checkpointer use only PostgreSQL/S3 and continue while
    Redis is down; outbox relay and lock reaper log errors/backoff until Redis returns.

**Recovery steps:**

1. Check Redis health/auth (`REDISCLI_AUTH="$REDIS_PASSWORD" redis-cli ping` → `PONG`; confirm
   `REDIS_URL` includes the password). Restore/restart Redis or fail over to the replica.
2. Expect automatic reconnection by `ConnectionManager` and the per-room Pub/Sub supervisors
   (`subscribed to branch Redis Pub/Sub channels` in `sync-server` logs). Confirm rooms resync
   from DB: either wait for `BranchUpdated` reload broadcast, have clients reconnect/reload, or
   rely on `ReplayFromSequence`; no manual DB action is required because `crdt_snapshots` +
   `crdt_update_log` + `outbox_events` are durable in PostgreSQL.
3. Confirm outbox backlog drains (§4.1) and lock reaper clears expired node locks.
4. If Redis failed over **empty** (no AOF/replication): refresh sessions, WS tickets, password
   reset tokens, guest tickets, and rate-limit buckets are lost. Users must log in again (existing
   access JWTs remain valid until 15-minute expiry); issue WS tickets anew. Password reset tokens
   in flight become invalid and must be re-requested. Rate-limit buckets reset to full capacity
   (brief burst allowance; token cap per bucket from code).
5. During an ongoing outage, protect availability by noting `ERR_REDIS` 5xx are fail-closed; do
   not bypass rate limiting or expose Redis publicly. If a proxy retries, ensure no duplicate
   refresh-token reuse triggers family revocation (reuse of a rotated refresh token revokes the
   family).

### 4.4 Release / branch emergency rollback (immutable release locks)

**Immutable release rules enforced by DB/API:**

- `POST /api/v1/branches/{bid}/release-approvals` (decision `APPROVED` only) runs the 10-step
  atomic release finalization: it requires `can_approve_release`, live TOTP MFA, all 6 gates
  passing, matching `expected_head_snapshot_id`/`expected_branch_sequence` (else `409
  ERR_RELEASE_HEAD_DRIFT`), inserts a `RELEASE_LOCK` `crdt_snapshots` row at `last_crdt_sequence +
  1`, inserts an immutable `release_approvals` row, then sets `is_release_locked = TRUE`,
  `release_locked_at = NOW()`, `review_status = 'APPROVED'`, and writes audit
  `RELEASE_APPROVED_AND_LOCKED` plus outbox `ReleaseApprovedAndLocked` in the same transaction.
- After lock, `scene_branches` itself rejects `UPDATE`/`DELETE` via triggers with
  `ERR_BRANCH_RELEASE_LOCKED` (API 409); child writes to the locked branch (CRDT updates/snapshots,
  node locks, uploads, asset versions/artifacts/jobs, merge requests targeting it, annotations,
  comments, new approvals) are rejected. `release_approvals` UPDATE/DELETE are revoked and blocked
  by `ERR_RELEASE_APPROVAL_IMMUTABLE`; CRDT history is append-only (`ERR_CRDT_IMMUTABLE`); audit
  rows/checkpoints are immutable. **There is no unlock endpoint or SQL "unlock" path. Never
  disable triggers, drop constraints, or edit WORM/audit rows to roll back a release.**

**Correct rollback = corrective branch from the released snapshot:**

1. Confirm the locked branch ID, `head_snapshot_id` (the `RELEASE_LOCK` snapshot), and
   `active_asset_version_id` (`SELECT id, scene_id, name, head_snapshot_id,
   active_asset_version_id, is_release_locked, release_locked_at, review_status::text FROM
   scene_branches WHERE org_id=... AND id=...;`). Use a `Workspace ADMIN` or `TECH_ARTIST` token
   (handler `require_scene_workspace_role`).
2. Create a new unlocked branch whose parent is the locked branch:
   ```http
   POST /api/v1/scenes/{scene_id}/branches
   Authorization: Bearer <access-token>
   Content-Type: application/json

   { "name": "hotfix-<release>-<date>", "parent_branch_id": "<locked-branch-uuid>" }
   ```
   (Equivalent route: `POST /api/v1/branches` with the same body.) The handler copies the parent's
   `head_snapshot_id` into the new branch's `base_snapshot_id`/`head_snapshot_id` and copies
   `active_asset_version_id`; the new branch starts `is_main = FALSE`, `status = OPEN`,
   `review_status = WIP`, `is_release_locked = FALSE` — no mutation to the locked branch, audit
   ledger, release_approvals, or WORM objects. (If the parent had no snapshot, an initial snapshot
   is created for the new branch.) New edits/CRDT deltas write to the new branch only.
3. Apply the corrective fix on the new branch (upload new asset version if needed, edit CRDT,
   run 3-way merge if bringing fixes from elsewhere; merging into the locked branch is blocked,
   so treat the corrective branch as the new release train). Complete QA and approve/release it
   through the normal 6-gate flow to produce a new immutable release snapshot. Old release
   records and WORM history remain untouched.
4. **Application release/branch rollback** (bad code deploy): deploy the previous known-good
   binary/tag via graceful cutover (`SIGTERM` drains HTTP/WS via `sync-server` shutdown and joins
   worker tasks; wait for `/healthz` on replacement). Do not attempt SQL down-migrations; schema is
   forward-only and additive. If a migration itself must be undone, restore snapshot/PITR into a
   fresh DB (§1.6) and repoint connection URLs. Never alter or delete existing WORM anchors,
   `release_approvals`, or audit history as part of a rollback.

---

## 5. Pre-Deployment Checklist

### Build, tests, and WASM integrity

- [ ] Run the repository verification gates (mirroring `.github/workflows/ci.yml`):
  `cargo test --workspace --lib --locked`,
  `cargo test -p shared-protocol --test protocol_tests --locked`,
  `cargo test -p wasm-inspector --test inspector_tests --locked`,
  `cargo test -p shared-protocol --test ws_fuzz_tests --locked`,
  `cargo test -p wasm-mesh-kernel --test fuzz_property_tests --locked`,
  `cargo test -p asset-worker --test sanitizer_fuzz_tests --locked`,
  `cargo test -p sync-server --test merge_stress_tests --locked`,
  `cargo clippy --workspace --all-targets --locked -- -D warnings`.
- [ ] Web: `npm ci` (root + `apps/web`), `npm run typecheck`, `npm run test:web`, `npm run build`;
  confirm the production entry chunk does not contain `org-0001-tessera-automotive` (sandbox
  fixture isolation).
- [ ] **WASM rebuild + checksum verify:** if any Rust WASM source changed (and per
  `MARATHON_DECISIONS.md` the currently checked-in `.wasm` binaries predate the latest WASM
  changes), install `wasm32-unknown-unknown` + `wasm-pack`, then:
  ```bash
  # wasm-inspector -> apps/web/src/wasm/
  (cd crates/wasm-inspector && wasm-pack build --target web --out-dir ../../apps/web/src/wasm)
  # mesh kernel -> apps/web/src/wasm/mesh-kernel/
  npm run build:wasm:mesh
  # update both lines in infra/wasm-checksums.sha256:
  #   <64-hex-sha256>  apps/web/src/wasm/wasm_inspector_bg.wasm
  #   <64-hex-sha256>  apps/web/src/wasm/mesh-kernel/wasm_mesh_kernel_bg.wasm
  npm run verify:wasm
  ```
  (On Windows PowerShell use `Get-FileHash -Algorithm SHA256` to compute the two hashes; keep the
  two-space relative-path format required by `infra/verify-wasm.mjs`.)
- [ ] Build release binaries: `cargo build --release -p sync-server -p asset-worker`.

### Environment and security configuration

- [ ] `TESSERA_ENV=production` set explicitly on both services (also `APP_ENV`/`RUST_ENV` are
  checked; do not rely on implicit defaults). For non-production HTTPS staging only, force HSTS
  with `ENABLE_HSTS=true` (or `1`); in production HSTS is emitted automatically
  (`Strict-Transport-Security: max-age=31536000; includeSubDomains`). Confirm `ALLOW_DEV_AUTH_KEYS`
  and `ALLOW_DEV_WORM_KEY` are unset in production.
- [ ] `JWT_ED25519_PRIVATE_KEY_PEM` is a valid persistent Ed25519 key (PKCS#8 PEM or 64-hex seed);
  `TOTP_AES_256_KEY_HEX` is exactly 64 hex chars (32 bytes);
  `WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM` is a valid persistent Ed25519 key;
  `WORM_CHECKPOINT_KEY_ID` is a unique production label (default `local-kms-ed25519` should be
  replaced per environment/key rotation). No `WORM_SIGNING_KEY_PEM` is used.
- [ ] `CORS_ALLOWED_ORIGINS` is an explicit comma-separated HTTPS allowlist of frontend origins
  (wildcard `*`, localhost/127.0.0.1/[::1], paths/queries, or invalid origins cause fail-fast
  startup exit via an `Err` returned from `main` in production — no panic). `COOKIE_SECURE` is
  unset (defaults `true` in production) or explicitly `true`; do not set `false` on production
  HTTPS.
- [ ] `SYNC_SERVER_BIND_ADDR` set appropriately (`127.0.0.1:8080` behind reverse proxy or
  hardened bind; code default `0.0.0.0:8080`). TLS terminates at your proxy; only HTTPS is
  exposed. `RUST_LOG` set (e.g. `info,sync_server=info,asset_worker=info`). Note:
  `.env.example` lists `OTEL_EXPORTER_OTLP_ENDPOINT`/`OTEL_SERVICE_NAME` and
  `JWT_ACCESS_TTL_SECONDS`, but current Rust binaries do not read them (access TTL is hardcoded
  900 s; tracing is JSON logs + W3C traceparent propagation only). The OTel Collector compose
  service config is at `infra/otel/otel-collector-config.yaml`.
- [ ] **Frontend build isolation:** `VITE_ENABLE_SANDBOX` is **unset** (or not `"true"`) for the
  production web build (`apps/web/src/sandbox/runtime.ts` loads fixtures only when
  `import.meta.env.DEV` or `VITE_ENABLE_SANDBOX === "true"`).
  `VITE_API_BASE_URL` and `VITE_WS_BASE_URL` point at production HTTPS/WSS endpoints.

### Database, migrations, and backups

- [ ] `DATABASE_URL` (migrator/owner) is used only for migrations/admin; `APP_DATABASE_URL` uses
  `tessera_app_role`; `WORKER_DATABASE_URL` uses `tessera_worker_role`; all three passwords are
  rotated off `change_me_*` defaults (including `tessera_auditor_role`). Runtime URLs never connect
  as superuser or `BYPASSRLS` (boot guards would abort with `ERR_UNSAFE_DB_ROLE` / `UnsafeDbRole`).
- [ ] Pre-migration backup/snapshot + PITR verified; `tests/db_ac02_ac03_verify.sql` and
  `MIGRATOR_DATABASE_URL=... bash scripts/test_migrate_rollback.sh` pass on a disposable database
  (`28 passed, 0 failed, 0 skipped`, latest `0016_p3_audit_hardening`). No case-insensitive
  duplicate `users.email`.
- [ ] `sqlx migrate run --source crates/sync-server/migrations --database-url "$DATABASE_URL"`
  applied; `_sqlx_migrations` shows 16 successful migrations; verify SQL passed on a clone (never
  run the verify SQL on production).
- [ ] `WORKER_DATABASE_URL` optionally also configured on `sync-server` if you want its cleaner to
  delete finalized raw objects for expired uploads; otherwise confirm `asset-worker` cleaner is
  running (it aborts multipart uploads but does not delete raw objects).

### Storage, Redis, and service readiness

- [ ] Redis reachable and password matches `REDIS_URL` (`redis://:<REDIS_PASSWORD>@host:6379/0`
  when using Compose `--requirepass`); `docker compose up -d` services bound to loopback unless
  intentionally overridden; AOF enabled in Compose (`--appendonly yes`) or equivalent persistence
  configured for production.
- [ ] S3/MinIO: `MINIO_ENDPOINT`, `MINIO_ACCESS_KEY`, `MINIO_SECRET_KEY` set to non-default
  production credentials (`tessera_minio_admin`/`change_me_minio_secret_key` are rejected in
  production); buckets `MINIO_BUCKET_RAW`, `MINIO_BUCKET_ARTIFACTS`, `MINIO_BUCKET_WORM` (defaults
  `tessera-raw-assets`, `tessera-derived-artifacts`, `tessera-audit-worm`). WORM bucket must have
  Object Lock enabled with default `COMPLIANCE` retention 365 days — boot attempts
  `ensure_bucket(..., object_lock=true)` + `configure_worm_default_retention` and **fails closed in
  production** if this cannot be configured.
- [ ] Worker settings: `WORKER_CONCURRENCY` in `1..=8` (default 2); `WORKER_ID` unique per replica
  if set (otherwise generated `tessera-worker-<8-hex>`). Multiple workers are safe (SKIP LOCKED
  claims, per-org checkpoint advisory lock, `ON CONFLICT DO NOTHING` checkpoint inserts).
- [ ] Post-deploy smoke: `GET /healthz` returns `{"service":"tessera-sync-server","status":"ok",
  ...}`; TLS/HSTS/security headers present (`X-Frame-Options: DENY`,
  `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `Content-Security-Policy`,
  HSTS); login + refresh + MFA flow works; upload/complete enqueues 5 jobs and worker processes
  them; a manual `GET /api/v1/audit-logs/verify` returns `contiguous=true`,
  `hash_chain_valid=true`, `worm_anchor_verified=true` and matches `audit_chain_heads`; after 15
  min a checkpoint appears in `audit_hash_checkpoints` and WORM bucket with a valid signature.
