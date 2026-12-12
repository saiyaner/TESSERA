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
3. **Implementasi Backend & WASM Rust:** `"Gunakan skill rust-pro dan api-design-principles untuk membangun workspace Cargo (shared-protocol dengan tsify, wasm-inspector, sync-server Axum + Yrs, dan asset-worker)."`
4. **Konversi UI dari Stitch ke React:** `"Pakai skill stitch::react-components, tailwind-design-system, dan vercel-react-best-practices untuk mengonversi 16 layar Stitch TESSERA menjadi komponen React + TypeScript modular sesuai DESIGN.md."`