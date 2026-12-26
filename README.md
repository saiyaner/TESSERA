# TESSERA v3.1 — Collaborative 3D Modeling & Spatial Governance Studio

TESSERA adalah studio pemodelan 3D kolaboratif bergaya **Blender + Figma** untuk tim kreatif, rekayasa 3D, otomotif, dan game studio. Sistem ini menggabungkan viewport 3D responsif 60 FPS (BVH raycasting, CSG Boolean, PBR, LookDev environment, Mesh Edit Mode), kolaborasi real-time berbasis **Yjs/Yrs CRDT** dengan *per-user* `Y.UndoManager` dan **Distributed Node Locking**, serta fondasi tata kelola enterprise (*progressive disclosure*): audit pra-unggah **Rust WASM**, **3-Way Semantic Branch Merge**, **6-Gate Release Sign-Off**, dan jejak audit kriptografis **SHA-256 & WORM**.

---

## Arsitektur Sistem

TESSERA dibangun dengan pendekatan **Modular Monolith** berbasis Rust (5 workspace crates) + **Out-of-Process Asset Worker** + **React 19 / Three.js / Yjs / Web Worker Frontend**.

```mermaid
flowchart LR
    subgraph Client["Frontend Web Studio (apps/web)"]
        UI["React 19 + TypeScript + R3F (Three.js + BVH + CSG)"]
        CRDT["Yjs CRDT + Y.UndoManager + Modular Zustand Stores"]
        WASM["Web Workers: wasm-inspector & wasm-mesh-kernel"]
        IDB["IndexedDB v2 Offline Queue"]
        SBX["Sandbox UI (lazy, VITE_ENABLE_SANDBOX/DEV only)"]
    end

    subgraph Backend["Rust Modular Monolith (crates/sync-server)"]
        API["REST API (/api/v1) + Auth/MFA + Password Reset"]
        WS["34-Byte Binary WS Hub (Base64 Wire) + Yrs CRDT + Redis Pub/Sub"]
        MERGE["3-Way Semantic Merge, RBAC & 6-Gate Governance"]
    end

    subgraph Worker["Out-of-Process Worker (crates/asset-worker)"]
        PIPE["45s Lease Loop + Job Reaper + GLB Sanitizer + Artifact Pipeline"]
        RELAY["Outbox Relay + Lock Reaper + WORM Checkpointer"]
    end

    subgraph Storage["Data & Storage Layer"]
        PG["PostgreSQL 16+ (23 Entities, FORCE RLS, Migrations 0001–0015)"]
        REDIS["Redis (Auth Pub/Sub, Rate Limit, Tickets, Password Reset Tokens)"]
        S3["S3 / MinIO (Raw, Derived Artifacts, WORM Bucket)"]
    end

    UI <--> CRDT
    UI --> WASM
    CRDT <--> IDB
    CRDT <-->|"HTTPS + 34-Byte WS"| Backend
    UI -->|"Presigned Multipart Upload"| S3
    Backend <--> PG
    Backend <--> REDIS
    Backend <--> S3
    Worker <--> PG
    Worker <--> REDIS
    Worker <--> S3
```

### Crate Workspace (`Cargo.toml`)

| Crate | Peran |
| :--- | :--- |
| **`crates/shared-protocol`** | REST DTO lintas 15 domain, framing WebSocket biner 34-byte (Base64 wire), kontrak lock proof/idempotency, dan generator deklarasi TypeScript (`tsify`) yang diverifikasi terhadap `apps/web/src/types/protocol.ts`. |
| **`crates/wasm-inspector`** | Parser GLB/glTF 2.0 berbasis Rust yang dikompilasi ke WebAssembly (`apps/web/src/wasm/wasm_inspector_bg.wasm`) untuk pre-flight audit triangle/VRAM/`SHA-256` di browser. |
| **`crates/wasm-mesh-kernel`** | Kernel Edit Mode Rust WASM (`Extrude`, `Inset`, `Bevel`, `Subdivide`, `Move Selection`) dengan paritas 1:1 terhadap fallback TypeScript; dibatasi `MAX_SEGMENTS`, batas operasi, dan vertex/face ceiling. |
| **`crates/sync-server`** | Axum Modular Monolith: REST API `/api/v1`, WebSocket Hub + Redis Pub/Sub, Yrs CRDT, 3-way merge, 6-gate release, RLS tenant transactions, serta migrasi SQL `0001`–`0015`. |
| **`crates/asset-worker`** | Worker asinkron out-of-process: lease 45 detik + heartbeat 15 detik, sanitizer GLB, pipeline artefak (MESHOPT/DRACO, KTX2, LOD, thumbnail), reapers (job/lock/upload/outbox), dan WORM Merkle checkpointer bertanda tangan Ed25519. |

---

## Fitur Utama

### 1. Studio 3D Kolaboratif (Figma-First + Shortcut Blender)
- **7 Primitif Parametrik & Boolean CSG**: `box`, `sphere`, `cylinder`, `cone`, `torus`, `plane`, dan `capsule`, plus operasi non-destruktif `union` / `subtract` / `intersect` (`three-bvh-csg`) dengan ghost wireframe child saat dipilih.
- **Performa Viewport 60 FPS & LookDev**: `frameloop="demand"`, akselerasi BVH (`three-mesh-bvh`), cache geometri *ref-counted*, `RoomEnvironment` + `PMREMGenerator`, 4 preset environment (**Softbox**, **Auto Rim**, **Daylight**, **Dark Clay**) dengan kontrol exposure & ground grid yang tersinkronisasi lewat Yjs, renderer AgX, softbox HDRI, floor reflection, matcap, procedural PBR maps, shading (`Lit PBR`, `MatCap`, `Clay`, `Wireframe`, `Normals`, `LOD0..2`), ViewCube, export `.glb` kanonik, dan recovery `webglcontextlost`.
- **Phase 2 Mesh Edit Mode**: toggle `Object/Edit` dengan `Tab`, sub-mode `Vertex (1)` / `Edge (2)` / `Face (3)`, operasi deterministik `Extrude (E)`, `Inset (I)`, `Bevel (Ctrl/Cmd+B)` (manifold kedap air), `Subdivide` Catmull-Clark, `Move Selection`, riwayat `mesh_ops`, dan `Reset to Primitive` — berjalan di Web Worker off-thread (`wasmMeshWorker.ts`) dengan timeout/retry/fallback TS.
- **Ergonomi Figma + Blender**: Outliner rekursif dengan drag-and-drop reparenting (anti-cycle) & inline rename, Inspector kontekstual (`Design` / `Pins & Budget`) dengan *numeric scrub inputs*, Floating Tool Dock, Command Palette (`Cmd/Ctrl+K`), shortcut (`V/G/R/S`, `X/Y/Z`, `Shift+A`, `Shift+D`, `H`, `F`, `Ctrl/Cmd+G`, `Ctrl/Cmd+Z/Y`, `[`/`]`), dan *progressive disclosure* header dengan dropdown `Pipeline`.
- **Kolaborasi Real-Time & Offline**: Granular `Yjs`/`Yrs` CRDT (`Y.Map("scene") -> Y.Map("nodes") -> Y.Map(id)` + root `environment`) dengan isolasi `Y.UndoManager` per pengguna, *lock heartbeat renewal* 5 detik, `FrameAck` selective rollback + reload snapshot authoritative, IndexedDB v2 (`state_vectors`, `local_snapshots`, `pending_ops`), kursor raycast 3D ter-lerp + *follow camera*, serta **Guest Review token-scoped** (`/guest/:token`, canvas watermark, `HTTP 410 Gone` dari server, tanpa tombol un-revoke demo).
- **Auth & Account Recovery UI**: rute `/forgot-password` dan `/reset-password/:token` terhubung ke endpoint password reset nyata (token satu-kali pakai, verifikasi non-konsumtif, pencabutan seluruh sesi saat selesai), MFA TOTP enrollment/verify, dan session management.

### 2. Keamanan Multi-Tenant & Hardening Produksi
- **PostgreSQL 16+ `FORCE ROW LEVEL SECURITY`**: Aktif pada seluruh 23 tabel (22 tabel tenant + `users`) dengan role non-superuser terpisah (`tessera_app_role`, `tessera_worker_role`, `tessera_auditor_role`), hook `RESET ALL`, dan migrasi `0001`–`0015`.
- **Migrasi Database `0001`–`0015`**:
  - `0001`–`0012`: fondasi skema, trigger audit hash chain, RLS/role grants, index, upload quota reservation, status `COMPLETING`, metrik aset, dan lookup guest aman.
  - `0013_password_reset_tokens.sql`: kontrak password reset (state token single-use berbasis Redis, tanpa tabel baru; tetap dipertahankan sebagai migrasi no-op terdokumentasi).
  - `0014_audit_hardening_rls_and_auth.sql`: immutability `audit_hash_checkpoints` & `release_approvals`, hardening trigger hash chain, `SECURITY DEFINER` functions untuk password reset/refresh/TOTP step dengan `search_path` terkunci, kolom `totp_last_used_step`, unique index email case-insensitive, column-level grants organisasi + fungsi kuota, guard locked-branch diperluas, dan guest asset lookup dengan `view_count` + artefak `DRACO_GLB`/`MESHOPT_GLB`.
  - `0015_worker_outbox_recovery.sql`: kolom `processing_started_at` + reclaim atomik baris `outbox_events` `PROCESSING` yang macet (>2 menit) pada `fn_worker_claim_outbox_batch`.
- **Kriptografi & Auth Hardening**:
  - **Argon2id** (`m=65536,t=3,p=4`) untuk hash password + verifikasi dummy-hash constant-time untuk menyamakan timing email tidak terdaftar.
  - **Ed25519 (EdDSA) JWT** akses 15 menit + **rotating HttpOnly refresh cookie** dengan deteksi reuse dan pencabutan seluruh family/session saat password reset.
  - **TOTP MFA** (RFC 6238, **HMAC-SHA1**, 6 digit, toleransi ±1 step) dengan secret terenkripsi **AES-256-GCM** (nonce `OsRng`) dan konsumsi step atomik sekali-pakai (`fn_auth_consume_totp_step`).
  - **Password reset** memakai token 256-bit yang hanya disimpan sebagai hash SHA-256 di Redis; `/verify` non-konsumtif; `/complete` mengonsumsi atomik via `GETDEL`, memverifikasi `status = ACTIVE`, memperbarui hash Argon2id, dan mencabut semua sesi.
  - **RBAC terpusat** (`auth/rbac.rs`) di CRUD, WS ticket/CRDT/lock, merge, release, upload, dan guest link management; rate limiter token-bucket Redis pada seluruh endpoint auth/guest.
- **Audit Chain Verifier & WORM**: `verify_audit_chain` mempertahankan satu transaksi tenant (`FORCE RLS`) dengan keyset-pagination tanpa batas `LIMIT 500`, menghitung ulang hash `SHA-256` kanonik 15 atribut sesuai `jsonb_out` PostgreSQL, dan memverifikasi Merkle Root checkpoint terhadap `audit_hash_checkpoints` (`AC-02`).
- **Fail-Fast Keys, Cookies & Loopback**: Saat `TESSERA_ENV=production` (atau `APP_ENV`/`RUST_ENV`), `sync-server` menolak start tanpa `JWT_ED25519_PRIVATE_KEY_PEM` dan `TOTP_AES_256_KEY_HEX`, `asset-worker` menolak start tanpa `WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM`, cookie refresh otomatis `Secure`, dan CORS wajib allowlist eksplisit. Default dev/preview/Compose/OTel/.env.example seluruhnya **loopback `127.0.0.1`**; CORS default mencakup `5173` dan preview E2E `4173`.
- **Isolasi Sandbox (`VITE_ENABLE_SANDBOX`)**: Fixture sandbox (`apps/web/src/sandbox/fixtures.ts`) tidak lagi di-bundle statis ke entry produksi. `sandbox/runtime.ts` memuatnya secara lazy hanya bila `import.meta.env.DEV` atau `VITE_ENABLE_SANDBOX === "true"`; build produksi default menginisialisasi store kosong dan CI memverifikasi fixture (`org-0001-tessera-automotive`) tidak ada di chunk entry. E2E `sandbox-smoke` membangun preview dengan `VITE_ENABLE_SANDBOX=true`.
- **Rust WASM Pre-Flight Auditor & Streaming S3 SHA-256**: Menghitung triangle count, VRAM heuristik, rekomendasi kompresi, dan `SHA-256` di Web Worker sebelum upload; server memverifikasi ukuran (`HEAD`) dan SHA-256 streaming O(1)-RAM serta menghapus objek S3 korup (`AC-09`).
- **3-Way Semantic Branch Merge & 6-Gate Release Sign-Off**: Diff di luar transaksi DB untuk seluruh field `SemanticNode` (termasuk `csg`, `mesh_ops`, `environment`), `409 ERR_MERGE_HEAD_DRIFT`, 10-step atomic lock, bounded override maksimal `+25%`, dan TOTP MFA live wajib saat approval (`AC-05`, `AC-06`).

---

## Struktur Repositori

```text
TESSERA/
├── package.json                 # Root scripts (`dev`, `build`, `verify:wasm`, `typecheck`, `test:web`, `test:e2e*`)
├── Cargo.toml                   # Rust workspace (5 crates)
├── docker-compose.yml           # Layanan opsional (minio, redis berpassword, otel-collector, postgres profile) — loopback
├── .env.example                 # Template environment loopback, CORS 5173/4173, & kunci kriptografi persisten
├── scripts/
│   ├── tsconfig.json            # Strict TS config untuk tooling Node (`noUncheckedIndexedAccess`)
│   ├── dev.ts                   # Launcher tunggal strict TS via `tsx` (`npm run dev`), memuat `.env`
│   └── dev-services.ts          # Local S3 (:9000 + CORS ketat) & RESP2 Redis Pub/Sub (:6379)
├── crates/
│   ├── shared-protocol/         # REST DTO, 34-byte binary WS framing (Base64 wire), tsify TS export
│   ├── wasm-inspector/          # Parser GLB/glTF 2.0 Rust -> compiled WebAssembly
│   ├── wasm-mesh-kernel/        # Kernel Edit Mode Rust WASM (Extrude, Inset, Bevel, Subdivide, Move)
│   ├── sync-server/             # Axum Modular Monolith + WS Hub Redis Pub/Sub + migrasi SQL (0001–0015)
│   └── asset-worker/            # Worker async, sanitizer, reapers, persistent Ed25519 WORM checkpointer
├── apps/web/                    # React 19 + Strict TS + Vite + R3F + Yjs + BVH/CSG + IndexedDB v2
│   ├── src/api/client.ts        # Typed REST client (`/api/v1/*`) + refresh lock/BroadcastChannel + S3 multipart
│   ├── src/store/               # Modular stores (`useAuthStore`, `useViewportStore`, `useSceneDocStore`, `useGovernanceStore`)
│   ├── src/sync/                # `yjsSceneBinding`, `wsClient`, `wasmAuditWorker`, `meshKernelTs`, `wasmMeshWorker`
│   ├── src/sandbox/             # `runtime.ts` (gate lazy `VITE_ENABLE_SANDBOX`) + fixture simulasi offline
│   ├── src/features/studio/     # Outliner, Inspector, ToolDock, CommandPalette, Viewport, EditModeOverlay, GuestReview
│   ├── src/features/auth/       # Login, Register, ForgotPassword, ResetPassword, SecurityOffline
│   ├── src/wasm/                # Bundle `wasm-pack` siap pakai (`wasm_inspector` & `mesh-kernel`)
│   ├── playwright.config.ts     # Proyek `sandbox-smoke` & `live-backend` (preview loopback 127.0.0.1:4173)
│   └── e2e/
│       ├── sandbox-smoke.spec.ts # Uji offline sandbox: rute, studio, Edit Mode, LookDev, mobile
│       └── live-backend.spec.ts  # Uji full-stack live: AC-01–AC-10, auth/MFA/reset, collab, 410 Gone
├── infra/
│   ├── otel/                    # Konfigurasi OpenTelemetry Collector (loopback)
│   ├── verify-wasm.mjs          # Verifikasi hash SHA-256 artefak WASM yang di-check-in
│   └── wasm-checksums.sha256    # Manifest checksum `.wasm`
├── .github/workflows/ci.yml     # CI: Rust `--locked` tests + clippy, web typecheck/tests/build, guard sandbox & WASM hash
└── tests/                       # Skrip verifikasi SQL (`AC-02` & `AC-03`)
```

---

## Prasyarat

- **Node.js** `>= 20` & **npm** `>= 10`
- **Rust** toolchain (`cargo`, `rustc`); untuk rebuild WASM perlu target `wasm32-unknown-unknown` + `wasm-pack` (opsional untuk menjalankan aplikasi; binary `.wasm` sudah di-check-in)
- **PostgreSQL 16+** (default `127.0.0.1:5432`, database `tessera_db`)
- **`sqlx-cli`** untuk menjalankan migrasi: `cargo install sqlx-cli --no-default-features --features postgres,rustls`
- **Redis** & **S3/MinIO** — untuk dev lokal dapat dijalankan otomatis oleh `npm run dev` (loopback mock) atau lewat `docker compose up -d`

---

## Quick Start (Pengembangan Lokal)

### 1. Instalasi Dependensi
```bash
npm install
npm --prefix apps/web install
```

### 2. Konfigurasi Environment & Migrasi PostgreSQL (`0001`–`0015`)
Salin `.env.example` ke `.env` lalu sesuaikan kredensial lokal:
```bash
cp .env.example .env
```
Default `.env.example` sudah loopback (`127.0.0.1`) dan CORS `http://127.0.0.1:5173,http://localhost:5173,http://127.0.0.1:4173,http://localhost:4173` agar dev server maupun preview E2E diizinkan. Untuk deployment produksi (`TESSERA_ENV=production` / `APP_ENV` / `RUST_ENV`), **wajib** menyetel:
- `JWT_ED25519_PRIVATE_KEY_PEM`: Private key Ed25519 (PKCS#8 PEM atau 64-char hex seed) persisten untuk signing JWT.
- `TOTP_AES_256_KEY_HEX`: Kunci AES-256-GCM 32-byte (64 karakter hex) persisten untuk enkripsi `totp_secret_enc`.
- `WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM`: Private key Ed25519 (PKCS#8 PEM atau 64-char hex seed) persisten untuk tanda tangan Merkle Root WORM pada `asset-worker`.
- `COOKIE_SECURE`: Default otomatis `true` di produksi dan `false` di dev HTTP lokal.
- `CORS_ALLOWED_ORIGINS`: Daftar origin frontend eksplisit (wajib di produksi).
- `DATABASE_URL`, `APP_DATABASE_URL`, `WORKER_DATABASE_URL`, `REDIS_PASSWORD`/`REDIS_URL`, `MINIO_*`: ganti seluruh nilai `change_me_*` (Compose mewajibkan secret melalui `${VAR:?}`).

Jalankan seluruh migrasi SQLx (`0001` hingga `0015`):
```bash
sqlx migrate run --source crates/sync-server/migrations --database-url "$DATABASE_URL"
```
Verifikasi RLS & audit chain langsung di PostgreSQL:
```bash
psql "$DATABASE_URL" -f tests/db_ac02_ac03_verify.sql
```

### 3. Jalankan Seluruh Stack dalam Satu Perintah
```bash
npm run dev
```

Layanan lokal yang dijalankan otomatis (semua bind loopback):
- **Local S3 Storage** → `http://127.0.0.1:9000` (`.tessera-data/s3`)
- **Local Redis (RESP2 + Pub/Sub)** → `127.0.0.1:6379`
- **Rust `sync-server`** → `http://127.0.0.1:8080` (`GET /healthz`)
- **Rust `asset-worker`** → worker asinkron, pipeline artefak, reapers, & WORM checkpointer
- **Frontend Web Studio** → **`http://127.0.0.1:5173`** (Vite dev; preview E2E di `http://127.0.0.1:4173`)

---

## Perintah Pengujian, Build & CI

| Komponen | Perintah | Cakupan |
| :--- | :--- | :--- |
| **Rust Unit/Lib Tests** | `cargo test --workspace --lib --locked` + `cargo test -p shared-protocol --test protocol_tests --locked` + `cargo test -p wasm-inspector --test inspector_tests --locked` | Protocol framing/TS drift, WASM auditor, mesh kernel bounds/parity, auth/audit hashing, WORM key loading (sesuai job `rust` di CI) |
| **Rust Clippy** | `cargo clippy --workspace --all-targets --locked -- -D warnings` | Lint wajib nol warning di seluruh workspace |
| **Rust Integration (DB/Redis/S3)** | `cargo test --workspace --locked` | Memerlukan PostgreSQL + Redis + S3 aktif (`AC-01`–`AC-09`, acceptance & chaos drills) |
| **SQL RLS & Audit Chain** | `psql "$DATABASE_URL" -f tests/db_ac02_ac03_verify.sql` | Verifikasi `AC-02` & `AC-03` langsung di PostgreSQL |
| **Frontend Typecheck** | `npm run typecheck` | Strict TS (`strict`, `noUncheckedIndexedAccess`) di `scripts/` & `apps/web` |
| **Frontend Unit Tests** | `npm run test:web` | WS framing, Yjs CRDT + `Y.UndoManager`, `SceneRegistry` (BVH/CSG), paritas Rust/TS mesh kernel, differential WASM↔TS |
| **Frontend Production Build** | `npm run build` | `tsc -b && vite build`; chunk split (`vendor-bvh`, `vendor-yjs`, `vendor-three-*`, `vendor-postprocessing`, `vendor-react`) |
| **Sandbox Isolation Guard** | `npm run build` lalu cek entry chunk tidak mengandung `org-0001-tessera-automotive` | Dijalankan otomatis di CI; memastikan fixture sandbox lazy-only |
| **Verifikasi Hash WASM** | `npm run verify:wasm` | Mencocokkan `apps/web/src/wasm/**/*.wasm` terhadap `infra/wasm-checksums.sha256` |
| **Playwright E2E — Sandbox Smoke** | `npm run test:e2e:sandbox` | Proyek `sandbox-smoke` (`sandbox-smoke.spec.ts`): build preview dengan `VITE_ENABLE_SANDBOX=true`, blokir `/api/v1/*` offline; menguji rute landing/auth/sandbox/dashboard, wizard budget, WASM upload fallback, studio viewport, Quick Add/Undo/Redo, Edit Mode mesh kernel (`Extrude`, `Subdivide`, `Reset to Primitive`), kontrol LookDev (preset environment, exposure, grid, shading), 6-gate release/audit sandbox, state terminal `HTTP 410 Gone` tanpa tombol restore, dan mobile companion `390×844` |
| **Playwright E2E — Live Backend** | `E2E_LIVE_BACKEND=1 npm run test:e2e:live` *(PowerShell: `$env:E2E_LIVE_BACKEND="1"; npm run test:e2e:live`)* | Proyek `live-backend` (`live-backend.spec.ts`): hanya aktif dengan `E2E_LIVE_BACKEND=1`. Memerlukan full stack berjalan (PostgreSQL termigrasi `0001`–`0015`, Redis, S3/MinIO, `sync-server` di `127.0.0.1:8080`, `asset-worker` consume queue, CORS mengizinkan `http://127.0.0.1:4173`). Mencakup `AC-01`–`AC-10`: auth nyata + MFA TOTP, password reset API + UI (`/forgot-password`, `/reset-password/:token`), isolasi tenant RLS, WS fencing lock exact-match, audit hash chain, upload multipart streaming SHA-256 + worker pipeline, merge 3-way, bounded override + 6-gate atomic release lock, koneksi Yjs multi-context + Undo/Redo, penolakan node lock stale-session + selective rollback, persistensi LookDev ke snapshot server, serta guest review `/guest/:token` aktif → revoked/exhausted `HTTP 410 Gone`. Override target dengan `E2E_API_BASE_URL`, `E2E_WS_BASE_URL`, `E2E_WEB_ORIGIN` |
| **Playwright (default)** | `npm run test:e2e` | Menjalankan proyek `sandbox-smoke` (proyek `live-backend` di-ignore otomatis tanpa `E2E_LIVE_BACKEND=1`). Script `pretest:e2e` membangun web lebih dulu; `webServer` Playwright selalu rebuild dengan env sandbox dan menolak reuse server lama (`reuseExistingServer: false`) |
| **Instalasi Browser Playwright** | `npx --prefix apps/web playwright install chromium` | Chromium lokal diperlukan untuk menjalankan E2E (tidak diunduh otomatis). Jika browser sudah ada di cache dengan revisi berbeda, set `E2E_CHROMIUM_EXECUTABLE` ke path `chrome.exe` lokal |
| **CI GitHub Actions** | `.github/workflows/ci.yml` | Job `rust`: lib tests + integration protocol/inspector tests + clippy `-D warnings --locked`. Job `web`: `npm ci` root/web, `npm run typecheck`, `npm run test:web`, `npm run build`, guard fixture sandbox, dan `npm run verify:wasm` |

> Catatan E2E: kedua proyek memakai preview Vite loopback **`http://127.0.0.1:4173`** (`--strictPort`) agar sinkron dengan allowlist CORS backend. Suite sandbox tidak membutuhkan backend; suite live membutuhkan seluruh layanan termasuk `asset-worker` untuk gate pipeline `AC-04`.

---

## Rebuild WASM (`wasm-pack`)

Binary `.wasm` yang di-check-in diverifikasi CI melalui `npm run verify:wasm`. Jika source Rust WASM diubah, rebuild dengan `wasm-pack` (pastikan `rustup target add wasm32-unknown-unknown` sudah terpasang):

```bash
# 1. Rebuild WASM Inspector -> apps/web/src/wasm/
cd crates/wasm-inspector
wasm-pack build --target web --out-dir ../../apps/web/src/wasm
cd ../..

# 2. Rebuild WASM Mesh Kernel -> apps/web/src/wasm/mesh-kernel/
npm run build:wasm:mesh

# 3. Perbarui manifest checksum SHA-256 lalu verifikasi
sha256sum apps/web/src/wasm/wasm_inspector_bg.wasm apps/web/src/wasm/mesh-kernel/wasm_mesh_kernel_bg.wasm \
  > infra/wasm-checksums.sha256
npm run verify:wasm
```

Di Windows PowerShell, gunakan `Get-FileHash -Algorithm SHA256 <path>` untuk memperbarui dua baris hash pada `infra/wasm-checksums.sha256` dengan format `<64-hex>  <relative/path>.wasm`.
