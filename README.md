# TESSERA v3.1 — Enterprise 3D Production & Spatial Governance Studio

TESSERA adalah platform produksi 3D kolaboratif dan tata kelola spasial (*spatial governance*) bergaya **Figma** untuk tim rekayasa 3D, otomotif, dan game studio. Sistem ini menyatukan audit pra-unggah aset `.glb`/`.gltf` di browser berbasis **Rust WebAssembly**, kolaborasi viewport 3D real-time berbasis **Yrs CRDT** dan **Distributed Node Locking**, **3-Way Semantic Branch Merge**, hingga persetujuan rilis **6-Gate Release Sign-Off** dengan jejak audit kriptografis **SHA-256 & WORM**.

---

## Arsitektur Sistem

TESSERA dibangun dengan pendekatan **Modular Monolith** berbasis Rust + **Out-of-Process Asset Worker** + **React 19 / Three.js / Rust WASM Frontend**.

```mermaid
flowchart LR
    subgraph Client["Frontend Web Studio (apps/web)"]
        UI["React 19 + TypeScript + R3F (Three.js)"]
        WASM["Rust WASM Pre-Flight Auditor (Web Worker)"]
        IDB["IndexedDB v2 Offline Queue"]
    end

    subgraph Backend["Rust Modular Monolith (crates/sync-server)"]
        API["REST API (/api/v1) + Auth/MFA (Ed25519 + Argon2id)"]
        WS["34-Byte Binary WS Hub + Yrs CRDT + Exact Node Locks"]
        MERGE["3-Way Semantic Merge & 6-Gate Governance"]
    end

    subgraph Worker["Out-of-Process Worker (crates/asset-worker)"]
        PIPE["45s Lease Loop + Job Reaper + GLB Sanitizer"]
        RELAY["Outbox Relay + Lock Reaper + WORM Checkpointer"]
    end

    subgraph Storage["Data & Storage Layer"]
        PG["PostgreSQL 16+ (23 Entities, 22x FORCE RLS)"]
        REDIS["Redis (Pub/Sub, Rate Limit, 30s WS Tickets)"]
        S3["S3 / MinIO (Raw, Derived Artifacts, WORM Bucket)"]
    end

    UI --> WASM
    UI <--> IDB
    UI <-->|"HTTPS + 34-Byte WS"| Backend
    UI -->|"Presigned Multipart Upload"| S3
    Backend <--> PG
    Backend <--> REDIS
    Backend <--> S3
    Worker <--> PG
    Worker <--> REDIS
    Worker <--> S3
```

---

## Fitur Utama

### 1. Alur Kerja Web Interaktif Bergaya Figma (`apps/web`)
- **Halaman Sambutan (`/`)**: Penjelasan lengkap platform, pratinjau viewport 3D interaktif (`Lit PBR` / `Wireframe` / `Normals`), eksplorasi alur kerja 4 tahap, dan akses langsung ke Guest Preview.
- **Autentikasi (`/login` & `/register`)**: Registrasi akun & provisioning workspace organisasi baru, login dengan TOTP MFA 6 digit, serta tombol **Instant Demo Login**.
- **Dashboard Akun (`/dashboard`)**: Sidebar workspace, switcher organisasi multi-tenant, pencarian & filter status scene (`WIP` / `QA_GATE` / `APPROVED`), tampilan Grid/List, duplikat/hapus scene, dan meter kuota S3.
- **Editor 3D Studio (`/studio/:sceneId`)**: Viewport React Three Fiber responsif (**Desktop IDE**, **Tablet Glass Drawer**, **Mobile Companion**), Scene Outliner dengan acquire/release node lock, Transform Gizmo 3-axis, live raycast cursors, pin anotasi spasial, dan hot-swap otomatis dari raw GLB ke derived `MESHOPT/KTX2`.
- **Guest Review Presentation (`/guest-preview`)**: Mode pratinjau klien read-only dengan watermark diagonal berulang (`opacity: 0.08`) dan penanganan bersih `HTTP 410 Gone` saat tautan dicabut atau mencapai `max_views`.

### 2. Keamanan Multi-Tenant & Tata Kelola Produksi
- **PostgreSQL 16+ `FORCE ROW LEVEL SECURITY`**: Aktif penuh pada 22 tabel tenant + `users` dengan role non-superuser terpisah (`tessera_app_role`, `tessera_worker_role`, `tessera_auditor_role`) dan hook pool `RESET ALL`.
- **Exact-Match Distributed Node Locking**: Fencing token monotonik (`node_lock_fencing_seq`), validasi `SELECT ... FOR UPDATE` dalam transaksi mutasi yang menolak token kedaluwarsa maupun token palsu yang lebih tinggi (`AC-01`).
- **Rust WASM Pre-Flight Auditor & Streaming S3 SHA-256**: Menghitung triangle count, VRAM heuristik, rekomendasi kompresi adaptif (`MESHOPT_GLB` / `DRACO_GLB`), dan full-object `SHA-256` di Web Worker sebelum upload, lalu diverifikasi ulang secara streaming di server (`AC-09`).
- **Lease-Monitored Async Worker**: Klaim job `FOR UPDATE SKIP LOCKED`, lease 45 detik dengan heartbeat 15 detik, anti-zombie conditional commit, dan Job Reaper dengan exponential backoff (`AC-04`).
- **3-Way Semantic Branch Merge**: Diff di luar transaksi database untuk mendeteksi konflik Transform, Material, Lighting, Delete-Modify, DAG Cycle, dan Asset Version Drift + proteksi `409 ERR_MERGE_HEAD_DRIFT` (`AC-05`).
- **6-Gate Release Sign-Off & Bounded Override**: Pemisahan 6 gerbang rilis + 10-step atomic lock (`is_release_locked = TRUE`), override budget maksimal `+25%` dengan alasan tertulis minimal 20 karakter, dan TOTP MFA wajib (`AC-06`).
- **Immutable Audit Ledger & WORM**: Tabel `audit_logs` terpartisi kuartalan, append-only (`REVOKE UPDATE, DELETE, TRUNCATE`), hash chain `SHA-256` kanonik 15 atribut tanpa celah per organisasi (`AC-02`), serta arsip Merkle Root ke bucket WORM.

---

## Struktur Repositori

```text
TESSERA/
├── package.json                 # Unified root script (`npm run dev`, test, build)
├── Cargo.toml                   # Rust workspace (4 crates)
├── docker-compose.yml           # Layanan opsional (minio, redis, otel-collector, postgres profile)
├── .env.example                 # Template konfigurasi environment
├── PLAN.md                      # Roadmap implementasi terikat AC-01 s.d. AC-10
├── scripts/
│   ├── dev.mjs                  # Launcher tunggal lokal untuk semua service (`npm run dev`)
│   └── dev-services.mjs         # Local filesystem S3 (:9000) & in-memory Redis (:6379)
├── crates/
│   ├── shared-protocol/         # 15 domain REST DTO, 34-byte binary WS framing, tsify TS export
│   ├── wasm-inspector/          # Parser GLB/glTF 2.0 Rust -> compiled WebAssembly
│   ├── sync-server/             # Axum Modular Monolith + migrasi SQL (0001–0008)
│   └── asset-worker/            # Out-of-process worker, sanitizer, reapers, WORM checkpointer
├── apps/web/                    # React 19 + TypeScript + Vite + Tailwind CSS + R3F + IndexedDB v2
│   ├── src/wasm/                # Bundle hasil build `wasm-pack` siap pakai
│   └── e2e/                     # Playwright E2E test suite (Desktop & Mobile)
├── infra/otel/                  # Konfigurasi OpenTelemetry Collector
└── tests/                       # Skrip verifikasi SQL (AC-02 & AC-03)
```

---

## Prasyarat

- **Node.js** `>= 20` & **npm**
- **Rust** toolchain (`cargo`, `rustc`) + target `wasm32-unknown-unknown` (hanya jika ingin rebuild WASM)
- **PostgreSQL 16+** (berjalan di `127.0.0.1:5432` dengan database `tessera_db`)

---

## Quick Start (Pengembangan Lokal)

### 1. Instalasi Dependensi Frontend
```bash
npm --prefix apps/web install
```

### 2. Siapkan Database & Jalankan Migrasi PostgreSQL
Salin `.env.example` ke `.env` dan sesuaikan kredensial PostgreSQL jika perlu:
```bash
cp .env.example .env
```

Pastikan database `tessera_db` sudah dibuat di PostgreSQL lokal, lalu jalankan migrasi SQLx:
```bash
sqlx migrate run --source crates/sync-server/migrations --database-url "$DATABASE_URL"
```

### 3. Jalankan Seluruh Stack dalam Satu Perintah
```bash
npm run dev
```

Perintah `npm run dev` secara otomatis menjalankan seluruh komponen secara lokal (tanpa perlu container tambahan selain PostgreSQL):
- **Local S3 Storage** → `http://127.0.0.1:9000` (disimpan di `.tessera-data/s3`)
- **Local Redis (RESP2)** → `redis://127.0.0.1:6379`
- **Rust `sync-server`** → `http://127.0.0.1:8080` (`GET /healthz`)
- **Rust `asset-worker`** → worker asinkron & background reapers
- **Frontend Web Studio** → **`http://localhost:5173`**

Tekan **`Ctrl+C`** untuk menghentikan seluruh proses secara bersih.

### Akun Demo Cepat
Buka `http://localhost:5173` → klik **Sign In** (atau **Get Started** untuk mendaftar akun baru):
- **Email**: `nadia@kinetix.studio`
- **Password**: `tessera123`
- **TOTP MFA**: `482910`
- Atau klik tombol **Instant Demo Login** pada halaman `/login`.

---

## Perintah Pengujian & Verifikasi

| Komponen | Perintah | Cakupan |
| :--- | :--- | :--- |
| **Rust Workspace Tests** | `cargo test --workspace` | Protocol framing, WASM auditor, `AC-01..AC-09`, STRIDE/RBAC, Chaos drills (`SIGKILL`/`SIGSTOP`) |
| **SQL RLS & Audit Chain** | `psql "$DATABASE_URL" -f tests/db_ac02_ac03_verify.sql` | Verifikasi `AC-02` (gapless hash chain) & `AC-03` (FORCE RLS + Cross-tenant FK) |
| **Frontend Typecheck** | `npm run typecheck` | TypeScript strict check (`tsc --noEmit`) |
| **Frontend Unit Tests** | `npm run test:web` | 34-byte binary WS framing & IndexedDB v2 offline rollback (`AC-08`) |
| **Frontend Production Build** | `npm run build:web` | Compile TypeScript + bundle Vite + WASM asset |
| **Playwright E2E Suite** | `npm run test:e2e` | Alur penuh Welcome → Register → Login → Dashboard → 3D Studio → WASM → Merge → 6-Gate Release → WORM Audit (Desktop & Mobile) |
| **Rebuild Rust WASM** | `cd crates/wasm-inspector && wasm-pack build --target web --out-dir ../../apps/web/src/wasm` | Rebuild binary `wasm_inspector_bg.wasm` |

---

## Ringkasan Acceptance Criteria (`AC-01` – `AC-10`)

| ID | Kriteria | Status |
| :--- | :--- | :--- |
| `AC-01` | Exact-match distributed node locking & penolakan stale/forged fencing token | Terverifikasi |
| `AC-02` | Gapless per-org audit hash chain (`SHA-256` kanonik 15 atribut) + WORM checkpoint | Terverifikasi |
| `AC-03` | Zero cross-tenant leakage (`FORCE RLS` 22 tabel + Composite FK + `RESET ALL`) | Terverifikasi |
| `AC-04` | Pemulihan crash worker (`SIGKILL`/`SIGSTOP`) oleh Job Reaper & anti-zombie guard | Terverifikasi |
| `AC-05` | 3-Way semantic branch merge + proteksi `409 ERR_MERGE_HEAD_DRIFT` | Terverifikasi |
| `AC-06` | 6-Gate Release Sign-Off, Bounded Override (`<= +25%`), MFA, & branch lock permanen | Terverifikasi |
| `AC-07` | Rekonstruksi penuh state Yrs CRDT setelah restart server dari snapshot + update log | Terverifikasi |
| `AC-08` | Antrean offline IndexedDB v2 (`client_op_id` UUIDv7) & selective rollback | Terverifikasi |
| `AC-09` | Rust WASM pre-flight audit + verifikasi streaming full-object `SHA-256` di server | Terverifikasi |
| `AC-10` | End-to-end journey Desktop (`1440×900`) & Mobile (`390×844`) + Guest `HTTP 410 Gone` | Terverifikasi |

---

## Dokumen Referensi

- [PLAN.md](PLAN.md) — Peta implementasi bertahap dan perintah verifikasi per fase
- [tessera_product_requirements_document_prd.md](tessera_product_requirements_document_prd.md) — Product Requirements Document (PRD)
- [tessera_semantic_design_system_design_md.md](tessera_semantic_design_system_design_md.md) — Semantic Design System (Warm Graphite & Signal Vermilion)
- [tessera_system_engineering_workflows_workflow_md.md](tessera_system_engineering_workflows_workflow_md.md) — System Engineering Workflows
