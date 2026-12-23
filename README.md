# TESSERA v3.1 — Collaborative 3D Modeling & Spatial Governance Studio

TESSERA adalah studio pemodelan 3D kolaboratif bergaya **Blender + Figma** untuk tim kreatif, rekayasa 3D, otomotif, dan game studio. Sistem ini menggabungkan viewport 3D responsif 60 FPS (BVH raycasting, CSG Boolean, PBR, Mesh Edit Mode), kolaborasi real-time berbasis **Yjs/Yrs CRDT** dengan *per-user* `Y.UndoManager` dan **Distributed Node Locking**, serta fondasi tata kelola enterprise (*progressive disclosure*): audit pra-unggah **Rust WASM**, **3-Way Semantic Branch Merge**, **6-Gate Release Sign-Off**, dan jejak audit kriptografis **SHA-256 & WORM**.

---

## Arsitektur Sistem

TESSERA dibangun dengan pendekatan **Modular Monolith** berbasis Rust (5 workspace crates) + **Out-of-Process Asset Worker** + **React 19 / Three.js / Yjs / Web Worker Frontend**.

```mermaid
flowchart LR
    subgraph Client["Frontend Web Studio (apps/web)"]
        UI["React 19 + TypeScript + R3F (Three.js + BVH + CSG)"]
        CRDT["Yjs CRDT + Y.UndoManager + Modular Zustand Stores"]
        WASM["Web Workers: wasm-inspector & Mesh Edit Kernel"]
        IDB["IndexedDB v2 Offline Queue"]
    end

    subgraph Backend["Rust Modular Monolith (crates/sync-server)"]
        API["REST API (/api/v1) + Auth/MFA (Ed25519 + Argon2id)"]
        WS["34-Byte Binary WS Hub (Base64 Wire) + Yrs CRDT + Redis Pub/Sub"]
        MERGE["3-Way Semantic Merge & 6-Gate Governance"]
    end

    subgraph Worker["Out-of-Process Worker (crates/asset-worker)"]
        PIPE["45s Lease Loop + Job Reaper + GLB Sanitizer"]
        RELAY["Outbox Relay + Lock Reaper + WORM Checkpointer"]
    end

    subgraph Storage["Data & Storage Layer"]
        PG["PostgreSQL 16+ (23 Entities, 22x FORCE RLS, Migrations 0001–0012)"]
        REDIS["Redis (Pub/Sub, Rate Limit, 30s WS Tickets)"]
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

---

## Fitur Utama

### 1. Studio 3D Kolaboratif (Figma-First + Shortcut Blender)
- **7 Primitif Parametrik & Boolean CSG**: `box`, `sphere`, `cylinder`, `cone`, `torus`, `plane`, dan `capsule`, plus operasi non-destruktif `union` / `subtract` / `intersect` (`three-bvh-csg`) dengan ghost wireframe child saat dipilih.
- **Performa Viewport 60 FPS**: `frameloop="demand"`, akselerasi BVH (`three-mesh-bvh`), cache geometri *ref-counted*, `RoomEnvironment` + `PMREMGenerator` (4 preset lighting), 8 preset material PBR, shading (`Lit PBR`, `Clay`, `Wireframe`, `Normals`, `LOD0..2`), HTML/SVG ViewCube, export langsung ke binary `.glb`, dan recovery `webglcontextlost`.
- **Phase 2 Mesh Edit Mode**: toggle `Object/Edit` dengan `Tab`, sub-mode `Vertex (1)` / `Edge (2)` / `Face (3)`, operasi deterministik `Extrude (E)`, `Inset (I)`, `Bevel (Ctrl/Cmd+B)` (manifold kedap air), `Subdivide` Catmull-Clark, `Move Selection`, riwayat `mesh_ops`, dan `Reset to Primitive` — berjalan di Web Worker off-thread (`wasmMeshWorker.ts` dengan paritas 1:1 terhadap crate Rust `crates/wasm-mesh-kernel`).
- **Ergonomi Figma + Blender**: Outliner rekursif dengan drag-and-drop reparenting (anti-cycle) & inline rename, Inspector kontekstual (`Design` / `Pins & Budget`) dengan *numeric scrub inputs*, Floating Tool Dock, Command Palette (`Cmd/Ctrl+K`), shortcut (`V/G/R/S`, `X/Y/Z`, `Shift+A`, `Shift+D`, `H`, `F`, `Ctrl/Cmd+G`, `Ctrl/Cmd+Z/Y`, `[`/`]`), dan *progressive disclosure* header 44px dengan dropdown `Pipeline`.
- **Kolaborasi Real-Time**: Granular `Yjs`/`Yrs` CRDT (`Y.Map("scene") -> Y.Map("nodes") -> Y.Map(id)`) dengan isolasi `Y.UndoManager` per pengguna, *lock heartbeat renewal* 5 detik, `FrameAck` selective rollback, kursor raycast 3D ter-lerp + *follow camera*, dan **Guest Review Presentation** (`/guest-preview` dengan watermark & `HTTP 410 Gone`).

### 2. Keamanan Multi-Tenant & Hardening Produksi
- **PostgreSQL 16+ `FORCE ROW LEVEL SECURITY`**: Aktif pada 22 tabel tenant + `users` dengan role non-superuser terpisah (`tessera_app_role`, `tessera_worker_role`, `tessera_auditor_role`), hook `RESET ALL`, serta migrasi `0001–0012` (termasuk persistensi metrik aset aktual dan lookup aman aset guest).
- **Fail-Fast Keys & Secure Cookies**: Saat `TESSERA_ENV=production` (atau `APP_ENV` / `RUST_ENV`), `sync-server` menolak start tanpa `JWT_ED25519_PRIVATE_KEY_PEM` dan `TOTP_AES_256_KEY_HEX`, `asset-worker` menolak start tanpa `WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM`, dan cookie refresh otomatis menggunakan atribut `Secure` (`COOKIE_SECURE` dapat di-override eksplisit).
- **Exact-Match Distributed Node Locking**: Fencing token monotonik (`node_lock_fencing_seq`), `SELECT ... FOR UPDATE`, dan penolakan token kedaluwarsa/palsu (`AC-01`).
- **Rust WASM Pre-Flight Auditor & Streaming S3 SHA-256**: Menghitung triangle count, VRAM heuristik, rekomendasi kompresi, dan `SHA-256` di Web Worker sebelum upload (`AC-09`).
- **3-Way Semantic Branch Merge & 6-Gate Release Sign-Off**: Diff di luar transaksi DB untuk seluruh field `SemanticNode` (termasuk `csg` & `mesh_ops`), `409 ERR_MERGE_HEAD_DRIFT` (`AC-05`), 10-step atomic lock, bounded override maksimal `+25%`, dan TOTP MFA wajib (`AC-06`).
- **Unbounded Audit Ledger & WORM Verification**: `verify_audit_chain` melakukan keyset-pagination tanpa batas `LIMIT 500` atas seluruh riwayat `audit_logs`, menghitung ulang hash `SHA-256` kanonik 15 atribut sesuai `jsonb_out` PostgreSQL (`0005`), dan memvalidasi Merkle Root di `audit_hash_checkpoints` (`AC-02`).

---

## Struktur Repositori

```text
TESSERA/
├── package.json                 # Root scripts (`dev`, `build`, `build:wasm:mesh`, `typecheck`, `test:web`, `test:e2e`)
├── Cargo.toml                   # Rust workspace (5 crates)
├── docker-compose.yml           # Layanan opsional (minio, redis, otel-collector, postgres profile)
├── .env.example                 # Template environment & kunci kriptografi persisten
├── scripts/
│   ├── tsconfig.json            # Strict TypeScript config untuk tooling Node (`noUncheckedIndexedAccess`)
│   ├── dev.ts                   # Launcher tunggal strict TS via `tsx` (`npm run dev`)
│   └── dev-services.ts          # Local S3 (:9000 + CORS) & RESP2 Redis Pub/Sub (:6379)
├── crates/
│   ├── shared-protocol/         # REST DTO, 34-byte binary WS framing (Base64 wire), tsify TS export
│   ├── wasm-inspector/          # Parser GLB/glTF 2.0 Rust -> compiled WebAssembly
│   ├── wasm-mesh-kernel/        # Kernel Edit Mode Rust WASM (Extrude, Inset, Bevel, Subdivide, Move)
│   ├── sync-server/             # Axum Modular Monolith + WS Hub Redis Pub/Sub + migrasi SQL (0001–0012)
│   └── asset-worker/            # Worker async, sanitizer, reapers, persistent Ed25519 WORM checkpointer
├── apps/web/                    # React 19 + Strict TS + Vite + R3F + Yjs + BVH/CSG + IndexedDB v2
│   ├── src/api/client.ts        # Typed REST client (`/api/v1/*`) + refresh rotation & S3 multipart upload
│   ├── src/store/               # Modular stores (`useAuthStore`, `useViewportStore`, `useSceneDocStore`, `useGovernanceStore`)
│   ├── src/sync/                # `yjsSceneBinding`, `wsClient`, `wasmAuditWorker`, `meshKernelTs`, `wasmMeshWorker`
│   ├── src/features/studio/     # Outliner, Inspector, ToolDock, CommandPalette, Viewport & EditModeOverlay
│   ├── src/wasm/                # Bundle `wasm-pack` siap pakai (`wasm_inspector`)
│   └── e2e/                     # Playwright E2E test suite (Desktop & Mobile)
├── infra/otel/                  # Konfigurasi OpenTelemetry Collector
└── tests/                       # Skrip verifikasi SQL (`AC-02` & `AC-03`)
```

---

## Prasyarat

- **Node.js** `>= 20` & **npm**
- **Rust** toolchain (`cargo`, `rustc`) + target `wasm32-unknown-unknown` & `wasm-pack` (opsional, hanya untuk rebuild bundle WASM)
- **PostgreSQL 16+** (berjalan di `127.0.0.1:5432` dengan database `tessera_db`)

---

## Quick Start (Pengembangan Lokal)

### 1. Instalasi Dependensi
```bash
npm install
npm --prefix apps/web install
```

### 2. Konfigurasi Environment & Migrasi PostgreSQL
Salin `.env.example` ke `.env`:
```bash
cp .env.example .env
```
Untuk deployment produksi (`TESSERA_ENV=production`), **wajib** menyetel:
- `JWT_ED25519_PRIVATE_KEY_PEM`: Private key Ed25519 (PKCS#8 PEM atau 64-char hex seed) persisten untuk signing JWT.
- `TOTP_AES_256_KEY_HEX`: Kunci AES-256-GCM 32-byte (64 karakter hex) persisten untuk enkripsi `totp_secret_enc`.
- `WORM_CHECKPOINT_ED25519_PRIVATE_KEY_PEM`: Private key Ed25519 (PKCS#8 PEM atau 64-char hex seed) persisten untuk tanda tangan Merkle Root WORM pada `asset-worker`.
- `COOKIE_SECURE`: Default otomatis `true` di produksi dan `false` di dev HTTP lokal.
- `CORS_ALLOWED_ORIGINS`: Daftar origin frontend yang diizinkan.

Jalankan migrasi SQLx (`0001`–`0012`):
```bash
sqlx migrate run --source crates/sync-server/migrations --database-url "$DATABASE_URL"
```

### 3. Jalankan Seluruh Stack dalam Satu Perintah
```bash
npm run dev
```

Layanan lokal yang dijalankan otomatis:
- **Local S3 Storage** → `http://127.0.0.1:9000` (`.tessera-data/s3`)
- **Local Redis (RESP2 + Pub/Sub)** → `redis://127.0.0.1:6379`
- **Rust `sync-server`** → `http://127.0.0.1:8080` (`GET /healthz`)
- **Rust `asset-worker`** → worker asinkron, background reapers, & WORM checkpointer
- **Frontend Web Studio** → **`http://localhost:5173`**

---

## Perintah Pengujian & Build

| Komponen | Perintah | Cakupan |
| :--- | :--- | :--- |
| **Rust Unit & Compile Checks** | `cargo test -p shared-protocol && cargo test -p wasm-inspector && cargo test -p wasm-mesh-kernel && cargo test -p sync-server --lib && cargo test -p asset-worker --lib && cargo check --workspace --tests` | Protocol framing/TS drift, WASM auditor, mesh edit kernel, Yrs merge/auth/audit hashing, WORM key loading |
| **Rust Integration Tests (PostgreSQL)** | `cargo test --workspace` | Memerlukan PostgreSQL aktif (`AC-01`–`AC-09`, chaos drills) |
| **SQL RLS & Audit Chain** | `psql "$DATABASE_URL" -f tests/db_ac02_ac03_verify.sql` | Verifikasi `AC-02` & `AC-03` langsung di PostgreSQL |
| **Frontend Typecheck** | `npm run typecheck` | Strict TS (`strict: true` + `noUncheckedIndexedAccess: true`) di `scripts/` & `apps/web` |
| **Frontend Unit Tests** | `npm run test:web` | WS framing, Yjs CRDT + `Y.UndoManager`, `SceneRegistry` (BVH/CSG), paritas Rust/TS mesh kernel |
| **Frontend Production Build** | `npm run build` | Compile TypeScript + bundle Vite (`vendor-bvh`, `vendor-yjs`, `vendor-three`, workers) |
| **Playwright E2E Suite** | `npm run test:e2e` | Alur penuh Desktop (`1440×900`) & Mobile (`390×844`) |
| **Rebuild WASM Inspector** | `cd crates/wasm-inspector && wasm-pack build --target web --out-dir ../../apps/web/src/wasm` | Rebuild binary `wasm_inspector_bg.wasm` (butuh `wasm32-unknown-unknown` + `wasm-pack`) |
| **Rebuild WASM Mesh Kernel** | `npm run build:wasm:mesh` | Build `crates/wasm-mesh-kernel` ke `apps/web/src/wasm/mesh-kernel` (butuh `wasm32-unknown-unknown` + `wasm-pack`) |
