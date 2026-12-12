# TESSERA v3.1 — Master Implementation Plan (`PLAN.md`)

**Status:** Fase 0 — Perencanaan & Fondasi Monorepo  
**Arsitektur Target:** Modular Monolith Rust (`Axum`, `Tokio`, `SQLx`, `Yrs`) + Out-of-Process Worker (`asset-worker`) + Frontend React 19 (`Vite`, `TypeScript`, `Tailwind CSS`, `@react-three/fiber`, `Three.js`, Rust WASM, IndexedDB v2)  
**Single Source of Truth:**
- [tessera_product_requirements_document_prd.md](file:///home/citaks/Codingan/TESSERA/tessera_product_requirements_document_prd.md) (`PRD.md`)
- [tessera_semantic_design_system_design_md.md](file:///home/citaks/Codingan/TESSERA/tessera_semantic_design_system_design_md.md) (`DESIGN.md`)
- [tessera_system_engineering_workflows_workflow_md.md](file:///home/citaks/Codingan/TESSERA/tessera_system_engineering_workflows_workflow_md.md) (`WORKFLOW.md`)
- [tessera_design_system.md](file:///home/citaks/Codingan/TESSERA/stitch_tessera_3d_studio_system/tessera_design_system.md) & 16 Layar Stitch (`stitch_tessera_3d_studio_system/`)

> **Catatan Lingkungan Lokal & Sumber Dokumen:**
> 1. PostgreSQL lokal dijalankan pada container Docker yang sudah ada (mis. `postgres-dev` pada port `5432`). Layanan `postgres` di `docker-compose.yml` diisolasi di bawah `profiles: ["db-bootstrap"]` agar tidak menabrak container aktif. Selalu jalankan `docker ps` sebelum menyalakan stack.
> 2. `AC-01` s.d. `AC-05` berasal langsung dari PRD Bagian 5; `AC-06` s.d. `AC-10` diturunkan secara langsung dari kebutuhan fungsional (`FR-01`–`FR-06`), target SLO non-fungsional, `WORKFLOW.md`, dan `DESIGN.md` guna melengkapi cakupan pengujian end-to-end `AC-01`–`AC-10` (file `.docx` Blueprint v3.1 tidak ditemukan di direktori workspace saat Fase 0).

---

## 1. Matriks Ketertelusuran Acceptance Criteria (`AC-01` – `AC-10`)

| ID | Nama Kriteria Penerimaan | Referensi Spesifikasi | Irisan Implementasi | Gerbang Verifikasi Utama |
| :--- | :--- | :--- | :--- | :--- |
| **AC-01** | **Exact Fencing Token & Distributed Node Lock** | PRD §5, FR-03.2–03.3, WORKFLOW §2.2 | Fase 5 (Slice 5.2) | Tes transaksi `SELECT ... FOR UPDATE` menolak lock hilang, kedaluwarsa, beda user/session, token lama (`<`), maupun token palsu lebih besar (`>`). |
| **AC-02** | **Cryptographic Audit Chain Continuity & WORM** | PRD §5, FR-06.3, WORKFLOW §5.3 | Fase 1 (Slice 1.3), Fase 7 (Slice 7.3) | Tes rollback + insert konkuren menjaga `chain_sequence` kontigu tanpa celah; mutasi 1 karakter terdeteksi oleh verifikator hash/Merkle/WORM. |
| **AC-03** | **Multi-Tenant Isolation (`FORCE RLS`)** | PRD §5, FR-01.1, NFR Keamanan | Fase 1 (Slice 1.2), Fase 3 (Slice 3.1) | Kueri oleh `tessera_app_role` tanpa `SET LOCAL app.current_org_id` mengembalikan `0` baris pada seluruh 22 tabel ber-RLS; pool mengeksekusi `RESET ALL`. |
| **AC-04** | **Worker Crash Recovery & Anti-Zombie Guard** | PRD §5, FR-02.3, WORKFLOW §1.2 | Fase 4 (Slice 4.2, 4.3) | `SIGKILL` pada `asset-worker` dipulihkan oleh Job Reaper setelah lease 45 detik (`< 55s`); zombie worker yang kembali terlambat menghasilkan `0 rows updated` karena `worker_attempt_id` berubah; `DEAD_LETTER` setelah 3 gagal. |
| **AC-05** | **Release Gate Atomicity (6 Pre-Gates + 10-Step Lock)** | PRD §5, FR-06.2, WORKFLOW §5.1–5.2 | Fase 7 (Slice 7.2) | Persetujuan gagal jika 1 dari 6 Pre-Gates tidak terpenuhi; keberhasilan mengunci cabang (`is_release_locked = TRUE`), memblokir seluruh 8 jalur mutasi, dan menulis snapshot + `release_approvals` + `audit_logs` + `outbox_events` dalam 1 transaksi. |
| **AC-06** | **Client WASM Pre-Flight & Streaming S3 Integrity** | FR-02.1–02.4, NFR Performa, WORKFLOW §1.1–1.2 | Fase 2 (Slice 2.2), Fase 4 (Slice 4.1) | Audit WASM GLB 50 MB di Web Worker `< 1.2s`; server memverifikasi `actual_size_bytes` dan streaming `SHA-256` di MinIO sebelum commit `asset_versions`; `raw_storage_key` fallback & hot-swap `asset_artifacts`. |
| **AC-07** | **3-Way Semantic Merge & Optimistic Head-Drift** | FR-04.1–04.3, WORKFLOW §3 | Fase 6 (Slice 6.1) | Diff semantik di luar transaksi mendeteksi konflik Transform/Material/Lighting/Delete-Modify/DAG Cycle/Asset Drift; commit menolak perubahan head dengan `409 ERR_MERGE_HEAD_DRIFT`. |
| **AC-08** | **Offline IndexedDB v2 Sync, Idempotency & Selective Rollback** | FR-05.1–05.2, WORKFLOW §4 | Fase 6 (Slice 6.2), Fase 8 (Slice 8.4) | Catch-up delta berjalan sebelum flush; duplikat `(client_op_id, payload_hash)` idempoten; reuse ID dengan payload berbeda mengembalikan `409 ERR_IDEMPOTENCY_PAYLOAD_MISMATCH`; node dengan lock stale di-rollback secara selektif. |
| **AC-09** | **Identity, Hardware-Backed TOTP MFA & Bounded Guest Access** | PRD §2, FR-01.2–01.3 | Fase 3 (Slice 3.2, 3.3) | `Argon2id` + 15m `EdDSA` JWT + rotasi HttpOnly Refresh Token; TOTP MFA (AES-256-GCM) wajib untuk `ORG_OWNER`/`ORG_ADMIN`/`can_approve_release`; `guest_share_links` menegakkan `max_views` atomik, `expires_at`, dan mode read-only. |
| **AC-10** | **32-Byte WS Framing, Ephemeral/Durable Separation & Studio UI** | FR-03.1, NFR Latensi, DESIGN.md | Fase 2 (Slice 2.1), Fase 5 (Slice 5.1), Fase 8 (Slice 8.1–8.5) | Header biner 32 byte (`0x5453`, ver `1`) memisahkan jalur Ephemeral (`< 40ms` p95, tanpa DB) dan Durable (`< 80ms` p95, `branch_sequence` kontigu); 16 layar UI mematuhi token Warm Tactile Graphite (`DESIGN.md`). |

---

## 2. Arsitektur Monorepo & Batas Modul

```text
TESSERA/
├── PLAN.md                          # Rencana kerja inkremental terikat AC-01..AC-10
├── .env.example                     # Kontrak variabel lingkungan (DB roles, MinIO, Redis, OTel)
├── docker-compose.yml               # Layanan pendukung (minio, redis, otel-collector) + postgres (db-bootstrap)
├── infra/otel/                      # Konfigurasi OpenTelemetry Collector
├── Cargo.toml                       # Root Cargo workspace (resolver = "2")
├── crates/
│   ├── shared-protocol/             # Header biner 32-byte, DTO lintas batas, tipe tsify -> TS
│   ├── wasm-inspector/              # Modul Rust WASM (gltf 2.0, VRAM heuristic, SHA-256)
│   ├── sync-server/                 # Modular Monolith Axum (REST Governance + WS Yrs CRDT + Migrations)
│   │   └── migrations/              # Skrip migrasi SQLx (23 entitas, FORCE RLS, trigger audit)
│   └── asset-worker/                # Out-of-process worker (SKIP LOCKED, lease/heartbeat, Meshopt/Draco/KTX2/LOD)
└── apps/
    └── web/                         # React 19 + Vite + TypeScript + Tailwind + R3F (Three.js) + IndexedDB v2
```

---

## 3. Rencana Eksekusi Inkremental (Fase 0 – Fase 8)

### Fase 0 — Fondasi Workspace, Infrastruktur & Perencanaan (Selesai di Tahap Ini)
**Tujuan:** Menetapkan rencana kerja, konfigurasi lingkungan lokal yang aman terhadap container Postgres aktif, kerangka Cargo workspace 4 crate, dan kerangka awal `apps/web`.  
**Deliverables:**
- `PLAN.md`, `.env.example`, `docker-compose.yml`, `infra/otel/otel-collector-config.yaml`
- `Cargo.toml` (root) + 4 crate skeleton (`shared-protocol`, `wasm-inspector`, `sync-server` + `migrations/`, `asset-worker`)
- `apps/web` (`package.json`, `tsconfig.json`, `vite.config.ts`, `index.html`, `src/index.css`, `src/main.tsx`, `src/App.tsx`)

**Verifikasi Fase 0:**
```bash
docker ps
cargo check --workspace
docker compose config --quiet
```

---

### Fase 1 — Skema PostgreSQL 16+ (23 Entitas), Role Non-Superuser, `FORCE RLS` & Audit Chain
**Target AC:** `AC-02`, `AC-03`  
**Dependensi:** Fase 0 selesai, database `tessera_db` aktif pada container PostgreSQL lokal.

#### Slice 1.1 — Bootstrap Role & Ekstensi Database
- Membuat migrasi inisialisasi database `tessera_db`, ekstensi (`pgcrypto`, `uuid-ossp`), sequence `node_lock_fencing_seq`, serta role non-superuser `tessera_app_role` dan `tessera_worker_role` dengan *least-privilege grants*.
- **Verifikasi:**
  ```bash
  sqlx migrate run --source crates/sync-server/migrations
  psql "$DATABASE_URL" -c "\du tessera_*"
  ```

#### Slice 1.2 — 23 Entitas Domain, Composite Foreign Keys & `FORCE RLS`
- Menyusun migrasi SQLx untuk seluruh 23 entitas (hierarki `organizations`, `users`, `org_memberships`, `workspaces`, `workspace_memberships`, `refresh_tokens`, `guest_share_links`, `scenes`, `scene_branches`, `asset_upload_sessions`, `asset_versions`, `asset_artifacts`, `asset_processing_jobs`, `crdt_snapshots`, `crdt_update_log`, `scene_node_locks`, `branch_merge_requests`, `merge_conflicts`, `spatial_annotations`, `annotation_replies`, `release_approvals`, `outbox_events`, `audit_logs` berpartisi kuartalan + `audit_chain_heads`).
- Menerapkan *Composite Foreign Keys* berbasis `org_id` serta mengaktifkan `ENABLE ROW LEVEL SECURITY` + `FORCE ROW LEVEL SECURITY` pada 22 tabel tenant-scoped menggunakan `NULLIF(current_setting('app.current_org_id', true), '')::uuid`.
- **Verifikasi (`AC-03`):**
  ```bash
  cargo test -p sync-server --test rls_isolation -- --nocapture
  # Menguji: kueri oleh APP_DATABASE_URL tanpa SET LOCAL app.current_org_id mengembalikan 0 baris di 22 tabel,
  # serta lintas-org SELECT/UPDATE/DELETE selalu gagal atau mengembalikan 0 baris.
  ```

#### Slice 1.3 — Trigger Rantai Hash Kriptografis Per Organisasi (`audit_logs` & `audit_chain_heads`)
- Mengimplementasikan trigger `BEFORE INSERT` `fn_audit_log_hash_chain()` yang melakukan `SELECT ... FOR UPDATE` pada `audit_chain_heads`, menaikkan `chain_sequence` secara kontigu, dan menghitung `SHA-256` dari serialisasi JSON kanonik 15 atribut audit.
- Memblokir `UPDATE` dan `DELETE` pada `audit_logs` melalui privilege & trigger imutabilitas.
- **Verifikasi (`AC-02`):**
  ```bash
  cargo test -p sync-server --test audit_chain_continuity -- --nocapture
  # Menguji: 20 transaksi konkuren + 5 transaksi rollback sengaja menghasilkan chain_sequence 1..N tanpa celah,
  # dan verifikator mendeteksi perubahan 1 byte payload.
  ```

---

### Fase 2 — Shared Binary Protocol & Rust WASM Pre-Flight Inspector
**Target AC:** `AC-06`, `AC-10`  
**Dependensi:** Fase 0 selesai.

#### Slice 2.1 — Kontrak Protokol Biner 32-Byte & Generasi Tipe TypeScript (`crates/shared-protocol`)
- Mengimplementasikan encoder/decoder header tetap 32 byte: `[magic: 0x5453][ver: 1][flags: u8][msg_type: u16][payload_len: u32][msg_id: u64][corr_id: u64][branch_seq: u64]` dengan unit test *round-trip*, *fuzz/malformed bounds*, dan batas ukuran frame.
- Menambahkan anotasi `serde` + `tsify` untuk seluruh DTO REST/WebSocket dan ekspor definisi tipe ke `apps/web/src/generated/`.
- **Verifikasi (`AC-10`):**
  ```bash
  cargo test -p shared-protocol
  ```

#### Slice 2.2 — Modul Rust WASM GLB Inspector (`crates/wasm-inspector`)
- Mengimplementasikan parser glTF 2.0 (`gltf`) + hashing `SHA-256` (`sha2`) untuk memvalidasi *magic bytes*, menghitung `triangle_count`, `vertex_count`, `draw_calls`, `max_texture_dimension`, `has_skinning`, `has_morph_targets`, dan estimasi heuristik VRAM.
- Membangun target `wasm32-unknown-unknown` via `wasm-pack` untuk dieksekusi di Web Worker browser tanpa memblokir *main thread*.
- **Verifikasi (`AC-06`):**
  ```bash
  cargo test -p wasm-inspector
  wasm-pack build crates/wasm-inspector --target web --out-dir ../../apps/web/src/wasm
  # Benchmark fixture GLB 50 MB: target < 1.2 detik pada Web Worker.
  ```

---

### Fase 3 — Identity, Tenant Context Guard, TOTP MFA, RBAC & Guest Links
**Target AC:** `AC-03`, `AC-09`  
**Dependensi:** Fase 1 dan Slice 2.1 selesai.

#### Slice 3.1 — Pool Connection Hygiene & Tenant Context Middleware
- Membangun modul `db` pada `sync-server` dengan `after_release` hook yang mengeksekusi `RESET ALL` pada setiap koneksi pool `APP_DATABASE_URL`, serta helper transaksi `with_org_tx(org_id, ...)` yang selalu menjalankan `SET LOCAL app.current_org_id`.
- **Verifikasi (`AC-03`):**
  ```bash
  cargo test -p sync-server --test pool_reset_hygiene
  ```

#### Slice 3.2 — Autentikasi `Argon2id`, `EdDSA` JWT (15m), Refresh Rotation & TOTP MFA
- Mengimplementasikan registrasi/login, hashing `Argon2id`, penerbitan JWT `EdDSA` berumur 15 menit, rotasi `HttpOnly` refresh token dengan deteksi *replay reuse*, serta pendaftaran/verifikasi TOTP RFC 6238 terenkripsi `AES-256-GCM`.
- Menegakkan kewajiban MFA pada `ORG_OWNER`, `ORG_ADMIN`, dan pengguna dengan `can_approve_release = TRUE`.
- **Verifikasi (`AC-09`):**
  ```bash
  cargo test -p sync-server --test auth_mfa_flow
  ```

#### Slice 3.3 — CRUD Hierarki Tenant, RBAC Workspace & External Guest Share Links
- Endpoint REST `/api/v1/orgs`, `/api/v1/workspaces`, `/api/v1/scenes`, `/api/v1/branches`, dan manajemen `guest_share_links` dengan pengurangan kuota `view_count < max_views` secara atomik (`UPDATE ... RETURNING`) dan pembatasan akses *read-only*.
- **Verifikasi (`AC-09`):**
  ```bash
  cargo test -p sync-server --test rbac_and_guest_links
  ```

---

### Fase 4 — Multipart S3 Asset Ingestion & Out-of-Process Asset Worker
**Target AC:** `AC-04`, `AC-06`  
**Dependensi:** Fase 1, Fase 3 selesai; `minio` dan `redis` berjalan via `docker compose up -d`.

#### Slice 4.1 — Multipart Upload Initiation & Streaming SHA-256 Verification (`sync-server`)
- `POST /api/v1/branches/{branch_id}/uploads/initiate`: cek kuota org, catat `asset_upload_sessions` (TTL 1 jam), terbitkan Presigned Multipart PUT URLs (min part 5 MB).
- `POST /api/v1/uploads/{session_id}/complete`: selesaikan multipart MinIO, baca objek secara *streaming* untuk verifikasi `actual_size_bytes` dan `SHA-256` penuh, lalu commit atomik `asset_versions` (`PENDING`), 5 jenis tugas `asset_processing_jobs`, dan `outbox_events`.
- **Verifikasi (`AC-06`):**
  ```bash
  docker compose up -d minio redis
  cargo test -p sync-server --test multipart_upload_integrity -- --nocapture
  ```

#### Slice 4.2 — Worker Lease Loop, Heartbeat, Job Reaper & Anti-Zombie Guard (`asset-worker`)
- Mengimplementasikan loop klaim tugas `FOR UPDATE SKIP LOCKED` menggunakan `WORKER_DATABASE_URL`, penerbitan `worker_attempt_id` (UUID), `lease_expires_at = NOW() + 45s`, background heartbeat tiap 15 detik, dan Job Reaper dengan *exponential backoff + jitter* hingga `DEAD_LETTER` pada percobaan ke-3.
- Setiap pembaruan status wajib menyertakan `WHERE id = $1 AND worker_attempt_id = $2`.
- **Verifikasi (`AC-04`):**
  ```bash
  cargo test -p asset-worker --test crash_recovery_anti_zombie -- --nocapture
  # Mensimulasikan SIGKILL/lease expiry -> Reaper requeue -> zombie completion ditolak (0 rows updated).
  ```

#### Slice 4.3 — Pipeline Artefak Turunan & Hot-Swap Event
- Implementasi eksekutor `SERVER_VALIDATE`, `GEOMETRY_COMPRESS` (adaptif: **Meshopt** jika `has_skinning || has_morph_targets`, **Draco** jika statis > 50.000 segitiga), `KTX2_TRANSCODE`, `LOD_GENERATE` (LOD0–LOD2), dan `THUMBNAIL_RENDER`.
- Menyimpan artefak terverifikasi `SHA-256` di `asset_artifacts` tanpa menimpa `raw_storage_key`, lalu menerbitkan event `AssetProcessingCompleted` ke Redis/WebSocket untuk hot-swap viewport.
- **Verifikasi (`AC-04`, `AC-06`):**
  ```bash
  cargo test -p asset-worker --test adaptive_pipeline_selection
  ```

---

### Fase 5 — Real-Time Spatial Collaboration (`Yrs`) & Exact-Match Node Locking
**Target AC:** `AC-01`, `AC-10`  
**Dependensi:** Fase 2, Fase 3 selesai; `redis` berjalan.

#### Slice 5.1 — WebSocket Room Manager, Jalur Ephemeral vs Durable & Redis Fan-Out
- Endpoint WS `/ws/v1/branches/{branch_id}` menggunakan framing biner 32 byte dari `shared-protocol`.
- **Jalur Ephemeral (`CursorMovement`, 30–60 Hz):** fan-out via Redis Pub/Sub dengan *spatial frustum interest filtering*, tanpa penulisan DB.
- **Jalur Durable (`CrdtUpdate`):** cek `is_release_locked = FALSE`, idempotensi `(client_op_id, payload_hash)`, penomoran kontigu `branch_sequence` pada `crdt_update_log`, apply ke `Yrs::Doc`, kirim ACK, lalu broadcast.
- **Verifikasi (`AC-10`):**
  ```bash
  cargo test -p sync-server --test ws_framing_and_yrs_sync -- --nocapture
  ```

#### Slice 5.2 — Pessimistic Lease Lock, Monotonic Fencing Token & Exact-Match Validation
- Implementasi `AcquireNodeLock` (idempoten terhadap `acquire_request_id`, UPSERT atomik mengambil `nextval('node_lock_fencing_seq')`, TTL 15s), `RenewNodeLock` (tiap 5s), `ReleaseNodeLock`, dan Lock Reaper (tiap 3s menyiarkan `NodeLockExpired`).
- Validasi `ValidateNodeOperation` dengan `SELECT ... FOR UPDATE` terurut leksikografis atas `node_id` (anti-deadlock batch) yang memeriksa kelima syarat eksak: ada baris lock, `expires_at > tx_now`, `holder_user_id == actor_id`, `holder_session_id == session_id`, dan `incoming_token == lock.fencing_token`.
- **Verifikasi (`AC-01`):**
  ```bash
  cargo test -p sync-server --test exact_fencing_token -- --nocapture
  # Menguji 6 kasus wajib: valid exact match, lock hilang, lock expired, beda user, beda session,
  # token lama (<), dan token palsu lebih besar (>).
  ```

---

### Fase 6 — Scene Branching, 3-Way Semantic Merge & Offline Sync Reconciliation
**Target AC:** `AC-07`, `AC-08`  
**Dependensi:** Fase 5 selesai.

#### Slice 6.1 — Branch Forking & 3-Way Semantic Merge Engine
- Endpoint pembuatan cabang (`parent_branch_id`, `base_snapshot_id`, `head_snapshot_id`) dan inisiasi `branch_merge_requests`.
- Dekode ketiga snapshot `Yrs` (Common Ancestor, Source, Target) **di luar transaksi DB** menjadi pohon semantik kanonik untuk mendeteksi konflik: Transform, Material, Lighting, Hierarchy DAG Cycle, Delete-Modify, dan Asset Version Drift.
- Eksekusi commit resolusi (`OURS`/`THEIRS`/`CUSTOM`) dalam transaksi pendek `FOR UPDATE` pada kedua cabang; membatalkan dengan `409 ERR_MERGE_HEAD_DRIFT` bila `head_snapshot_id` berubah sejak evaluasi.
- **Verifikasi (`AC-07`):**
  ```bash
  cargo test -p sync-server --test semantic_merge_engine -- --nocapture
  ```

#### Slice 6.2 — Server-Side Reconnect Catch-Up, Idempotency & Stale Lock Rejection
- Handshake sinkronisasi mengirimkan delta tertinggal berdasarkan `local_state_vector` dan `last_acked_branch_sequence` sebelum memproses flush antrean offline.
- Menjamin `(client_op_id, payload_hash)` identik diabaikan secara idempoten, payload mismatch mengembalikan `409 ERR_IDEMPOTENCY_PAYLOAD_MISMATCH`, dan node yang lock-nya kedaluwarsa mengembalikan `ERR_STALE_FENCING_TOKEN` agar klien melakukan *selective rollback*.
- **Verifikasi (`AC-08`):**
  ```bash
  cargo test -p sync-server --test offline_reconciliation_idempotency -- --nocapture
  ```

---

### Fase 7 — Spatial Annotations, 6-Gate Release Sign-Off & WORM Audit Anchoring
**Target AC:** `AC-02`, `AC-05`  
**Dependensi:** Fase 1, Fase 4, Fase 5, Fase 6 selesai.

#### Slice 7.1 — Spatial Annotations & Bounded Budget Override
- Endpoint pin komentar 3D (`pos_xyz`, `norm_xyz`, `cam_pos_xyz`, `cam_target_xyz`, `severity`: `INFO` | `MINOR` | `BLOCKER`) dan balasan utas.
- Endpoint *Bounded Admin Override* oleh Workspace Admin dengan batas keras maksimum `+25%` dari anggaran teknis dan alasan wajib tertulis di audit log.
- **Verifikasi (`AC-05`):**
  ```bash
  cargo test -p sync-server --test annotations_and_bounded_override
  ```

#### Slice 7.2 — 6 Pre-Release Gates & 10-Step Atomic Release Finalization
- Mengevaluasi 6 prasyarat rilis secara atomik (`validation_status='VALIDATED'`, `processing_status='COMPLETED'` + artefak terverifikasi, `budget_status='PASSED'` atau Bounded Override <= +25%, `0` BLOCKER aktif, reviewer `can_approve_release=TRUE` + sesi TOTP MFA terverifikasi, `0` Merge Request terbuka ke cabang target).
- Dalam satu transaksi `FOR UPDATE` pada cabang: menyimpan `release_approvals` + `gate_snapshot`, mengubah `review_status='APPROVED'`, menyetel `is_release_locked=TRUE` (menegakkan blokir mutasi di seluruh 8 jalur tulis), menyimpan snapshot `RELEASE_LOCK`, menulis `audit_logs`, dan memasukkan `outbox_events`.
- **Verifikasi (`AC-05`):**
  ```bash
  cargo test -p sync-server --test release_gate_atomicity -- --nocapture
  ```

#### Slice 7.3 — Periodic Merkle Root Signing & S3 Object Lock (WORM) Anchoring
- Job Auditor berkala (tiap 500 peristiwa atau 15 menit) menghitung *Merkle Root* per organisasi, menandatangani digest, dan mengarsipkan ke bucket `MINIO_BUCKET_WORM` (Object Lock), serta menyediakan endpoint verifikasi kontinuitas + deteksi tamper.
- **Verifikasi (`AC-02`):**
  ```bash
  cargo test -p asset-worker --test worm_merkle_verifier -- --nocapture
  ```

---

### Fase 8 — Frontend Studio 16 Layar (`apps/web`), R3F 3D Viewport, WASM Worker & IndexedDB v2
**Target AC:** `AC-01` – `AC-10` (End-to-End Integration)  
**Dependensi:** Fase 2–7 selesai (dapat dimulai paralel setelah kontrak Fase 2 & API Fase 3 stabil).

#### Slice 8.1 — Design System Tokens & Core Shell (`DESIGN.md` + Layar 01, 06, 07, 08, 09)
- Mengimplementasikan token Warm Tactile Graphite (`#111113`–`#242429`, Signal Vermilion `#F2542D`, titik status `6px`, tipografi `Inter`/`JetBrains Mono` dengan `tabular-nums`, radius `4px`/`6px`, panel flush `1px` hairline).
- Membangun layar Auth/MFA/Tenant Switcher (06), Workspace & 3D Scene Catalog (07), Team RBAC & Guest Links (08), dan Organization & New Scene Wizard (09).
- **Verifikasi:**
  ```bash
  npm --prefix apps/web run typecheck
  npm --prefix apps/web run build
  ```

#### Slice 8.2 — 3D Studio IDE, Tablet & Mobile Viewport (`Layar 02, 03, 04, 12`)
- Membangun viewport `@react-three/fiber` + `Three.js` dengan Floating HUD (`Orbit`/`Fly`, `Lit PBR`/`Wireframe`/`Normals`/`LOD0–2`, `Measure`, `Drop Pin`), Scene Outliner dengan label lock inline (`Nama • #Token`), Hairline Inspector Telemetry, Spatial Pin + animasi *camera bookmark*, serta External Guest Presentation ber-watermark diagonal `8%`.
- **Verifikasi:**
  ```bash
  npm --prefix apps/web run test
  ```

#### Slice 8.3 — WASM Upload Pre-Flight, Hot-Swap & Worker Console (`Layar 10, 14`)
- Integrasi Web Worker `wasm-inspector`, unggah *chunked multipart* S3 paralel, tampilan progres audit pra-unggah, hot-swap otomatis ke Meshopt/KTX2/LOD saat `AssetProcessingCompleted` diterima, serta konsol pemantau lease/heartbeat worker.
- **Verifikasi (`AC-04`, `AC-06`):**
  ```bash
  npm --prefix apps/web run test:e2e -- --grep "wasm-upload-and-hotswap"
  ```

#### Slice 8.4 — Kolaborasi WS 32-Byte, IndexedDB v2 Offline Queue & 3-Way Merge (`Layar 05, 11, 16`)
- Klien WebSocket biner 32 byte + sinkronisasi `Yjs`/`Yrs`, penyimpanan IndexedDB v2 (`local_snapshot`, `state_vector`, `ack_cursor`, `pending_operations_queue`), UI inspektor antrean offline + *selective rollback*, graf cabang + *time-travel scrubber* (11), dan *split viewport* resolusi konflik 3-Way Merge (05).
- **Verifikasi (`AC-01`, `AC-07`, `AC-08`, `AC-10`):**
  ```bash
  npm --prefix apps/web run test:e2e -- --grep "collab-lock-merge-offline"
  ```

#### Slice 8.5 — 6-Gate Release Sign-Off & Immutable Audit Ledger (`Layar 13, 15`) + Full Regression Suite
- Layar evaluasi 6 Pre-Release Gates + panel Bounded Override (+25% maks) + verifikasi MFA untuk 10-Step Atomic Lock (13), serta penjelajah Audit Ledger berantai hash + WORM Verifier (15).
- **Verifikasi Akhir Full-Stack (`AC-01` – `AC-10`):**
  ```bash
  cargo test --workspace
  npm --prefix apps/web run typecheck && npm --prefix apps/web run build
  npm --prefix apps/web run test:e2e
  ```

---

## 4. Aturan Kualitas & Observabilitas Lintas Fase
1. **Tanpa Logika Bisnis Prematur:** Setiap slice hanya menambahkan kode yang terikat pada AC targetnya beserta tes otomatisnya.
2. **Instrumentasi OpenTelemetry:** Setiap handler HTTP/WS (`sync-server`) dan job executor (`asset-worker`) menyebarkan `trace_id`, `org_id`, `branch_id`, dan `worker_attempt_id` ke `OTEL_EXPORTER_OTLP_ENDPOINT`.
3. **Zero Cross-Tenant Leakage Gate:** Tidak ada migrasi tabel tenant baru yang boleh digabungkan tanpa kebijakan `FORCE RLS` dan uji isolasi `AC-03`.
