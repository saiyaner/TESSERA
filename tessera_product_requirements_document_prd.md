# TESSERA — Product Requirements Document (PRD)
**Versi:** 3.1 (Aligned with Final Enterprise Architecture Blueprint)  
**Nama Produk:** TESSERA (*Enterprise 3D Production & Spatial Governance Studio*)  
**Target Stack:** Rust (`Axum`, `Tokio`, `SQLx`, `Yrs`), Rust WASM (`gltf`, `wasm-bindgen`, `tsify`), React 19 + TypeScript + React Three Fiber (`Three.js`), IndexedDB v2, PostgreSQL 16+ (23 Entitas, `FORCE RLS`), MinIO S3, Redis 7+, OpenTelemetry.

---

## 1. Visi Produk & Masalah yang Diselesaikan

### 1.1 Ringkasan Eksekutif
**TESSERA** adalah platform kolaborasi spasial *real-time*, manajemen versi aset 3D, dan tata kelola persetujuan produksi (*production governance*) berbasis web. Platform ini dirancang untuk studio gim, agensi kreatif, dan tim rekayasa produk agar dapat menginspeksi model `.glb`/`.gltf`, berkolaborasi secara simultan tanpa tabrakan mutasi, mengelola percabangan varian (*branching*), serta mengunci rilis produksi dengan jejak audit kriptografis yang tidak terbantahkan.

### 1.2 Masalah Utama (Pain Points)
1. **Iterasi Aset Manual & Fragmentasi Versi:** Tim bertukar file `.glb` puluhan megabita lewat aplikasi pesan tanpa riwayat versi terpusat atau referensi titik koordinat revisi yang akurat.
2. **Lolosnya Aset Berat ke Produksi:** Aset 3D melebihi batas anggaran poligon (`triangle_count`), *draw calls*, atau memori VRAM GPU baru terdeteksi terlambat di tahap integrasi akhir.
3. **Konflik Kolaborasi & Stale Overwrites:** Dua *technical artist* yang mengedit objek 3D yang sama secara bersamaan mengalami *rubber-banding* atau penimpaan data akibat paket jaringan yang terlambat (*network partition*).
4. **Ketidakpastian Audit & Persetujuan Rilis:** Tidak ada pembuktian matematis mengenai siapa yang menyetujui rilis tertentu, kondisi metrik aset saat disetujui, maupun perlindungan terhadap manipulasi log audit.

---

## 2. Persona Pengguna & Matriks Hak Akses (RBAC)

| Persona / Peran | Lingkup | Tujuan & Kewenangan Utama | Batasan Sistem |
| :--- | :--- | :--- | :--- |
| **Organization Owner / Admin** (`ORG_OWNER`, `ORG_ADMIN`) | Organisasi (`organizations`) | Mengelola *workspace*, alokasi kuota penyimpanan MinIO S3, keanggotaan organisasi, serta memverifikasi rantai hash audit dan jangkar WORM. | Wajib mengaktifkan **TOTP MFA**; tidak dapat mengubah atau menghapus catatan di `audit_logs`. |
| **Workspace Admin** (`ADMIN`) | Workspace (`workspaces`) | Mengatur batas anggaran teknis *scene* (`max_poly_budget`, `max_vram_mb`, `max_draw_calls`, `max_texture_res`), mengelola anggota *workspace*, dan menerbitkan *Bounded Budget Override* (maks. +25%). | Tidak dapat melakukan *bypass* umum terhadap syarat *Release Gate* lain (seperti isu `BLOCKER` terbuka). |
| **3D Technical Artist** (`TECH_ARTIST`) | Scene & Branch | Mengunggah versi aset `.glb`, meninjau laporan audit Rust WASM, memanipulasi *transform/material/lighting* dengan *node lock*, membuat cabang varian, dan menyelesaikan *3-Way Semantic Merge*. | Tidak dapat menyetujui rilis akhir kecuali memiliki flag `can_approve_release = TRUE`. |
| **Creative Director / Lead Reviewer** (`REVIEWER`) | Scene & Branch | Meninjau model 3D di *viewport* kolaboratif, menempelkan pin komentar spasial (`INFO`, `MINOR`, `BLOCKER`), serta menandatangani persetujuan rilis akhir. | Persetujuan rilis wajib menggunakan **TOTP MFA** dan otomatis ditolak jika salah satu dari 6 *Pre-Release Gates* gagal. |
| **External Client** (`GUEST` via `guest_share_links`) | Branch Tunggal | Mengakses pratinjau 3D *read-only* dengan *watermark* dinamis tanpa akun internal dan menambahkan pin komentar jika `allow_commenting = TRUE`. | Terbatas pada `expires_at` dan kuota `max_views` atomik; tidak memiliki akses ke *outliner*, *merge*, maupun metrik internal. |

---

## 3. Kebutuhan Fungsional (Functional Requirements)

### FR-01: Identity, Multi-Tenancy & Hardware-Backed MFA
* **FR-01.1:** Sistem wajib mengisolasi data pada hierarki `Organization → Workspace → Scene → Branch` menggunakan *Composite Foreign Keys* dan PostgreSQL `FORCE ROW LEVEL SECURITY` (`app.current_org_id`).
* **FR-01.2:** Autentikasi menggunakan kata sandi `Argon2id` + token JWT `EdDSA` (15 menit) dengan rotasi *HttpOnly Refresh Token*.
* **FR-01.3:** Aktivasi TOTP MFA (RFC 6238, terenkripsi `AES-256-GCM`) wajib ditegakkan bagi `ORG_OWNER`, `ORG_ADMIN`, dan peninjau dengan `can_approve_release = TRUE`.

### FR-02: Client-Side WASM Audit & Multipart S3 Asset Ingestion
* **FR-02.1:** Browser menjalankan modul **Rust WASM** di dalam **Web Worker** untuk membedah file `.glb` sebelum diunggah: memverifikasi *header* glTF 2.0, menghitung `triangle_count`, `vertex_count`, `draw_calls`, `max_texture_dimension`, estimasi heuristik VRAM, serta *full-object* `SHA-256`.
* **FR-02.2:** Unggahan biner dilakukan langsung ke MinIO S3 menggunakan *Presigned Multipart URLs* (ukuran *part* minimal 5 MB). Server memverifikasi ukuran aktual dan *streaming* `SHA-256` objek penuh di MinIO sebelum mencatat versi sumber *immutable* (`asset_versions`).
* **FR-02.3:** *Background Worker* Rust memproses artefak turunan ke tabel terpisah (`asset_artifacts`): kompresi geometri adaptif (**Meshopt** untuk aset dengan *skinning/morph targets*; **Draco** untuk geometri statis > 50.000 segitiga), transcoding tekstur **KTX2** (`UASTC` / `ETC1S`), generasi **LOD0–LOD2**, dan rendering *thumbnail*.
* **FR-02.4:** Kreatif *review* dapat dimulai segera setelah file mentah lulus `SERVER_VALIDATE` tanpa menunggu optimasi latar belakang selesai; *viewport* melakukan *hot-swap* otomatis saat artefak KTX2/Meshopt siap.

### FR-03: Real-Time Spatial Collaboration & Exact-Match Node Locking
* **FR-03.1:** Sinkronisasi intra-cabang menggunakan protokol biner WebSocket ber-*header* 32 byte yang memisahkan **Jalur Reliabel (`Yrs` CRDT + `branch_sequence`)** dari **Jalur Ephemeral (`CursorMovement` 30–60 Hz)**.
* **FR-03.2:** Manipulasi *gizmo* objek 3D dilindungi *Pessimistic Lease Lock* berdurasi 15 detik (`scene_node_locks`) dengan **Monotonically Increasing Fencing Token** dari sequence PostgreSQL.
* **FR-03.3:** Setiap mutasi pada *node* terkunci divalidasi secara transaksional (`SELECT ... FOR UPDATE`) dengan kecocokan eksak (`holder_user_id`, `holder_session_id`, `expires_at > NOW()`, dan `incoming_token == lock.fencing_token`). Token kedaluwarsa maupun token palsu yang lebih besar otomatis ditolak.

### FR-04: Scene Branching & 3-Way Semantic Branch Merge
* **FR-04.1:** Pengguna dapat membuat cabang baru (`scene_branches`) dari `parent_branch_id` dan merekam `base_snapshot_id` (*Common Ancestor*) serta `head_snapshot_id`.
* **FR-04.2:** Penggabungan lintas-cabang dieksekusi oleh **3-Way Semantic Merge Engine** (bukan penggabungan CRDT mentah) yang mendeteksi konflik properti (*Transform*, *Material*, *Lighting*, *Delete-Modify*, *Hierarchy DAG Cycle*, dan *Asset Version Drift*).
* **FR-04.3:** Komputasi *diff* dilakukan di luar transaksi database, diikuti transaksi pendek yang memverifikasi ulang bahwa `head_snapshot_id` cabang sumber dan tujuan belum berubah (`ERR_MERGE_HEAD_DRIFT`) sebelum melakukan *commit* atomik.

### FR-05: Offline Collaboration & Idempotent Delta Reconciliation
* **FR-05.1:** Klien menyimpan *local snapshot*, *state vector*, *ACK cursor*, dan antrean mutasi tertunda di **IndexedDB v2** dengan `client_op_id` (`UUIDv7`) dan `payload_hash` (`SHA-256`).
* **FR-05.2:** Saat rekoneksi, server memproses antrean secara idempoten, menolak *reuse* `client_op_id` dengan *payload* berbeda (`409 ERR_IDEMPOTENCY_PAYLOAD_MISMATCH`), dan menolak mutasi pada *node* yang *lock*-nya kedaluwarsa agar klien melakukan *selective rollback* hanya pada *node* terkait.

### FR-06: Spatial Annotations, 6-Gate Release Sign-Off & Immutable Audit
* **FR-06.1:** Peninjau menempelkan pin komentar 3D (`pos_xyz`, `norm_xyz`, *camera bookmark*, dan `severity`: `INFO`, `MINOR`, `BLOCKER`) pada versi aset tertentu.
* **FR-06.2:** Persetujuan rilis akhir mengevaluasi **6 Pre-Release Gates** secara atomik sebelum menjalankan **10-Step Atomic Finalization** yang mengunci cabang (`is_release_locked = TRUE`).
* **FR-06.3:** Seluruh peristiwa tata kelola dicatat ke `audit_logs` (*append-only*, partisi kuartalan) dengan rantai hash `SHA-256` per organisasi (`audit_chain_heads`) dan dijangkarkan secara berkala ke penyimpanan eksternal **S3 Object Lock (WORM)**.

---

## 4. Kebutuhan Non-Fungsional & Target SLO Desain

| Kategori | Metrik / Standar | Target Desain | Mekanisme Teknis |
| :--- | :--- | :--- | :--- |
| **Performa Klien** | Audit Pre-Flight WASM (GLB 50 MB) | `< 1.2 detik` | Eksekusi *zero-copy* di Web Worker terpisah dari UI *main thread*. |
| **Latensi Real-Time** | Siaran Kursor Ephemeral (p95) / CRDT Durable (p95) | `< 40 ms` / `< 80 ms` | *Framing* biner 32-byte, fan-out Redis Pub/Sub, dan *index* berurutan per cabang. |
| **Keandalan Worker** | Pemulihan *Worker Crash* | `< 55 detik` | *Lease* 45 detik + *heartbeat* 15 detik + *Job Reaper* + `worker_attempt_id` anti-*zombie*. |
| **Keamanan Data** | Isolasi Multi-Tenant & Integritas Audit | `0` kebocoran lintas-tenant | *Composite FKs*, `FORCE RLS`, pool `RESET ALL`, *hash chain* per organisasi + KMS WORM. |
| **Ketersediaan** | REST Governance API Uptime | `99.9%` bulanan | Replika *stateless* Rust `Axum` + PostgreSQL PITR + MinIO S3 Versioning. |

---

## 5. Kriteria Penerimaan Utama (Acceptance Criteria)
1. **AC-01 (Exact Fencing Token):** Operasi dengan *lock* hilang, kedaluwarsa, berbeda *session/user*, atau token `!= active` wajib ditolak.
2. **AC-02 (Audit Chain Continuity):** *Rollback* transaksi dan penyisipan konkuren tidak memutus `chain_sequence` organisasi; mutasi 1 karakter terdeteksi oleh verifikator Merkle/WORM.
3. **AC-03 (Tenant Isolation):** Kueri tanpa `SET LOCAL app.current_org_id` mengembalikan 0 baris pada seluruh 22 tabel ber-RLS.
4. **AC-04 (Worker Crash Recovery):** Proses *worker* yang dihentikan paksa (`SIGKILL`) dipulihkan oleh *Job Reaper*; *zombie worker* yang kembali terlambat ditolak saat mencoba *complete*.
5. **AC-05 (Release Gate Atomicity):** Persetujuan rilis gagal jika 1 dari 6 *Pre-Gates* tidak terpenuhi; keberhasilan mengunci cabang dan menulis audit dalam satu transaksi.
```

```markdown:TESSERA Semantic Design System (DESIGN.md):DESIGN.md
# TESSERA — Semantic Design System (`DESIGN.md`)
**Arah Estetika:** *Warm Tactile Graphite & Industrial Signal Studio*  
**Referensi Visual:** Plasticity 3D, Teenage Engineering, Raycast, Linear  
**Cakupan Perangkat:** Desktop Studio IDE (`1440×900`), Tablet Field Review (`1024×768`), Mobile Companion (`390×844`)

---

## 1. Filosofi Desain & Prinsip Anti-Template

Antarmuka **TESSERA** dirancang sebagai instrumen kerja studio 3D berpresisi tinggi yang menonjolkan model 3D di kanvas utama tanpa gangguan visual:
1. **Edge-to-Edge Flush Panes (Tanpa Kotak Bertumpuk):** Hindari pola *card-inside-card* dengan sudut membulat besar. Panel kerja menempel rata dan dipisahkan oleh garis rambut tipis `1px` (*hairline dividers*).
2. **Low-Glare Warm Graphite:** Menggunakan skala abu-abu grafit hangat (`#111113` – `#242429`) alih-alih biru-gelap dingin standar agar akurasi persepsi warna dan pencahayaan PBR pada objek 3D tetap netral.
3. **Single Signature Accent (`Signal Vermilion`):** Warna aksen utama hanya muncul pada tombol aksi primer, garis bawah tab aktif, dan pegangan *gizmo* terpilih.
4. **Restrained Telemetry:** Status sistem tidak menggunakan pil berwarna mencolok di setiap baris, melainkan titik indikator `6px` yang tenang dipadukan dengan tipografi monospasi `tabular-nums`.

---

## 2. Design Tokens (Warna, Tipografi, & Geometri)

### 2.1 Palet Warna Semantik
| Token | Nilai Hex | Peran Penggunaan |
| :--- | :--- | :--- |
| `--bg-canvas` | `#111113` | Latar belakang utama *3D Viewport* dan area kanvas dashboard. |
| `--bg-surface` | `#161619` | Panel samping (*Outliner*, *Inspector*, *Sidebar*), *Top Bar*, dan modal. |
| `--bg-elevated` | `#1E1E22` | Baris daftar aktif, *hover state*, dan *floating HUD toolbar* (`85%` opasitas + `backdrop-blur`). |
| `--border-hairline` | `#242429` | Garis pemisah struktural `1px` antar-panel, tabel, dan baris *key-value*. |
| `--border-strong` | `#323238` | Batas input fokus, *dropzone* unggahan, dan bingkai modal. |
| `--text-primary` | `#EDEDEC` | Teks utama (*Bone Ink*) dengan kontras tinggi namun lembut di mata. |
| `--text-secondary` | `#9898A0` | Label deskriptif, keterangan jalur *breadcrumb*, dan catatan komentar. |
| `--text-muted` | `#5C5C64` | Metadata sekunder, *placeholder*, dan label sumbu non-aktif. |
| `--accent-primary` | `#F2542D` | **Signal Vermilion** — CTA utama, indikator tab aktif, dan tombol *Drop Pin*. |
| `--accent-hover` | `#D9431F` | Keadaan *hover* pada tombol primer. |
| `--status-sage` | `#34D399` | Titik status `VALIDATED`, `PASSED`, `APPROVED`, dan `WORM Verified`. |
| `--status-ochre` | `#FBBF24` | Titik status `BUDGET_WARNING`, `BOUNDED_OVERRIDE`, dan `Offline Queued`. |
| `--status-crimson` | `#F87171` | Titik status `BLOCKER`, `DEAD_LETTER`, `REVOKED`, dan `Stale Token Rejected`. |
| `--collab-cyan` | `#22D3EE` | Indikator kursor 3D dan *node lock* kolaborator aktif. |

### 2.2 Tipografi & Skala
* **UI & Headings:** `Geist Sans`, `Inter`, `-apple-system`, `sans-serif`
  * Page Title: `18px` / `SemiBold (600)` / `tracking: -0.02em`
  * Section Header: `13px` / `Medium (500)` / `tracking: -0.01em`
  * Body & Controls: `13px` / `Regular (400)` / `line-height: 1.45`
  * Micro Label: `11px` / `Medium (500)` / `tracking: 0.02em`
* **Technical Telemetry:** `Geist Mono`, `JetBrains Mono`, `monospace` (`font-variant-numeric: tabular-nums`)
  * Digunakan khusus untuk: jumlah segitiga (`118,400 / 150,000`), estimasi VRAM (`94.2 MB`), nomor *fencing token* (`#42`), nomor urut rantai (`Seq #892`), dan hash `SHA-256` (`8f94e2...c91a`).

### 2.3 Geometri, Radius, & Spasi
* **Border Radius:** `4px` untuk tombol, input, baris daftar, dan *badge*; `6px` untuk modal dan *floating viewport HUD*; `9999px` hanya untuk titik status `6px` dan avatar pengguna.
* **Grid & Density:** Basis kelipatan `4px` (`4, 8, 12, 16, 24, 32px`). Tinggi baris tabel dan item *outliner* kompak (`32px–36px`) di Desktop, dan minimal `44px` *hit target* pada Tablet dan Mobile.

---

## 3. Arsitektur Komponen UI Inti

1. **Top Command Bar (`42px`):**
   * Kiri: Logo geometris **TESSERA**, *breadcrumb* `Org / Workspace / Scene`, pemilih cabang (`main` dengan ikon gembok jika `is_release_locked`), dan titik status *review* (`WIP`, `QA_GATE`, `CLIENT_REVIEW`, `APPROVED`).
   * Tengah: Indikator sinkronisasi (`Synced • #1,428` atau peringatan `Offline • 3 Ops Queued` / `1 Stale Rollback`).
   * Kanan: Tumpukan avatar kolaborator aktif, tombol *ghost* `Share`, dan tombol primer `Release Gate (5/6)`.
2. **Scene Outliner & Lock Indicator (`248px` Desktop):**
   * Pohon hierarki *scene graph* dengan indentasi `12px` per level.
   * Jika sebuah *node* dikunci oleh kolaborator lain (`scene_node_locks`), tampilkan label *inline* ringkas berwarna kolaborator berisi nama dan nomor *fencing token* aktif (contoh: `Raka • #42`) tanpa menutupi nama *node*.
3. **Floating Viewport HUD (`40px` tinggi, melayang di bawah kanvas):**
   * Kontrol *Camera Mode* (`Orbit` / `Fly`), *Shading* (`Lit PBR` / `Wireframe` / `Normals` / `LOD0–2`), *Measure*, dan tombol aksi `Drop Pin` (`#F2542D`).
4. **Hairline Key-Value Telemetry List (Panel Inspektor `320px`):**
   * Daftar metrik tanpa kotak kartu: label di kiri (`#9898A0`), angka monospasi di kanan (`#EDEDEC`), dipisahkan garis `1px` (`#242429`), dengan garis progres tipis `2px` di bawah metrik anggaran.
5. **Spatial Annotation Pin & Thread:**
   * Pin 3D bernomor (`01`, `02`) yang menempel pada koordinat permukaan *mesh*. Mengklik pin akan menganimasikan kamera ke *camera bookmark* (`cam_pos_xyz` → `cam_target_xyz`) dan membuka utas diskusi revisi.

---

## 4. Peta Layar Lengkap (16 Halaman Responsif)

| No | Nama Layar | Viewport Target | Fungsi & Komponen Utama |
| :--- | :--- | :--- | :--- |
| **01** | **Tactile Design System** | Spec Sheet | Token warna grafit, skala tipografi, tombol `4px`, baris *hairline*, dan titik status `6px`. |
| **02** | **Desktop 3D Studio IDE** | `1440×900` | *Top bar* `42px`, *Left Outliner* `248px`, *3D Viewport* penuh + *Floating HUD*, *Right Inspector* `320px`. |
| **03** | **Tablet Field Review** | `1024×768` | *Viewport* layar penuh dengan *slide-over glass inspector drawer* (`300px`) dan *dock* sentuh bawah. |
| **04** | **Mobile Studio Companion** | `390×844` | *Viewport* 56% atas dengan FAB `+` pin komentar + *Draggable Bottom Sheet* 44% bawah (`Pins`, `Budget`, `Release`). |
| **05** | **3-Way Semantic Branch Merge** | `1440×900` & `390×844` | Perbandingan *split viewport* (`main` vs cabang sumber) + tabel resolusi konflik per properti (`OURS` / `THEIRS` / `CUSTOM`). |
| **06** | **Auth, TOTP MFA & Tenant Switcher** | `1440×900` & `390×844` | Layar belah *wireframe* arsitektural + form login, input 6-digit TOTP MFA, dan pemilih organisasi beserta kuota S3. |
| **07** | **Workspace & 3D Scene Catalog** | `1440×900`, `1024×768`, `390×844` | *Sidebar* navigasi, meter kuota MinIO S3, filter siklus *review*, dan grid katalog *scene* 3D. |
| **08** | **Team RBAC & Guest Share Links** | `1440×900` & `390×844` | Tabel peran anggota *workspace* (`can_approve_release` *toggle*) & manajemen tautan tamu (`view_count/max_views`, `Revoke`). |
| **09** | **Organization & New Scene Wizard** | `1440×900` & `390×844` | Alur 2 langkah pembuatan *workspace* dan penetapan 4 batas anggaran teknis (*Technical Budget Gate*). |
| **10** | **Asset Upload & WASM Pre-Flight** | `1440×900` & `390×844` | *Dropzone* `.glb`, progres *chunked multipart* S3, dan laporan audit Rust WASM lokal sebelum *commit* versi. |
| **11** | **Branch Lineage & Snapshot Time-Travel** | `1440×900` & `1024×768` | Graf cabang bergaya Git (`main`, *merged*, *open*), *timeline scrubber* historis `crdt_snapshots`, dan tombol *fork*. |
| **12** | **External Guest Review Presentation** | `1440×900` & `390×844` | Mode klien *read-only* bebas gangguan dengan *watermark* diagonal berulang (`8%` opasitas) dan *camera presets*. |
| **13** | **6-Gate Release Sign-Off & Override** | `1440×900` & `390×844` | Daftar 6 prasyarat rilis, panel *Bounded Admin Override* (+25% maks.), dan input MFA untuk *10-Step Atomic Lock*. |
| **14** | **Worker Lease & Derived Artifacts Console** | `1440×900` & `390×844` | Perbandingan versi sumber *immutable* vs artefak turunan (`Meshopt`, `KTX2`, `LOD`) serta pemantau *lease/heartbeat worker*. |
| **15** | **Immutable Audit Ledger & WORM Verifier** | `1440×900` & `390×844` | Eksplorasi rantai hash `SHA-256` per organisasi, *diff* JSON `before_state` vs `after_state`, dan verifikasi jangkar WORM. |
| **16** | **Security MFA & Offline Sync Inspector** | `1440×900` & `390×844` | Pendaftaran TOTP MFA, pencabutan sesi aktif, dan inspektor antrean lokal **IndexedDB v2** (*pending* & *rolled-back ops*). |
```

```markdown:TESSERA System & Engineering Workflows (WORKFLOW.md):WORKFLOW.md
# TESSERA — System & Engineering Workflows (`WORKFLOW.md`)
**Referensi Arsitektur:** TESSERA v3.1 (Modular Monolith Rust `Axum` + Lease-Monitored Workers + Browser WASM/R3F)

Dokumen ini mendefinisikan alur kerja teknis *end-to-end* di seluruh subsistem **TESSERA v3.1** sebagai acuan implementasi kode dan pengujian integrasi.

---

## 1. Alur Asset Ingestion & Asynchronous Processing Pipeline

### 1.1 Fase Client-Side Pre-Flight & Multipart Upload
1. **Drop & Web Worker Parsing:** Pengguna menjatuhkan file `.glb`. *Main thread* mengirimkan `ArrayBuffer` ke **Web Worker** yang menjalankan modul **Rust WASM**.
2. **Audit Lokal & Hashing:** Modul WASM memverifikasi *magic bytes* glTF 2.0, menghitung `triangle_count`, `vertex_count`, `draw_calls`, `max_texture_dimension`, estimasi heuristik VRAM, serta hash `SHA-256` file penuh.
3. **Inisiasi Sesi Unggah:** Klien memanggil `POST /api/v1/branches/{branch_id}/uploads/initiate`. Server memeriksa kuota organisasi, menyimpan baris pada `asset_upload_sessions` (TTL 1 jam), membuka *multipart upload* di MinIO S3, dan mengembalikan daftar *Presigned PUT URLs* (ukuran *part* minimal 5 MB).
4. **Streaming Verification & Commit Versi:** Setelah browser selesai mengunggah seluruh *parts*, klien memanggil `POST /api/v1/uploads/{session_id}/complete`. Server menyelesaikan *multipart* di MinIO, melakukan *streaming* pembacaan objek untuk memverifikasi `actual_size_bytes` dan *full-object* `SHA-256`, lalu dalam satu transaksi PostgreSQL:
   * Menyisipkan baris *immutable* pada `asset_versions` (`validation_status = 'PENDING'`, `budget_status = 'PENDING'`).
   * Menjadwalkan tugas pada `asset_processing_jobs` (`SERVER_VALIDATE`, `GEOMETRY_COMPRESS`, `KTX2_TRANSCODE`, `LOD_GENERATE`, `THUMBNAIL_RENDER`).
   * Menyisipkan peristiwa ke `outbox_events`.

### 1.2 Fase Background Worker Lease, Crash Recovery, & Hot-Swap
1. **Atomic Job Claim (`SKIP LOCKED`):** *Worker* Rust mengklaim satu tugas siap jalan menggunakan `FOR UPDATE SKIP LOCKED`, menaikkan `attempt_count`, menerbitkan `worker_attempt_id` (UUID baru), dan menyetel `lease_expires_at = NOW() + 45 detik`.
2. **Heartbeat & Kompresi Adaptif:** Setiap 15 detik selama pemrosesan, *worker* memperpanjang `lease_expires_at` selama `worker_attempt_id` masih cocok. *Worker* memilih **Meshopt** apabila `has_skinning = TRUE` atau `has_morph_targets = TRUE`, atau **Draco** untuk geometri statis > 50.000 segitiga, serta melakukan *transcoding* tekstur ke **KTX2**.
3. **Crash Recovery (Job Reaper) & Anti-Zombie:** Jika *worker* mengalami *crash* atau *OOM kill*, *Job Reaper* memindai tugas `RUNNING` dengan `lease_expires_at <= NOW()`, mengembalikannya ke status `QUEUED` dengan *exponential backoff + jitter* (atau `DEAD_LETTER` setelah 3 kali gagal). Jika *zombie worker* lama kembali terlambat, pembaruan statusnya ditolak (`0 rows updated`) karena `worker_attempt_id` sudah diganti.
4. **Fallback & Hot-Swap:** File mentah tervalidasi (`raw_storage_key`) selalu dipertahankan sebagai *fallback* sehingga peninjauan kreatif dapat langsung berjalan. Setelah `asset_artifacts` selesai diverifikasi `SHA-256`, peristiwa `AssetProcessingCompleted` dikirim via WebSocket agar *viewport* klien memuat artefak teroptimasi tanpa memuat ulang halaman.

---

## 2. Alur Kolaborasi Real-Time & Exact-Match Distributed Node Locking

### 2.1 Protokol Biner WebSocket 32-Byte
Setiap bingkai WebSocket diawali *header* tetap 32 byte:
`[magic: 0x5453] | [ver: 1] | [flags: RELIABLE/EPHEMERAL/ACK_REQ] | [msg_type: u16] | [payload_len: u32] | [msg_id: u64] | [corr_id: u64] | [branch_seq: u64]`
* **Jalur Ephemeral (`CursorMovement` — 30–60 Hz):** Dikirim *best-effort* tanpa penyimpanan database dan disaring berdasarkan *spatial frustum interest*.
* **Jalur Durable (`CrdtUpdate`):** Divalidasi terhadap `is_release_locked = FALSE` dan `client_op_id` + `payload_hash`, diberi nomor urut kontigu `branch_sequence` di `crdt_update_log`, diterapkan ke `Yrs::Doc` server, di-ACK ke pengirim, lalu disiarkan ke ruangan.

### 2.2 Siklus Hidup Lease Lock & Validasi Fencing Token
1. **Acquire (`AcquireNodeLock`):** Klien mengirimkan `acquire_request_id` (UUID). Jika sesi dan `acquire_request_id` yang sama sudah memegang *lock* aktif, server mengembalikan token yang sama secara idempoten. Jika kosong atau sudah kedaluwarsa (`expires_at <= NOW()`), PostgreSQL mengeksekusi *atomic UPSERT* yang mengambil nomor baru dari `nextval('node_lock_fencing_seq')` dengan TTL 15 detik.
2. **Renew & Release:** Klien mengirimkan `RenewNodeLock` setiap 5 detik selama pengguna menahan *gizmo*, atau `ReleaseNodeLock` saat dilepas. *Lock Reaper* membersihkan *lock* kedaluwarsa setiap 3 detik dan menyiarkan `NodeLockExpired`.
3. **Exact-Match Validation (`ValidateNodeOperation`):** Dalam transaksi penyimpanan mutasi CRDT, server mengunci baris `scene_node_locks` (`SELECT ... FOR UPDATE`) secara terurut leksikografis (mencegah *deadlock* batch multi-node) dan mewajibkan **kelima kondisi** terpenuhi:
   * Baris *lock* ditemukan (`lock.is_some()`).
   * Belum kedaluwarsa (`lock.expires_at > tx_now`).
   * Pemilik cocok (`lock.holder_user_id == actor_id`).
   * Sesi cocok (`lock.holder_session_id == session_id`).
   * Token sama persis (`incoming_token == lock.fencing_token` — menolak token lama maupun token palsu yang lebih besar).

---

## 3. Alur 3-Way Semantic Branch Merge

1. **Inisiasi Merge Request:** *Technical Artist* mengajukan penggabungan dari `source_branch_id` ke `target_branch_id` dengan mencatat `common_ancestor_snapshot_id`, `source_snapshot_id`, dan `target_snapshot_id`.
2. **Off-Transaction Semantic Diff:** Mesin *merge* Rust mendekode ketiga *snapshot* `Yrs` di luar transaksi database menjadi pohon semantik kanonik, lalu membandingkan setiap properti (*Transform*, *Material*, *Lighting*, *Hierarchy Parent*, *Deleted Node*, dan *Active Asset Version*).
3. **Deteksi & Resolusi Konflik:** Jika ditemukan tabrakan perubahan dari *Common Ancestor* (atau potensi siklus graf DAG / penghapusan *node* yang dimodifikasi cabang lain), status berubah menjadi `CONFLICT_DETECTED`. *Technical Artist* memilih resolusi (`OURS`, `THEIRS`, atau `CUSTOM`) melalui tampilan perbandingan *split viewport*.
4. **Optimistic Atomic Commit:** Saat eksekusi *merge*, server membuka transaksi pendek, mengunci baris cabang sumber dan tujuan (`FOR UPDATE`), dan memverifikasi bahwa `head_snapshot_id` kedua cabang masih identik dengan *snapshot* saat evaluasi. Jika berubah, transaksi dibatalkan (`409 ERR_MERGE_HEAD_DRIFT`); jika cocok, *snapshot* baru (`POST_MERGE`) disimpan, `target_branch.head_snapshot_id` diperbarui, dan log audit dicatat.

---

## 4. Alur Offline Synchronization & Selective Rollback

1. **Mode Offline (IndexedDB v2):** Saat koneksi WebSocket terputus, klien menyimpan *delta* mutasi lokal ke `pending_operations_queue` beserta `client_op_id` (`UUIDv7`), `payload_hash` (`SHA-256`), dan `last_known_fencing_token`.
2. **Handshake & Catch-Up:** Saat koneksi pulih, klien mengirim `local_state_vector` dan `last_acked_branch_sequence`. Server mengirimkan terlebih dahulu seluruh *delta* kolaborator lain yang tertinggal.
3. **Idempotent Flush & Selective Rollback:** Klien mengirim antrean operasi tertunda. Server mengabaikan duplikat yang identik (`client_op_id` + `payload_hash` sama), menolak *reuse* ID dengan *payload* berbeda (`409`), dan menolak mutasi pada *node* yang *lock*-nya telah kedaluwarsa atau diambil alih editor lain (`ERR_STALE_FENCING_TOKEN`). Klien menghapus operasi yang sukses dari IndexedDB dan melakukan *rollback* selektif hanya pada *node* yang ditolak.

---

## 5. Alur Tata Kelola Rilis (6 Pre-Release Gates + 10-Step Finalization) & Audit Chain

1. **Evaluasi 6 Pre-Release Gates:** Sebelum persetujuan rilis dapat ditandatangani, server memverifikasi:
   * **(1)** `validation_status = 'VALIDATED'` pada versi aset aktif.
   * **(2)** `processing_status = 'COMPLETED'` dengan artefak turunan terverifikasi di `asset_artifacts`.
   * **(3)** `budget_status = 'PASSED'` (atau *Bounded Admin Override* maksimal +25% dengan alasan tertulis).
   * **(4)** `0` pin komentar berstatus `OPEN` atau `IN_PROGRESS` dengan tingkat keparahan `BLOCKER`.
   * **(5)** Peninjau memiliki `can_approve_release = TRUE` dan sesi **TOTP MFA** terverifikasi.
   * **(6)** `0` *Merge Request* terbuka (`OPEN` / `CONFLICT_DETECTED` / `READY_TO_MERGE`) yang menargetkan cabang tersebut.
2. **10-Step Atomic Release Finalization:** Dalam satu transaksi PostgreSQL, server mengunci baris cabang (`FOR UPDATE`), memverifikasi ulang keenam syarat dan `head_snapshot_id`, menyisipkan rekaman `release_approvals` beserta `gate_snapshot`, mengubah `review_status = 'APPROVED'`, menyetel `is_release_locked = TRUE` (mengunci mutasi di seluruh 8 jalur sistem), menyimpan *snapshot* `RELEASE_LOCK`, menulis catatan ke `audit_logs`, dan menerbitkan `outbox_events`.
3. **Per-Organization Cryptographic Audit Chain & WORM:** Trigger `fn_audit_log_hash_chain()` mengunci baris organisasi pada `audit_chain_heads` (`FOR UPDATE`), menaikkan `chain_sequence` secara kontigu tanpa celah, dan menghitung `SHA-256` dari serialisasi JSON kanonik 15 atribut audit. Setiap 500 peristiwa (atau 15 menit), *Auditor Worker* menandatangani *Merkle Root* blok dengan kunci KMS dan mengarsipkannya ke **S3 Object Lock (WORM)** eksternal.

---

## 6. Panduan Eksekusi Lanjutan dengan Antigravity Skills

Gunakan kombinasi *skills* yang sudah terpasang di Antigravity untuk mengeksekusi dokumen ini menjadi kode produksi secara bertahap:
1. **Inisialisasi Rencana Kerja:** `"Gunakan skill writing-plans dan planning-and-task-breakdown berdasarkan PRD.md, DESIGN.md, dan WORKFLOW.md untuk memecah implementasi TESSERA v3.1 menjadi milestone terurut."`
2. **Setup Database & Migrasi:** `"Pakai skill postgresql dan database-migration untuk menyusun skrip migrasi SQLx 23 entitas, Composite Foreign Keys, FORCE RLS, dan trigger audit_chain_heads."`
3. **Implementasi Backend & WASM Rust:** `"Gunakan skill rust-pro dan api-design-principles untuk membangun workspace Cargo (shared-protocol dengan tsify, wasm-inspector, sync-server Axum + Yrs, dan asset-worker)."`.
4. **Konversi UI dari Stitch ke React:** `"Pakai skill stitch::react-components, tailwind-design-system, dan vercel-react-best-practices untuk mengonversi 16 layar Stitch TESSERA menjadi komponen React + TypeScript modular sesuai DESIGN.md."`
```

---

Ketiga dokumen Markdown (**`PRD.md`**, **`DESIGN.md`**, dan **`WORKFLOW.md`**) sudah siap kamu simpan ke folder root proyekmu (`docs/` atau root repository) sebagai acuan tunggal untuk mulai masuk ke tahap implementasi kode.