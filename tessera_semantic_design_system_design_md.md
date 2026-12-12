# TESSERA — Semantic Design System (`DESIGN.md`)
**Arah Estetika:** *Warm Tactile Graphite & Industrial Signal Studio*  
**Referensi Visual:** Plasticity 3D, Teenage Engineering, Raycast, Linear  
**Cakupan Perangkat:** Desktop Studio IDE (`1440×900`), Tablet Field Review (`1024×768`), Mobile Companion (`390×844`)

---

## 1. Filosofi Desain & Prinsip Anti-Template

Antarmuka **TESSERA** dirancang sebagai instrumen kerja studio 3D berpresisi tinggi yang menonjolkan model 3D di kanvas utama tanpa gangguan visual:
1. **Edge-to-Edge Flush Panes (Tanpa Kotak Bertumpuk):** Menghindari pola *card-inside-card* dengan sudut membulat besar. Panel kerja menempel rata dan dipisahkan oleh garis rambut tipis `1px` (*hairline dividers*).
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