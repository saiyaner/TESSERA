//! Wave 9 non-DB performance benchmarks for multipart upload validation,
//! streaming SHA-256 verification, and concurrent 50-room WebSocket fan-out.
//!
//! Zero database / Redis / S3 access: every test runs fully in-process with
//! deterministic synthetic data and bounded memory footprints.

use sha2::{Digest, Sha256};
use shared_protocol::rest::CompletedPartEtag;
use shared_protocol::ws::{
    decode_frame, encode_frame, frame_flags, WsFrame, WsMessageType, MAX_FRAME_BYTES,
};
use std::time::{Duration, Instant};
use sync_server::uploads::{
    compute_total_parts, normalize_part_etag, sanitize_upload_filename, validate_completed_parts,
    validate_expected_sha256, MAX_FILENAME_CHARS, MAX_UPLOAD_PARTS, MIN_PART_SIZE_BYTES,
};
use tokio::sync::broadcast;

// =============================================================================
// Shared benchmark helpers
// =============================================================================

fn percentile(sorted: &[Duration], percent: usize) -> Duration {
    assert!(
        !sorted.is_empty(),
        "percentile requires at least one sample"
    );
    assert!(percent <= 100, "percent must be within 0..=100");
    let idx = ((sorted.len() - 1) * percent) / 100;
    sorted[idx]
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

fn throughput_mib_per_sec(bytes: usize, duration: Duration) -> f64 {
    let mib = bytes as f64 / (1024.0 * 1024.0);
    mib / duration.as_secs_f64().max(1e-9)
}

/// Deterministic byte stream: a 64 KiB seed repeated/truncated to `total_bytes`.
fn build_pattern_bytes(total_bytes: usize) -> Vec<u8> {
    const SEED_BYTES: usize = 64 * 1024;
    let mut seed = vec![0u8; SEED_BYTES];
    for (i, byte) in seed.iter_mut().enumerate() {
        *byte = u8::try_from((i * 31 + 17) % 251).expect("value mod 251 fits in u8");
    }
    let mut out = Vec::with_capacity(total_bytes);
    while out.len() < total_bytes {
        let remaining = total_bytes - out.len();
        let take = remaining.min(seed.len());
        out.extend_from_slice(&seed[..take]);
    }
    out
}

/// Streams `stream` in zero-copy `chunk_size` slices through `Sha256`, returning
/// `(sha256_hex, total_bytes, max_chunk_len)` so tests can assert bounded memory.
fn hash_chunks(stream: &[u8], chunk_size: usize) -> (String, usize, usize) {
    assert!(chunk_size > 0, "chunk_size must be positive");
    let mut hasher = Sha256::new();
    let mut total_bytes = 0usize;
    let mut max_chunk_len = 0usize;
    for chunk in stream.chunks(chunk_size) {
        max_chunk_len = max_chunk_len.max(chunk.len());
        total_bytes += chunk.len();
        hasher.update(chunk);
    }
    (hex::encode(hasher.finalize()), total_bytes, max_chunk_len)
}

/// Mirrors the bounded S3 streaming verification: aborts as soon as accumulated
/// bytes exceed `max_allowed_bytes` without buffering the whole object.
fn verify_streamed_sha256_bounded(
    stream: &[u8],
    chunk_size: usize,
    max_allowed_bytes: u64,
) -> Result<(String, u64), &'static str> {
    assert!(chunk_size > 0, "chunk_size must be positive");
    let mut hasher = Sha256::new();
    let mut total_bytes = 0u64;
    for chunk in stream.chunks(chunk_size) {
        let next_total = total_bytes.saturating_add(chunk.len() as u64);
        if next_total > max_allowed_bytes {
            return Err("ERR_UPLOAD_SIZE_EXCEEDED");
        }
        total_bytes = next_total;
        hasher.update(chunk);
    }
    Ok((hex::encode(hasher.finalize()), total_bytes))
}

// =============================================================================
// 1. Streaming SHA-256 hashing & chunked verification
// =============================================================================

const HASH_STREAM_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const HASH_STREAM_CHUNK_BYTES: usize = 64 * 1024;
/// SHA-256 of `build_pattern_bytes(16 * 1024 * 1024)`, precomputed independently.
const EXPECTED_16MIB_SHA256: &str =
    "551199406e5959ce184331ac5ddc3d9f8abc6517d8c36aa3276055faf5b71bc3";

#[test]
fn streaming_sha256_throughput_and_bounded_chunk_verification() {
    let stream = build_pattern_bytes(HASH_STREAM_TOTAL_BYTES);

    // 16 MiB single streaming pass; slices are zero-copy so peak RAM stays O(chunk).
    let started = Instant::now();
    let (digest, total_bytes, max_chunk_len) = hash_chunks(&stream, HASH_STREAM_CHUNK_BYTES);
    let elapsed = started.elapsed();

    assert_eq!(digest, EXPECTED_16MIB_SHA256);
    assert_eq!(total_bytes, HASH_STREAM_TOTAL_BYTES);
    assert_eq!(max_chunk_len, HASH_STREAM_CHUNK_BYTES);

    let mib_per_sec = throughput_mib_per_sec(total_bytes, elapsed);
    let elapsed_ms = millis(elapsed);
    println!(
        "streaming sha256 16 MiB (64 KiB chunks): elapsed={elapsed_ms:.2}ms throughput={mib_per_sec:.2} MiB/s"
    );
    assert!(
        elapsed < Duration::from_secs(4),
        "16 MiB streaming SHA-256 exceeded 4s debug budget: {elapsed:?}"
    );
    assert!(
        mib_per_sec > 4.0,
        "streaming SHA-256 throughput unexpectedly low: {mib_per_sec:.2} MiB/s"
    );

    // Chunk-boundary equivalence on a non-power-of-two buffer and odd chunk sizes.
    let awkward_len = 512 * 1024 + 137;
    let awkward = build_pattern_bytes(awkward_len);
    let expected_awkward = hex::encode(Sha256::digest(&awkward));
    let (digest_odd, total_odd, max_odd_chunk) = hash_chunks(&awkward, 7_919);
    assert_eq!(digest_odd, expected_awkward);
    assert_eq!(total_odd, awkward_len);
    assert!(max_odd_chunk <= 7_919);
    let (digest_64k, _, _) = hash_chunks(&awkward, 65_536);
    assert_eq!(digest_64k, expected_awkward);

    let tiny = build_pattern_bytes(1_024);
    let expected_tiny = hex::encode(Sha256::digest(&tiny));
    let (digest_bytewise, total_bytewise, max_bytewise) = hash_chunks(&tiny, 1);
    assert_eq!(digest_bytewise, expected_tiny);
    assert_eq!(total_bytewise, 1_024);
    assert_eq!(max_bytewise, 1);

    // Bounded streaming verification rejects an over-limit stream after the cutoff.
    let max_allowed_bytes = 1024 * 1024u64;
    let exact = build_pattern_bytes(1024 * 1024);
    let (exact_digest, exact_total) =
        verify_streamed_sha256_bounded(&exact, HASH_STREAM_CHUNK_BYTES, max_allowed_bytes)
            .expect("exact-size stream must be accepted");
    assert_eq!(exact_total, max_allowed_bytes);
    assert_eq!(exact_digest.len(), 64);

    let mut oversized = exact;
    oversized.push(0);
    let err =
        verify_streamed_sha256_bounded(&oversized, HASH_STREAM_CHUNK_BYTES, max_allowed_bytes)
            .expect_err("one byte over max_allowed_bytes must abort");
    assert_eq!(err, "ERR_UPLOAD_SIZE_EXCEEDED");
}

// =============================================================================
// 2. Multipart validation on a full 10,000-part manifest
// =============================================================================

fn build_completed_parts(count: usize) -> Vec<CompletedPartEtag> {
    (1..=count)
        .map(|n| {
            let part_number = u32::try_from(n).expect("part number fits u32");
            CompletedPartEtag {
                part_number,
                etag: format!("{n:032x}"),
            }
        })
        .collect()
}

#[test]
fn validate_completed_parts_10k_manifest_p50_p95_and_rejection_guards() {
    let max_parts = u32::try_from(MAX_UPLOAD_PARTS).expect("MAX_UPLOAD_PARTS fits u32");
    let max_parts_usize = usize::try_from(MAX_UPLOAD_PARTS).expect("MAX_UPLOAD_PARTS fits usize");
    let manifest = build_completed_parts(max_parts_usize);
    assert_eq!(manifest.len(), 10_000);
    assert_eq!(max_parts, 10_000);
    validate_completed_parts(&manifest, max_parts).expect("10,000-part manifest must validate");

    const SAMPLES: usize = 25;
    let mut durations = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let started = Instant::now();
        validate_completed_parts(&manifest, max_parts).expect("10,000-part manifest must validate");
        durations.push(started.elapsed());
    }
    durations.sort();
    let p50 = percentile(&durations, 50);
    let p95 = percentile(&durations, 95);
    let p50_ms = millis(p50);
    let p95_ms = millis(p95);
    println!("validate_completed_parts(10,000 parts): p50={p50_ms:.3}ms p95={p95_ms:.3}ms");
    assert!(
        p95 < Duration::from_millis(500),
        "10,000-part validation p95 exceeded budget: {p95:?}"
    );

    // 10,001 parts must be rejected both by the S3 cap and by exact-count matching.
    let over_manifest = build_completed_parts(max_parts_usize + 1);
    let over_total = max_parts + 1;
    let started = Instant::now();
    assert!(
        validate_completed_parts(&over_manifest, over_total).is_err(),
        "10,001 parts must be rejected by the S3 part-count cap"
    );
    assert!(
        validate_completed_parts(&over_manifest, max_parts).is_err(),
        "10,001 submitted parts must not satisfy a 10,000-part session"
    );
    let reject_over = started.elapsed();
    let five_mib = u64::from(MIN_PART_SIZE_BYTES);
    assert!(
        compute_total_parts(five_mib * (MAX_UPLOAD_PARTS + 1), MIN_PART_SIZE_BYTES).is_err(),
        "10,001 computed parts must be rejected"
    );
    assert_eq!(
        compute_total_parts(five_mib * MAX_UPLOAD_PARTS, MIN_PART_SIZE_BYTES)
            .expect("10,000 parts is the inclusive S3 limit"),
        max_parts
    );

    // Duplicate part_number rejection.
    let mut duplicate = manifest.clone();
    let duplicated_number = duplicate[4_999].part_number;
    duplicate[5_000].part_number = duplicated_number;
    let started = Instant::now();
    assert!(
        validate_completed_parts(&duplicate, max_parts).is_err(),
        "duplicate part_number must be rejected"
    );
    let reject_duplicate = started.elapsed();

    // Invalid ETag and XML-injection ETag rejection.
    let mut bad_etag = manifest.clone();
    bad_etag[123].etag = "not-a-valid-etag".into();
    let started = Instant::now();
    assert!(
        validate_completed_parts(&bad_etag, max_parts).is_err(),
        "malformed ETag must be rejected"
    );
    let reject_bad_etag = started.elapsed();

    let mut xml_etag = manifest.clone();
    let fake_etag = "a".repeat(32);
    xml_etag[777].etag = format!("{fake_etag}</ETag><Injected>");
    assert!(
        validate_completed_parts(&xml_etag, max_parts).is_err(),
        "XML-injection ETag must be rejected"
    );

    // Out-of-range part_number rejection.
    let mut out_of_range = manifest.clone();
    out_of_range[9_999].part_number = max_parts + 1;
    assert!(
        validate_completed_parts(&out_of_range, max_parts).is_err(),
        "part_number above total_parts must be rejected"
    );

    let reject_over_ms = millis(reject_over);
    let reject_duplicate_ms = millis(reject_duplicate);
    let reject_bad_etag_ms = millis(reject_bad_etag);
    println!(
        "rejection latencies: over_10001={reject_over_ms:.3}ms duplicate={reject_duplicate_ms:.3}ms invalid_etag={reject_bad_etag_ms:.3}ms"
    );
    assert!(reject_over < Duration::from_millis(500));
    assert!(reject_duplicate < Duration::from_millis(500));
    assert!(reject_bad_etag < Duration::from_millis(500));
}

#[test]
fn upload_validation_helpers_throughput_and_rejection_matrix() {
    let sha_hex = "A1".repeat(32);
    assert!(validate_expected_sha256(&sha_hex).is_ok());
    assert!(validate_expected_sha256(&"a".repeat(63)).is_err());
    assert!(validate_expected_sha256(&"a".repeat(65)).is_err());
    assert!(validate_expected_sha256(&format!("{}g", "a".repeat(63))).is_err());
    assert!(validate_expected_sha256("").is_err());

    assert_eq!(
        sanitize_upload_filename("model final (v2).glb").expect("typical filename accepted"),
        "model_final__v2_.glb"
    );
    assert!(sanitize_upload_filename("").is_err());
    assert!(sanitize_upload_filename("   ").is_err());
    assert!(sanitize_upload_filename(".").is_err());
    assert!(sanitize_upload_filename("..").is_err());
    assert!(sanitize_upload_filename("../escape.glb").is_err());
    assert!(sanitize_upload_filename("dir\\escape.glb").is_err());
    assert!(sanitize_upload_filename("null\0byte.glb").is_err());
    assert!(sanitize_upload_filename(&"a".repeat(MAX_FILENAME_CHARS)).is_ok());
    assert!(sanitize_upload_filename(&"a".repeat(MAX_FILENAME_CHARS + 1)).is_err());

    let lower_etag = "0123456789abcdef0123456789abcdef";
    assert_eq!(
        normalize_part_etag(lower_etag).expect("lowercase ETag accepted"),
        lower_etag
    );
    let quoted_upper = format!("\"{}\"", lower_etag.to_ascii_uppercase());
    assert_eq!(
        normalize_part_etag(&quoted_upper).expect("quoted uppercase ETag normalized"),
        lower_etag
    );
    assert!(normalize_part_etag("").is_err());
    assert!(normalize_part_etag("deadbeef").is_err());
    assert!(normalize_part_etag(&"g".repeat(32)).is_err());
    assert!(normalize_part_etag(&format!("{lower_etag}</ETag>")).is_err());

    let five_mib = u64::from(MIN_PART_SIZE_BYTES);
    assert_eq!(
        compute_total_parts(five_mib * 20, MIN_PART_SIZE_BYTES).expect("20 parts"),
        20
    );
    assert!(compute_total_parts(0, MIN_PART_SIZE_BYTES).is_err());
    assert!(compute_total_parts(1, 0).is_err());

    const ITERATIONS: usize = 2_000;
    let mut durations = Vec::with_capacity(ITERATIONS);
    for idx in 0..ITERATIONS {
        let started = Instant::now();
        validate_expected_sha256(&sha_hex).expect("sha validation");
        let name = format!("asset_{idx:04}.glb");
        let sanitized = sanitize_upload_filename(&name).expect("filename validation");
        assert!(sanitized.starts_with("asset_"));
        let num = idx + 1;
        let etag = normalize_part_etag(&format!("{num:032x}")).expect("etag validation");
        assert_eq!(etag.len(), 32);
        let total_parts =
            compute_total_parts(five_mib * 20, MIN_PART_SIZE_BYTES).expect("part computation");
        assert_eq!(total_parts, 20);
        durations.push(started.elapsed());
    }
    durations.sort();
    let p50 = percentile(&durations, 50);
    let p95 = percentile(&durations, 95);
    let p50_ms = millis(p50);
    let p95_ms = millis(p95);
    println!(
        "upload validation helper batch ({ITERATIONS} iterations): p50={p50_ms:.4}ms p95={p95_ms:.4}ms"
    );
    assert!(
        p95 < Duration::from_millis(250),
        "upload validation helper p95 exceeded budget: {p95:?}"
    );
}

// =============================================================================
// 3. Concurrent 50-room WebSocket broadcast fan-out
// =============================================================================

const WS_ROOM_COUNT: usize = 50;
const WS_SUBSCRIBERS_PER_ROOM: usize = 4;
const WS_FRAMES_PER_ROOM: usize = 32;
const WS_ROOM_CHANNEL_CAPACITY: usize = 512;
const WS_PAYLOAD_BYTES: usize = 256;

#[derive(Clone, Debug)]
struct FanOutFrame {
    sent_at: Instant,
    wire: Vec<u8>,
}

fn fanout_payload(room_index: usize, frame_index: usize) -> Vec<u8> {
    let room_u32 = u32::try_from(room_index).expect("room index fits u32");
    let frame_u32 = u32::try_from(frame_index).expect("frame index fits u32");
    let mut payload = vec![0u8; WS_PAYLOAD_BYTES];
    payload[0..4].copy_from_slice(&room_u32.to_be_bytes());
    payload[4..8].copy_from_slice(&frame_u32.to_be_bytes());
    for (offset, byte) in payload[8..].iter_mut().enumerate() {
        *byte = u8::try_from((room_index + offset + frame_index) % 251)
            .expect("value mod 251 fits in u8");
    }
    payload
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ws_fanout_50_rooms_concurrent_p50_p95_zero_drops() {
    // WS_FRAMES_PER_ROOM (32) << WS_ROOM_CHANNEL_CAPACITY (512) guarantees
    // zero broadcast drops even if subscribers poll after publishing completes.
    let started = Instant::now();
    let mut room_tasks = Vec::with_capacity(WS_ROOM_COUNT);

    for room_index in 0..WS_ROOM_COUNT {
        room_tasks.push(tokio::spawn(async move {
            let (tx, _) = broadcast::channel::<FanOutFrame>(WS_ROOM_CHANNEL_CAPACITY);
            let mut subscriber_tasks = Vec::with_capacity(WS_SUBSCRIBERS_PER_ROOM);

            for _ in 0..WS_SUBSCRIBERS_PER_ROOM {
                let mut rx = tx.subscribe();
                subscriber_tasks.push(tokio::spawn(async move {
                    let mut latencies = Vec::with_capacity(WS_FRAMES_PER_ROOM);
                    for frame_index in 0..WS_FRAMES_PER_ROOM {
                        let envelope = match rx.recv().await {
                            Ok(envelope) => envelope,
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                panic!("room {room_index} subscriber lagged by {skipped} frames");
                            }
                            Err(broadcast::error::RecvError::Closed) => {
                                panic!(
                                    "room {room_index} broadcast channel closed before all frames"
                                );
                            }
                        };
                        let decoded =
                            decode_frame(&envelope.wire).expect("broadcast wire bytes must decode");
                        let message_id = u64::try_from(frame_index).expect("frame index fits u64");
                        let branch_sequence = message_id + 1;
                        assert_eq!(decoded.header.message_id, message_id);
                        assert_eq!(decoded.header.branch_sequence, branch_sequence);
                        assert_eq!(decoded.header.message_type, WsMessageType::CrdtUpdate);
                        assert_eq!(decoded.header.flags, frame_flags::RELIABLE);
                        assert_eq!(decoded.payload, fanout_payload(room_index, frame_index));
                        latencies.push(envelope.sent_at.elapsed());
                    }
                    latencies
                }));
            }

            // Give subscribers a chance to poll before publishing.
            tokio::task::yield_now().await;

            for frame_index in 0..WS_FRAMES_PER_ROOM {
                let payload = fanout_payload(room_index, frame_index);
                let message_id = u64::try_from(frame_index).expect("frame index fits u64");
                let frame = WsFrame::new_reliable(
                    WsMessageType::CrdtUpdate,
                    message_id,
                    0,
                    message_id + 1,
                    payload,
                    false,
                )
                .expect("frame must fit within 256 KiB cap");
                let wire = encode_frame(&frame).expect("WS frame must encode");
                assert!(wire.len() <= MAX_FRAME_BYTES);
                let receivers = tx
                    .send(FanOutFrame {
                        sent_at: Instant::now(),
                        wire,
                    })
                    .expect("room must have active subscribers");
                assert_eq!(receivers, WS_SUBSCRIBERS_PER_ROOM);
            }
            drop(tx);

            let mut latencies = Vec::with_capacity(WS_SUBSCRIBERS_PER_ROOM * WS_FRAMES_PER_ROOM);
            for handle in subscriber_tasks {
                let mut subscriber_latencies = handle.await.expect("subscriber task panicked");
                latencies.append(&mut subscriber_latencies);
            }
            latencies
        }));
    }

    let mut all_latencies =
        Vec::with_capacity(WS_ROOM_COUNT * WS_SUBSCRIBERS_PER_ROOM * WS_FRAMES_PER_ROOM);
    for handle in room_tasks {
        let mut room_latencies = handle.await.expect("room fan-out task panicked");
        all_latencies.append(&mut room_latencies);
    }
    let wall_elapsed = started.elapsed();

    let expected_deliveries = WS_ROOM_COUNT * WS_SUBSCRIBERS_PER_ROOM * WS_FRAMES_PER_ROOM;
    assert_eq!(
        all_latencies.len(),
        expected_deliveries,
        "every subscriber must receive every frame with zero drops"
    );

    all_latencies.sort();
    let p50 = percentile(&all_latencies, 50);
    let p95 = percentile(&all_latencies, 95);
    let p50_ms = millis(p50);
    let p95_ms = millis(p95);
    let wall_ms = millis(wall_elapsed);
    println!(
        "50-room WS fan-out ({expected_deliveries} deliveries, {WS_FRAMES_PER_ROOM} frames/room): p50={p50_ms:.3}ms p95={p95_ms:.3}ms wall={wall_ms:.2}ms"
    );
    assert!(
        p95 < Duration::from_millis(1_000),
        "WS fan-out p95 exceeded budget: {p95:?}"
    );
    assert!(
        wall_elapsed < Duration::from_secs(4),
        "WS fan-out wall time exceeded debug budget: {wall_elapsed:?}"
    );
}
