//! Wave 9 non-DB performance benchmarks for the asset-worker GLB sanitizer.
//!
//! Pure in-memory tests: no PostgreSQL, Redis, or S3 access. A lightweight
//! tracking global allocator measures allocations *inside* `sanitize_glb_bytes`
//! to prove the sanitizer slices large payloads instead of copying them, and
//! that adversarial rejections allocate bounded memory.

use asset_worker::error::WorkerError;
use asset_worker::pipeline::sanitizer::{
    sanitize_glb_bytes, GLB_CHUNK_BIN, GLB_CHUNK_JSON, GLB_MAGIC, MAX_GLB_JSON_CHUNK_BYTES,
};
use serde_json::json;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

const MIB: usize = 1024 * 1024;

// =============================================================================
// Bounded-allocation instrumentation
// =============================================================================

struct TrackingAllocator;

static ALLOCATED_BYTES: AtomicUsize = AtomicUsize::new(0);
static TRACKING_ENABLED: AtomicBool = AtomicBool::new(false);

// SAFETY: every method delegates directly to `std::alloc::System` and only
// performs relaxed atomic accounting around successful allocations.
unsafe impl GlobalAlloc for TrackingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() && TRACKING_ENABLED.load(Ordering::Relaxed) {
            ALLOCATED_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null()
            && TRACKING_ENABLED.load(Ordering::Relaxed)
            && new_size > layout.size()
        {
            ALLOCATED_BYTES.fetch_add(new_size - layout.size(), Ordering::Relaxed);
        }
        new_ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() && TRACKING_ENABLED.load(Ordering::Relaxed) {
            ALLOCATED_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        ptr
    }
}

#[global_allocator]
static GLOBAL_ALLOCATOR: TrackingAllocator = TrackingAllocator;

struct TrackingGuard;

impl Drop for TrackingGuard {
    fn drop(&mut self) {
        TRACKING_ENABLED.store(false, Ordering::Relaxed);
    }
}

fn measure_allocations<T>(f: impl FnOnce() -> T) -> (T, usize) {
    ALLOCATED_BYTES.store(0, Ordering::Relaxed);
    TRACKING_ENABLED.store(true, Ordering::Relaxed);
    let guard = TrackingGuard;
    let result = f();
    drop(guard);
    let allocated = ALLOCATED_BYTES.load(Ordering::Relaxed);
    (result, allocated)
}

/// Serializes allocation measurement so the two test functions in this binary
/// cannot attribute each other's heap traffic to a sanitizer call.
static PERF_TEST_LOCK: Mutex<()> = Mutex::new(());

fn lock_perf_tests() -> MutexGuard<'static, ()> {
    PERF_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// =============================================================================
// Timing helpers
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

// =============================================================================
// GLB builders
// =============================================================================

const GLB_HEADER_AND_CHUNK_PREFIX_BYTES: usize = 20;
const GLB_POSITIONS: [f32; 9] = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
const DEEP_NESTING_PREFIX: &[u8] = b"{\"extras\":";

/// Builds a valid GLB 2.0 with a minimal triangle mesh JSON document and a
/// `bin_payload_bytes`-sized BIN chunk (optionally padded with large JSON extras).
fn build_valid_glb(bin_payload_bytes: usize, json_extra_bytes: usize) -> Vec<u8> {
    let bin_len = bin_payload_bytes.max(36).next_multiple_of(4);
    let extras_padding = "x".repeat(json_extra_bytes);
    let document = json!({
        "asset": { "version": "2.0", "generator": "tessera-wave9-perf" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{
            "primitives": [{
                "attributes": { "POSITION": 0 },
                "mode": 4
            }]
        }],
        "buffers": [{ "byteLength": bin_len }],
        "bufferViews": [{
            "buffer": 0,
            "byteOffset": 0,
            "byteLength": 36
        }],
        "accessors": [{
            "bufferView": 0,
            "componentType": 5126,
            "count": 3,
            "type": "VEC3",
            "min": [0.0, 0.0, 0.0],
            "max": [1.0, 1.0, 0.0]
        }],
        "extras": { "padding": extras_padding }
    });

    let mut json_bytes = serde_json::to_vec(&document).expect("serialize valid glTF JSON");
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(b' ');
    }

    let total = 12 + 8 + json_bytes.len() + 8 + bin_len;
    let total_u32 = u32::try_from(total).expect("GLB size fits u32");
    let json_len_u32 = u32::try_from(json_bytes.len()).expect("JSON chunk fits u32");
    let bin_len_u32 = u32::try_from(bin_len).expect("BIN chunk fits u32");

    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&total_u32.to_le_bytes());
    out.extend_from_slice(&json_len_u32.to_le_bytes());
    out.extend_from_slice(&GLB_CHUNK_JSON.to_le_bytes());
    out.extend_from_slice(&json_bytes);
    out.extend_from_slice(&bin_len_u32.to_le_bytes());
    out.extend_from_slice(&GLB_CHUNK_BIN.to_le_bytes());

    let bin_start = out.len();
    out.resize(bin_start + bin_len, 0u8);
    for (i, value) in GLB_POSITIONS.iter().enumerate() {
        let offset = bin_start + i * 4;
        out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    assert_eq!(out.len(), total);
    out
}

/// Builds a valid JSON-dominant GLB whose JSON chunk is `json_len` bytes: a small
/// glTF document padded with legal trailing JSON whitespace, near the 16 MiB cap.
fn build_json_heavy_glb(json_len: usize) -> Vec<u8> {
    let document = json!({
        "asset": { "version": "2.0", "generator": "tessera-wave9-perf" },
        "extras": { "note": "json-heavy" }
    });
    let json_doc = serde_json::to_vec(&document).expect("serialize JSON-heavy glTF");
    assert!(json_len.is_multiple_of(4));
    assert!(json_doc.len() < json_len);
    let total = 12 + 8 + json_len;
    let total_u32 = u32::try_from(total).expect("JSON-heavy GLB size fits u32");
    let json_len_u32 = u32::try_from(json_len).expect("JSON chunk length fits u32");
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&total_u32.to_le_bytes());
    out.extend_from_slice(&json_len_u32.to_le_bytes());
    out.extend_from_slice(&GLB_CHUNK_JSON.to_le_bytes());
    out.resize(total, b' ');
    let json_start = GLB_HEADER_AND_CHUNK_PREFIX_BYTES;
    out[json_start..json_start + json_doc.len()].copy_from_slice(&json_doc);
    assert_eq!(out.len(), total);
    out
}

/// Builds a GLB whose JSON chunk is `json_len` bytes of spaces (oversized > 16 MiB).
fn build_oversized_json_glb(json_len: usize) -> Vec<u8> {
    assert!(json_len >= 4 && json_len.is_multiple_of(4));
    let total = 12 + 8 + json_len;
    let total_u32 = u32::try_from(total).expect("oversized GLB size fits u32");
    let json_len_u32 = u32::try_from(json_len).expect("JSON chunk length fits u32");
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&total_u32.to_le_bytes());
    out.extend_from_slice(&json_len_u32.to_le_bytes());
    out.extend_from_slice(&GLB_CHUNK_JSON.to_le_bytes());
    out.resize(total, b' ');
    assert_eq!(out.len(), total);
    out
}

/// Builds a near-cap GLB whose JSON chunk begins with deeply nested arrays
/// followed by whitespace filler; the prelude depth guard must reject it early.
fn build_deep_nesting_glb(json_len: usize, nesting_depth: usize) -> Vec<u8> {
    assert!(json_len.is_multiple_of(4));
    assert!(json_len > DEEP_NESTING_PREFIX.len() + nesting_depth);
    let total = 12 + 8 + json_len;
    let total_u32 = u32::try_from(total).expect("deep-nesting GLB size fits u32");
    let json_len_u32 = u32::try_from(json_len).expect("JSON chunk length fits u32");
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&total_u32.to_le_bytes());
    out.extend_from_slice(&json_len_u32.to_le_bytes());
    out.extend_from_slice(&GLB_CHUNK_JSON.to_le_bytes());
    out.resize(total, b' ');
    let json_start = GLB_HEADER_AND_CHUNK_PREFIX_BYTES;
    let nesting_start = json_start + DEEP_NESTING_PREFIX.len();
    out[json_start..nesting_start].copy_from_slice(DEEP_NESTING_PREFIX);
    for byte in &mut out[nesting_start..nesting_start + nesting_depth] {
        *byte = b'[';
    }
    assert_eq!(out.len(), total);
    out
}

// =============================================================================
// 1. Valid multi-megabyte GLB throughput & bounded memory
// =============================================================================

#[test]
fn valid_multi_megabyte_glb_sanitizer_throughput_p50_p95_and_bounded_memory() {
    let _perf_guard = lock_perf_tests();

    // (name, BIN payload bytes, JSON extras bytes, samples, max sanitizer allocations)
    let scenarios: [(&str, usize, usize, usize, usize); 3] = [
        ("1MiB_bin", MIB, 0, 5, 2 * MIB),
        ("8MiB_bin", 8 * MIB, 64 * 1024, 5, 2 * MIB),
        ("12MiB_mixed_json_bin", 11 * MIB, MIB, 3, 4 * MIB),
    ];

    for (name, bin_payload_bytes, json_extra_bytes, samples, max_alloc_bytes) in scenarios {
        let glb = build_valid_glb(bin_payload_bytes, json_extra_bytes);
        let glb_len = glb.len();
        let glb_mib = glb_len as f64 / MIB as f64;

        // Allocation probe: sanitizer must not copy the multi-MiB BIN chunk.
        let (probe_result, probe_allocated) =
            measure_allocations(|| sanitize_glb_bytes(&glb, 2048));
        let probe_metrics = probe_result.expect("valid GLB must pass allocation probe");
        assert_eq!(probe_metrics.triangle_count, 1);
        assert!(
            probe_allocated <= max_alloc_bytes,
            "{name}: sanitizer allocated {probe_allocated} bytes for {glb_len}-byte GLB (limit {max_alloc_bytes})"
        );

        let mut durations = Vec::with_capacity(samples);
        for _ in 0..samples {
            let started = Instant::now();
            let metrics = sanitize_glb_bytes(&glb, 2048).expect("valid GLB must be accepted");
            durations.push(started.elapsed());

            assert_eq!(metrics.triangle_count, 1);
            assert_eq!(metrics.vertex_count, 3);
            assert_eq!(metrics.draw_calls, 1);
            assert_eq!(metrics.max_texture_dimension, 0);
            assert_eq!(metrics.texture_count, 0);
            assert!(!metrics.has_skinning);
            assert!(!metrics.has_morph_targets);
        }

        durations.sort();
        let p50 = percentile(&durations, 50);
        let p95 = percentile(&durations, 95);
        let p50_ms = millis(p50);
        let p95_ms = millis(p95);
        let p50_mib_per_sec = throughput_mib_per_sec(glb_len, p50);
        let p95_mib_per_sec = throughput_mib_per_sec(glb_len, p95);
        println!(
            "sanitize_glb_bytes {name}: size={glb_mib:.2} MiB p50={p50_ms:.3}ms p95={p95_ms:.3}ms throughput_p50={p50_mib_per_sec:.1} MiB/s throughput_p95={p95_mib_per_sec:.1} MiB/s alloc_probe={probe_allocated} B"
        );
        assert!(
            p95 < Duration::from_millis(2_500),
            "{name}: sanitize p95 exceeded debug budget: {p95:?}"
        );
        assert!(
            p95_mib_per_sec > 0.4,
            "{name}: sanitize throughput unexpectedly low: {p95_mib_per_sec:.2} MiB/s"
        );
    }

    // Near-cap JSON-dominant GLB (~12 MiB JSON chunk under the 16 MiB hard cap).
    let json_heavy = build_json_heavy_glb(12 * MIB);
    let json_heavy_len = json_heavy.len();
    let json_heavy_mib = json_heavy_len as f64 / MIB as f64;
    let (json_probe_result, json_probe_allocated) =
        measure_allocations(|| sanitize_glb_bytes(&json_heavy, 2048));
    let json_probe_metrics = json_probe_result.expect("valid near-cap JSON GLB must pass probe");
    assert_eq!(json_probe_metrics.triangle_count, 0);
    assert!(
        json_probe_allocated <= 512 * 1024,
        "JSON-heavy sanitizer must not copy 12 MiB JSON chunk: {json_probe_allocated} B allocated"
    );

    let mut json_durations = Vec::with_capacity(3);
    for _ in 0..3 {
        let started = Instant::now();
        let metrics = sanitize_glb_bytes(&json_heavy, 2048)
            .expect("valid near-cap JSON GLB must be accepted");
        json_durations.push(started.elapsed());
        assert_eq!(metrics.triangle_count, 0);
        assert_eq!(metrics.vertex_count, 0);
        assert_eq!(metrics.draw_calls, 0);
        assert_eq!(metrics.max_texture_dimension, 0);
        assert_eq!(metrics.texture_count, 0);
    }
    json_durations.sort();
    let json_p50 = percentile(&json_durations, 50);
    let json_p95 = percentile(&json_durations, 95);
    let json_p50_ms = millis(json_p50);
    let json_p95_ms = millis(json_p95);
    let json_p50_mib_per_sec = throughput_mib_per_sec(json_heavy_len, json_p50);
    let json_p95_mib_per_sec = throughput_mib_per_sec(json_heavy_len, json_p95);
    println!(
        "sanitize_glb_bytes 12MiB_json_near_cap: size={json_heavy_mib:.2} MiB p50={json_p50_ms:.3}ms p95={json_p95_ms:.3}ms throughput_p50={json_p50_mib_per_sec:.1} MiB/s throughput_p95={json_p95_mib_per_sec:.1} MiB/s alloc_probe={json_probe_allocated} B"
    );
    assert!(
        json_p95 < Duration::from_millis(2_500),
        "12MiB_json_near_cap: sanitize p95 exceeded debug budget: {json_p95:?}"
    );
}

// =============================================================================
// 2. Adversarial rejection latency & bounded allocations
// =============================================================================

#[test]
fn adversarial_glb_rejection_latency_and_bounded_allocations() {
    let _perf_guard = lock_perf_tests();

    // Oversized JSON chunk (> 16 MiB) must be rejected without parsing or copying,
    // allocating only the small error message.
    let oversized_json_len = MAX_GLB_JSON_CHUNK_BYTES + 4;
    let oversized_glb = build_oversized_json_glb(oversized_json_len);
    let oversized_len = oversized_glb.len();
    assert!(oversized_len > MAX_GLB_JSON_CHUNK_BYTES + 16);

    let started = Instant::now();
    let (oversized_result, oversized_allocated) =
        measure_allocations(|| sanitize_glb_bytes(&oversized_glb, 2048));
    let oversized_elapsed = started.elapsed();
    match oversized_result {
        Err(WorkerError::SanitizerRejected { code, message }) => {
            assert_eq!(code, "ERR_GLB_JSON_TOO_LARGE");
            assert!(!message.is_empty());
        }
        other => panic!("oversized JSON chunk must be rejected, got {other:?}"),
    }
    let oversized_elapsed_ms = millis(oversized_elapsed);
    println!(
        "oversized JSON chunk rejection ({oversized_len} bytes): elapsed={oversized_elapsed_ms:.3}ms allocated={oversized_allocated} B"
    );
    assert!(
        oversized_allocated < 256 * 1024,
        "oversized rejection must not copy the JSON chunk: {oversized_allocated} B allocated"
    );
    assert!(
        oversized_elapsed < Duration::from_secs(4),
        "oversized JSON rejection exceeded 4s debug budget: {oversized_elapsed:?}"
    );

    // Deep-nesting DoS near the JSON chunk cap: the prelude depth guard rejects
    // within the first ~150 bytes without scanning the 12 MiB trailing filler.
    let deep_json_len = 12 * MIB;
    let deep_glb = build_deep_nesting_glb(deep_json_len, 200);
    let deep_len = deep_glb.len();
    assert!(deep_len > 12 * MIB);

    const DEEP_SAMPLES: usize = 16;
    let mut durations = Vec::with_capacity(DEEP_SAMPLES);
    let mut max_deep_allocated = 0usize;
    for _ in 0..DEEP_SAMPLES {
        let started = Instant::now();
        let (result, allocated) = measure_allocations(|| sanitize_glb_bytes(&deep_glb, 2048));
        durations.push(started.elapsed());
        max_deep_allocated = max_deep_allocated.max(allocated);
        match result {
            Err(WorkerError::SanitizerRejected { code, message }) => {
                assert_eq!(code, "ERR_GLTF_JSON_INVALID");
                assert!(
                    message.contains("nesting depth"),
                    "unexpected rejection message: {message}"
                );
            }
            other => panic!("deep-nesting DoS payload must be rejected, got {other:?}"),
        }
    }
    durations.sort();
    let p50 = percentile(&durations, 50);
    let p95 = percentile(&durations, 95);
    let p50_ms = millis(p50);
    let p95_ms = millis(p95);
    println!(
        "deep-nesting rejection ({deep_len} bytes, depth 200): p50={p50_ms:.4}ms p95={p95_ms:.4}ms max_alloc={max_deep_allocated} B"
    );
    assert!(
        max_deep_allocated < 256 * 1024,
        "deep-nesting rejection allocated too much: {max_deep_allocated} B"
    );
    assert!(
        p95 < Duration::from_millis(250),
        "deep-nesting rejection p95 exceeded budget: {p95:?}"
    );
}
