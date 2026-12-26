//! Seeded deterministic fuzz tests for the asset-worker GLB/glTF sanitizer.
//!
//! These tests are pure in-memory unit/fuzz tests: they do NOT require
//! PostgreSQL, Redis, or S3.

use asset_worker::error::WorkerError;
use asset_worker::pipeline::sanitizer::{
    sanitize_glb_bytes, SanitizedAssetMetrics, GLB_CHUNK_BIN, GLB_CHUNK_JSON, GLB_MAGIC,
    MAX_DATA_URI_BASE64_BYTES,
};
use base64::Engine as _;
use serde_json::json;
use std::time::{Duration, Instant};

const MINIMAL_JSON: &[u8] = br#"{"asset":{"version":"2.0"}}"#;
const UNKNOWN_CHUNK: u32 = 0x4A55_4E4B;

struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    fn next_usize(&mut self, upper_exclusive: usize) -> usize {
        if upper_exclusive == 0 {
            0
        } else {
            (self.next_u64() % upper_exclusive as u64) as usize
        }
    }

    fn next_byte(&mut self) -> u8 {
        (self.next_u64() & 0xFF) as u8
    }

    fn fill_bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next_byte()).collect()
    }
}

fn pad_to_four(mut bytes: Vec<u8>, pad: u8) -> Vec<u8> {
    while !bytes.len().is_multiple_of(4) {
        bytes.push(pad);
    }
    bytes
}

fn wrap_glb_owned(json: Vec<u8>, bin: Option<Vec<u8>>) -> Vec<u8> {
    let json_chunk = pad_to_four(json, b' ');
    let bin_chunk = bin.map(|b| pad_to_four(b, 0));
    let bin_total = bin_chunk.as_ref().map_or(0, |b| 8 + b.len());
    let total = 12 + 8 + json_chunk.len() + bin_total;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(json_chunk.len() as u32).to_le_bytes());
    out.extend_from_slice(&GLB_CHUNK_JSON.to_le_bytes());
    out.extend_from_slice(&json_chunk);
    if let Some(chunk) = bin_chunk {
        out.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        out.extend_from_slice(&GLB_CHUNK_BIN.to_le_bytes());
        out.extend_from_slice(&chunk);
    }
    out
}

fn wrap_glb(json: &[u8], bin: Option<&[u8]>) -> Vec<u8> {
    wrap_glb_owned(json.to_vec(), bin.map(<[u8]>::to_vec))
}

fn build_glb_with_chunks(chunks: &[(u32, Vec<u8>)], declared_total: Option<u32>) -> Vec<u8> {
    let body_len: usize = chunks.iter().map(|(_, data)| 8 + data.len()).sum();
    let total = 12 + body_len;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&declared_total.unwrap_or(total as u32).to_le_bytes());
    for (chunk_type, data) in chunks {
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&chunk_type.to_le_bytes());
        out.extend_from_slice(data);
    }
    out
}

fn build_glb_with_declared_chunk_len(chunk_type: u32, chunk_len: u32, data: &[u8]) -> Vec<u8> {
    let total = 12 + 8 + data.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&chunk_len.to_le_bytes());
    out.extend_from_slice(&chunk_type.to_le_bytes());
    out.extend_from_slice(data);
    out
}

fn sanitize_code(bytes: &[u8], max_texture_res: u32, context: &str) -> String {
    match sanitize_glb_bytes(bytes, max_texture_res) {
        Err(WorkerError::SanitizerRejected { code, message }) => {
            assert!(!code.is_empty(), "{context}: empty sanitizer rejection code");
            assert!(
                !message.is_empty(),
                "{context}: empty sanitizer rejection message"
            );
            code.to_string()
        }
        Err(other) => panic!("{context}: expected SanitizerRejected, got {other:?}"),
        Ok(metrics) => panic!("{context}: expected sanitizer rejection, got {metrics:?}"),
    }
}

fn assert_rejected(bytes: &[u8], expected_code: &str, context: &str) {
    let code = sanitize_code(bytes, 2048, context);
    assert_eq!(code, expected_code, "{context}: unexpected rejection code");
}

fn assert_rejected_any(bytes: &[u8], context: &str) -> String {
    let code = sanitize_code(bytes, 2048, context);
    assert!(
        code.starts_with("ERR_"),
        "{context}: rejection code {code} does not start with ERR_"
    );
    code
}

fn image_uri_doc(uri: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "images": [{ "uri": uri }],
        "textures": [{ "source": 0 }],
        "materials": [{ "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } }]
    }))
    .expect("serialize image glTF")
}

fn buffer_uri_doc(uri: &str, byte_length: u64) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "buffers": [{ "byteLength": byte_length, "uri": uri }]
    }))
    .expect("serialize buffer glTF")
}

fn mesh_doc(
    accessors: serde_json::Value,
    buffer_views: serde_json::Value,
    buffers: serde_json::Value,
) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "buffers": buffers,
        "bufferViews": buffer_views,
        "accessors": accessors,
        "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 } }] }]
    }))
    .expect("serialize mesh glTF")
}

fn raw_mesh_json(accessor_body: &str) -> Vec<u8> {
    format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],"buffers":[{{"byteLength":36}}],"bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":36}}],"accessors":[{accessor_body}],"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}]}}"#
    )
    .into_bytes()
}

fn make_png(width: u32, height: u32, pad_bytes: usize) -> Vec<u8> {
    let mut png = Vec::new();
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&width.to_be_bytes());
    png.extend_from_slice(&height.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0]);
    png.extend_from_slice(&0u32.to_be_bytes());
    png.extend(std::iter::repeat_n(0u8, pad_bytes));
    png
}

fn metrics_fingerprint(metrics: &SanitizedAssetMetrics) -> (u64, u64, u32, u32, u64, bool, bool, u32) {
    (
        metrics.triangle_count,
        metrics.vertex_count,
        metrics.draw_calls,
        metrics.max_texture_dimension,
        metrics.estimated_vram_mb.to_bits(),
        metrics.has_skinning,
        metrics.has_morph_targets,
        metrics.texture_count,
    )
}

#[test]
fn malformed_glb_headers_and_chunk_bounds_are_rejected() {
    let valid = wrap_glb(MINIMAL_JSON, None);
    assert!(sanitize_glb_bytes(&valid, 2048).is_ok());

    // Every strict prefix of a valid container must fail cleanly.
    for cut in 0..valid.len() {
        let context = format!("truncated GLB prefix {cut}/{}", valid.len());
        let code = sanitize_code(&valid[..cut], 2048, &context);
        assert!(
            code.starts_with("ERR_GLB"),
            "{context}: unexpected rejection code {code}"
        );
    }

    // Non-GLB plain inputs.
    assert_rejected_any(&[], "empty input");
    assert_rejected_any(&[0x67, 0x6C, 0x54, 0x46], "4-byte glTF text prefix");
    assert_rejected(
        MINIMAL_JSON,
        "ERR_GLB_HEADER_INVALID",
        "raw JSON glTF input",
    );
    let mut padded_raw_json = b" \n\t".to_vec();
    padded_raw_json.extend_from_slice(MINIMAL_JSON);
    assert_rejected(
        &padded_raw_json,
        "ERR_GLB_HEADER_INVALID",
        "whitespace-prefixed raw JSON glTF input",
    );
    assert_rejected(
        b"<!DOCTYPE html><html><body>not a glb</body></html>",
        "ERR_GLB_MAGIC_INVALID",
        "HTML input",
    );
    let mut png_input = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    png_input.extend_from_slice(&[0u8; 32]);
    assert_rejected(&png_input, "ERR_GLB_MAGIC_INVALID", "PNG input");

    // Bad magic bytes.
    for magic in [0u32, 0xDEAD_BEEF, 0x474E_5089, 0xFFFF_FFFF] {
        let mut bytes = valid.clone();
        bytes[0..4].copy_from_slice(&magic.to_le_bytes());
        assert_rejected(
            &bytes,
            "ERR_GLB_MAGIC_INVALID",
            &format!("bad magic 0x{magic:08X}"),
        );
    }

    // Unsupported versions.
    for version in [0u32, 1, 3, u32::MAX] {
        let mut bytes = valid.clone();
        bytes[4..8].copy_from_slice(&version.to_le_bytes());
        assert_rejected(
            &bytes,
            "ERR_GLB_VERSION_UNSUPPORTED",
            &format!("unsupported version {version}"),
        );
    }

    // Declared total length mismatch and below-header/overflow lengths.
    let original_len = valid.len() as u32;
    for declared in [
        0u32,
        4,
        11,
        12,
        19,
        20,
        original_len - 1,
        original_len + 1,
        u32::MAX,
    ] {
        assert_ne!(declared, original_len);
        let mut bytes = valid.clone();
        bytes[8..12].copy_from_slice(&declared.to_le_bytes());
        assert_rejected(
            &bytes,
            "ERR_GLB_CORRUPT_LENGTH",
            &format!("declared total length {declared} (actual {original_len})"),
        );
    }

    let padded_json = pad_to_four(MINIMAL_JSON.to_vec(), b' ');

    // Chunk 0 must be JSON.
    for chunk_type in [GLB_CHUNK_BIN, 0u32, u32::MAX, UNKNOWN_CHUNK] {
        let glb = build_glb_with_chunks(&[(chunk_type, padded_json.clone())], None);
        assert_rejected(
            &glb,
            "ERR_GLB_CORRUPT_CHUNK",
            &format!("chunk 0 type 0x{chunk_type:08X}"),
        );
    }

    // Unaligned chunk lengths.
    for chunk_len in [1u32, 2, 3, 5, 7, 255] {
        let glb = build_glb_with_declared_chunk_len(GLB_CHUNK_JSON, chunk_len, &padded_json);
        assert_rejected(
            &glb,
            "ERR_GLB_CORRUPT_CHUNK",
            &format!("unaligned chunk length {chunk_len}"),
        );
    }

    // Overflowing / oversized chunk lengths.
    for chunk_len in [u32::MAX, u32::MAX - 3, u32::MAX - 7, 64] {
        let glb = build_glb_with_declared_chunk_len(GLB_CHUNK_JSON, chunk_len, &padded_json);
        assert_rejected(
            &glb,
            "ERR_GLB_CORRUPT_CHUNK",
            &format!("oversized chunk length {chunk_len}"),
        );
    }

    // Empty JSON chunk is structural valid framing but invalid glTF JSON.
    let empty_json_chunk = build_glb_with_chunks(&[(GLB_CHUNK_JSON, Vec::new())], None);
    assert_rejected(
        &empty_json_chunk,
        "ERR_GLTF_JSON_INVALID",
        "zero-length JSON chunk",
    );

    // Truncated trailing chunk header garbage.
    for garbage_len in 1..=7usize {
        let mut bytes = valid.clone();
        bytes.extend(std::iter::repeat_n(0xAAu8, garbage_len));
        let total = bytes.len() as u32;
        bytes[8..12].copy_from_slice(&total.to_le_bytes());
        assert_rejected(
            &bytes,
            "ERR_GLB_CORRUPT_CHUNK",
            &format!("trailing garbage {garbage_len} bytes"),
        );
    }

    // BIN chunk declared beyond actual bytes, and every truncation of a BIN GLB.
    let bin_data = pad_to_four(vec![0u8; 16], 0);
    let valid_bin = build_glb_with_chunks(
        &[
            (GLB_CHUNK_JSON, padded_json.clone()),
            (GLB_CHUNK_BIN, bin_data.clone()),
        ],
        None,
    );
    assert!(sanitize_glb_bytes(&valid_bin, 2048).is_ok());

    let bin_header_offset = 12 + 8 + padded_json.len();
    let mut bad_bin_len = valid_bin.clone();
    bad_bin_len[bin_header_offset..bin_header_offset + 4]
        .copy_from_slice(&999u32.to_le_bytes());
    assert_rejected(
        &bad_bin_len,
        "ERR_GLB_CORRUPT_CHUNK",
        "BIN chunk length beyond buffer",
    );

    for cut in 12..valid_bin.len() {
        let mut truncated = valid_bin[..cut].to_vec();
        let total = truncated.len() as u32;
        truncated[8..12].copy_from_slice(&total.to_le_bytes());
        let context = format!("truncated BIN GLB at {cut}/{}", valid_bin.len());
        if cut == bin_header_offset {
            // Dropping the optional BIN chunk entirely yields a valid JSON-only GLB.
            assert!(
                sanitize_glb_bytes(&truncated, 2048).is_ok(),
                "{context}: JSON-only container without BIN chunk should be accepted"
            );
            continue;
        }
        let code = sanitize_code(&truncated, 2048, &context);
        assert!(
            code.starts_with("ERR_GLB"),
            "{context}: unexpected rejection code {code}"
        );
    }
}

#[test]
fn json_chunk_encoding_nesting_and_magic_confusion_are_rejected() {
    let malformed_json_chunks: Vec<(&str, Vec<u8>)> = vec![
        ("invalid UTF-8 header", vec![0xFF, 0xFE, 0x00, 0x00]),
        (
            "invalid UTF-8 inside JSON string",
            b"{\"asset\":{\"version\":\"2.0\"},\"extras\":\"\xFF\"}".to_vec(),
        ),
        (
            "UTF-16 BOM JSON",
            vec![0xFF, 0xFE, 0x7B, 0x00, 0x7D, 0x00],
        ),
        (
            "truncated JSON object",
            b"{\"asset\":{\"version\":\"2.0\"".to_vec(),
        ),
        ("JSON array instead of object", b"[]".to_vec()),
        ("JSON scalar instead of object", b"\"hello\"".to_vec()),
        ("HTML inside JSON chunk", b"<html></html>".to_vec()),
    ];
    for (name, json_bytes) in malformed_json_chunks {
        let glb = wrap_glb(&json_bytes, None);
        assert_rejected(&glb, "ERR_GLTF_JSON_INVALID", name);
    }

    // Deeply nested arrays directly at the root and inside extras.
    let depth = 10_000usize;
    let mut deep_array = vec![b'['; depth];
    deep_array.extend(std::iter::repeat_n(b']', depth));
    let started = Instant::now();
    assert_rejected(
        &wrap_glb(&deep_array, None),
        "ERR_GLTF_JSON_INVALID",
        "deeply nested root JSON array",
    );
    assert!(started.elapsed() < Duration::from_secs(5));

    let mut deep_extras = br#"{"asset":{"version":"2.0"},"extras":"#.to_vec();
    deep_extras.extend(std::iter::repeat_n(b'[', 5_000));
    deep_extras.extend(std::iter::repeat_n(b']', 5_000));
    deep_extras.push(b'}');
    let started = Instant::now();
    assert_rejected(
        &wrap_glb(&deep_extras, None),
        "ERR_GLTF_JSON_INVALID",
        "deeply nested JSON in extras",
    );
    assert!(started.elapsed() < Duration::from_secs(5));

    // JSON chunk starting with GLB magic would make gltf::Gltf::from_slice parse
    // the chunk as a nested binary GLB (older versions underflow on length < 12).
    for declared in [0u32, 1, 4, 8, 11] {
        let mut json = b"glTF".to_vec();
        json.extend_from_slice(&2u32.to_le_bytes());
        json.extend_from_slice(&declared.to_le_bytes());
        json.extend_from_slice(b"    ");
        let glb = wrap_glb(&json, None);
        let started = Instant::now();
        assert_rejected(
            &glb,
            "ERR_GLTF_JSON_INVALID",
            &format!("glTF magic confusion with declared length {declared}"),
        );
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    // Leading whitespace followed by glTF magic must also be rejected cleanly.
    let mut whitespace_gltf = b"  glTF".to_vec();
    whitespace_gltf.extend_from_slice(&2u32.to_le_bytes());
    whitespace_gltf.extend_from_slice(&0u32.to_le_bytes());
    assert_rejected(
        &wrap_glb(&whitespace_gltf, None),
        "ERR_GLTF_JSON_INVALID",
        "whitespace-prefixed glTF magic confusion",
    );
}

#[test]
fn duplicate_out_of_order_and_unknown_chunks_are_handled() {
    let json_chunk = pad_to_four(MINIMAL_JSON.to_vec(), b' ');
    let bin_chunk = pad_to_four(vec![0u8; 16], 0);
    let unknown_chunk = pad_to_four(b"EXTRA".to_vec(), 0);

    let duplicate_json = build_glb_with_chunks(
        &[
            (GLB_CHUNK_JSON, json_chunk.clone()),
            (GLB_CHUNK_JSON, json_chunk.clone()),
        ],
        None,
    );
    assert_rejected(
        &duplicate_json,
        "ERR_GLB_CORRUPT_CHUNK",
        "duplicate JSON chunk",
    );

    let json_before_bin = build_glb_with_chunks(
        &[
            (GLB_CHUNK_JSON, json_chunk.clone()),
            (GLB_CHUNK_JSON, json_chunk.clone()),
            (GLB_CHUNK_BIN, bin_chunk.clone()),
        ],
        None,
    );
    assert_rejected(
        &json_before_bin,
        "ERR_GLB_CORRUPT_CHUNK",
        "duplicate JSON chunk before BIN",
    );

    let duplicate_bin = build_glb_with_chunks(
        &[
            (GLB_CHUNK_JSON, json_chunk.clone()),
            (GLB_CHUNK_BIN, bin_chunk.clone()),
            (GLB_CHUNK_BIN, bin_chunk.clone()),
        ],
        None,
    );
    assert_rejected(
        &duplicate_bin,
        "ERR_GLB_CORRUPT_CHUNK",
        "duplicate BIN chunk",
    );

    let out_of_order_bin = build_glb_with_chunks(
        &[
            (GLB_CHUNK_JSON, json_chunk.clone()),
            (UNKNOWN_CHUNK, unknown_chunk.clone()),
            (GLB_CHUNK_BIN, bin_chunk.clone()),
        ],
        None,
    );
    assert_rejected(
        &out_of_order_bin,
        "ERR_GLB_CORRUPT_CHUNK",
        "BIN chunk after a third-chunk slot",
    );

    let bin_before_json = build_glb_with_chunks(
        &[
            (GLB_CHUNK_BIN, bin_chunk.clone()),
            (GLB_CHUNK_JSON, json_chunk.clone()),
        ],
        None,
    );
    assert_rejected(
        &bin_before_json,
        "ERR_GLB_CORRUPT_CHUNK",
        "BIN chunk before JSON chunk",
    );

    // Unknown chunk types after JSON or after BIN are ignored for forward compatibility.
    let unknown_after_json = build_glb_with_chunks(
        &[
            (GLB_CHUNK_JSON, json_chunk.clone()),
            (UNKNOWN_CHUNK, unknown_chunk.clone()),
        ],
        None,
    );
    let metrics = sanitize_glb_bytes(&unknown_after_json, 2048)
        .expect("unknown GLB chunk after JSON should be ignored");
    assert_eq!(metrics.triangle_count, 0);

    let unknown_after_bin = build_glb_with_chunks(
        &[
            (GLB_CHUNK_JSON, json_chunk.clone()),
            (GLB_CHUNK_BIN, bin_chunk.clone()),
            (UNKNOWN_CHUNK, unknown_chunk.clone()),
        ],
        None,
    );
    assert!(
        sanitize_glb_bytes(&unknown_after_bin, 2048).is_ok(),
        "unknown GLB chunk after BIN should be ignored"
    );

    // Structurally valid chunk header but missing payload bytes.
    let valid = build_glb_with_chunks(&[(GLB_CHUNK_JSON, json_chunk)], None);
    let mut missing_payload = valid.clone();
    missing_payload.extend_from_slice(&4u32.to_le_bytes());
    missing_payload.extend_from_slice(&UNKNOWN_CHUNK.to_le_bytes());
    missing_payload.extend_from_slice(&[0u8; 2]);
    let total = missing_payload.len() as u32;
    missing_payload[8..12].copy_from_slice(&total.to_le_bytes());
    assert_rejected(
        &missing_payload,
        "ERR_GLB_CORRUPT_CHUNK",
        "trailing chunk declared payload missing",
    );
}

#[test]
fn external_and_adversarial_data_uris_are_bounded_and_rejected() {
    let external_uris = [
        "http://evil.example/texture.png",
        "https://evil.example/texture.png",
        "HTTP://EVIL.EXAMPLE/texture.png",
        " file:///etc/passwd",
        "file:///C:/Windows/win.ini",
        "ftp://evil.example/a.bin",
        "relative/texture.png",
        "../escape.png",
        "/absolute/path.png",
        "//cdn.evil.example/a.png",
        "blob:https://evil.example/uuid",
        "C:\\Users\\Public\\secret.png",
    ];
    for uri in external_uris {
        let image_glb = wrap_glb(&image_uri_doc(uri), None);
        assert_rejected(
            &image_glb,
            "ERR_EXTERNAL_URI_FORBIDDEN",
            &format!("external image URI {uri:?}"),
        );
        let buffer_glb = wrap_glb(&buffer_uri_doc(uri, 4), None);
        assert_rejected(
            &buffer_glb,
            "ERR_EXTERNAL_URI_FORBIDDEN",
            &format!("external buffer URI {uri:?}"),
        );
    }

    let invalid_data_uris = [
        ("missing comma", "data:image/png;base64"),
        ("missing base64 marker", "data:image/png,AAAA"),
        ("empty base64 payload", "data:image/png;base64,"),
        ("whitespace base64 payload", "data:image/png;base64,   "),
        ("bad base64 alphabet", "data:image/png;base64,!!!not-base64!!!"),
        ("bad base64 padding", "data:image/png;base64,AAAA===="),
        (
            "uppercase metadata with bad payload",
            "DATA:IMAGE/PNG;BASE64,****",
        ),
    ];
    for (name, uri) in invalid_data_uris {
        let glb = wrap_glb(&image_uri_doc(uri), None);
        assert_rejected(&glb, "ERR_DATA_URI_INVALID", name);
    }

    let bogus_b64 = base64::engine::general_purpose::STANDARD.encode(b"NOT_A_REAL_IMAGE");
    let bogus_uri = format!("data:image/png;base64,{bogus_b64}");
    assert_rejected(
        &wrap_glb(&image_uri_doc(&bogus_uri), None),
        "ERR_UNVERIFIABLE_IMAGE_FORMAT",
        "valid base64 but unverifiable image format",
    );

    let oversized_png = make_png(4096, 2048, 64);
    let oversized_b64 = base64::engine::general_purpose::STANDARD.encode(&oversized_png);
    let oversized_uri = format!("data:image/png;base64,{oversized_b64}");
    assert_rejected(
        &wrap_glb(&image_uri_doc(&oversized_uri), None),
        "ERR_TEXTURE_DIM_EXCEEDS_MAX",
        "image data URI exceeding max texture res",
    );

    let bomb_png = make_png(2048, 2048, 16);
    let bomb_b64 = base64::engine::general_purpose::STANDARD.encode(&bomb_png);
    let bomb_uri = format!("data:image/png;base64,{bomb_b64}");
    assert_rejected(
        &wrap_glb(&image_uri_doc(&bomb_uri), None),
        "ERR_DECOMPRESSION_BOMB",
        "image data URI decompression bomb",
    );

    // Bounded decoding below the ceiling remains fast and deterministic.
    let medium_payload = vec![0u8; 256 * 1024];
    let medium_b64 = base64::engine::general_purpose::STANDARD.encode(&medium_payload);
    let medium_uri = format!("data:image/png;base64,{medium_b64}");
    let started = Instant::now();
    assert_rejected(
        &wrap_glb(&image_uri_doc(&medium_uri), None),
        "ERR_UNVERIFIABLE_IMAGE_FORMAT",
        "medium bounded data URI",
    );
    assert!(started.elapsed() < Duration::from_secs(5));

    // Oversized data URI (> 32 MiB base64) must be rejected by length before any decode.
    let huge_b64_len = MAX_DATA_URI_BASE64_BYTES + 4;
    let prefix = br#"{"asset":{"version":"2.0"},"images":[{"uri":"data:image/png;base64,"#;
    let suffix = br#""}]}"#;
    let mut huge_json = Vec::with_capacity(prefix.len() + huge_b64_len + suffix.len());
    huge_json.extend_from_slice(prefix);
    let target_len = huge_json.len() + huge_b64_len;
    huge_json.resize(target_len, b'!');
    huge_json.extend_from_slice(suffix);
    let huge_glb = wrap_glb_owned(huge_json, None);
    let started = Instant::now();
    let code = sanitize_code(&huge_glb, 2048, "oversized data URI");
    assert_eq!(
        code, "ERR_DATA_URI_TOO_LARGE",
        "oversized data URI must be rejected before base64 decode"
    );
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "oversized data URI took too long: {:?}",
        started.elapsed()
    );
}

#[test]
fn accessor_count_bombs_invalid_views_and_unknown_extensions_are_safe() {
    let bin = pad_to_four(vec![0u8; 36], 0);

    let position_bounds = json!({ "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 1.0] });
    let zero_count_doc = mesh_doc(
        json!([{
            "bufferView": 0, "componentType": 5126, "count": 0, "type": "VEC3",
            "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 1.0]
        }]),
        json!([{ "buffer": 0, "byteOffset": 0, "byteLength": 36 }]),
        json!([{ "byteLength": 36 }]),
    );
    let zero_count_glb = wrap_glb_owned(zero_count_doc, Some(bin.clone()));
    let zero_count_code = sanitize_code(&zero_count_glb, 2048, "accessor zero count");
    assert!(
        zero_count_code.starts_with("ERR_GLTF"),
        "accessor zero count: unexpected rejection code {zero_count_code}"
    );

    for count in [4_294_967_296u64, u64::from(u32::MAX), u64::MAX] {
        let mut accessor = json!({
            "bufferView": 0, "componentType": 5126, "count": count, "type": "VEC3"
        });
        accessor["min"] = position_bounds["min"].clone();
        accessor["max"] = position_bounds["max"].clone();
        let doc = mesh_doc(
            json!([accessor]),
            json!([{ "buffer": 0, "byteOffset": 0, "byteLength": 36 }]),
            json!([{ "byteLength": 36 }]),
        );
        let glb = wrap_glb_owned(doc, Some(bin.clone()));
        assert_rejected(
            &glb,
            "ERR_GLTF_ACCESSOR_OUT_OF_BOUNDS",
            &format!("accessor count bomb {count}"),
        );
    }

    // Invalid accessor byteOffset and stride-overflow ranges.
    let invalid_accessor_ranges: Vec<(&str, serde_json::Value)> = vec![
        (
            "byteOffset beyond view",
            json!([{
                "bufferView": 0, "byteOffset": 1000, "componentType": 5126, "count": 1, "type": "VEC3",
                "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 1.0]
            }]),
        ),
        (
            "count range exceeds view via stride",
            json!([{
                "bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3",
                "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 1.0]
            }]),
        ),
    ];
    for (name, accessors) in invalid_accessor_ranges {
        let doc = mesh_doc(
            accessors,
            json!([{ "buffer": 0, "byteOffset": 0, "byteLength": 36, "byteStride": 12 }]),
            json!([{ "byteLength": 36 }]),
        );
        let glb = wrap_glb_owned(doc, Some(bin.clone()));
        assert_rejected(&glb, "ERR_GLTF_ACCESSOR_OUT_OF_BOUNDS", name);
    }

    // Invalid bufferView offsets / lengths.
    let invalid_views: Vec<(&str, serde_json::Value)> = vec![
        (
            "bufferView byteOffset huge",
            json!([{ "buffer": 0, "byteOffset": u32::MAX, "byteLength": 16 }]),
        ),
        (
            "bufferView byteLength huge",
            json!([{ "buffer": 0, "byteOffset": 0, "byteLength": u32::MAX }]),
        ),
        (
            "bufferView offset+length past buffer",
            json!([{ "buffer": 0, "byteOffset": 20, "byteLength": 20 }]),
        ),
    ];
    for (name, views) in invalid_views {
        let doc = mesh_doc(
            json!([{
                "bufferView": 0, "componentType": 5126, "count": 1, "type": "VEC3",
                "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 1.0]
            }]),
            views,
            json!([{ "byteLength": 36 }]),
        );
        let glb = wrap_glb_owned(doc, Some(bin.clone()));
        assert_rejected(&glb, "ERR_GLTF_BUFFER_VIEW_OUT_OF_BOUNDS", name);
    }

    // Invalid bufferView byteStride values (unaligned vs out-of-range).
    for (stride, expected_code) in [
        (6u32, "ERR_GLTF_BUFFER_VIEW_INVALID"),
        (10, "ERR_GLTF_BUFFER_VIEW_INVALID"),
        (0, "ERR_GLTF_JSON_INVALID"),
        (1, "ERR_GLTF_JSON_INVALID"),
        (3, "ERR_GLTF_JSON_INVALID"),
        (255, "ERR_GLTF_JSON_INVALID"),
        (256, "ERR_GLTF_JSON_INVALID"),
    ] {
        let doc = mesh_doc(
            json!([{
                "bufferView": 0, "componentType": 5126, "count": 1, "type": "VEC3",
                "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 1.0]
            }]),
            json!([{ "buffer": 0, "byteOffset": 0, "byteLength": 36, "byteStride": stride }]),
            json!([{ "byteLength": 36 }]),
        );
        let glb = wrap_glb_owned(doc, Some(bin.clone()));
        assert_rejected(
            &glb,
            expected_code,
            &format!("invalid bufferView byteStride {stride}"),
        );
    }

    // Buffer byteLength pointing past the BIN chunk.
    let declared_too_long = serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "buffers": [{ "byteLength": 64 }]
    }))
    .expect("serialize buffer glTF");
    let glb = wrap_glb_owned(declared_too_long, Some(pad_to_four(vec![0u8; 16], 0)));
    assert_rejected(
        &glb,
        "ERR_GLTF_BUFFER_OUT_OF_BOUNDS",
        "BIN buffer byteLength exceeds BIN chunk",
    );

    // Invalid accessor indices and component/type fields.
    let invalid_json_accessors = [
        (
            "negative accessor count",
            json!([{ "bufferView": 0, "componentType": 5126, "count": -1, "type": "VEC3" }]),
        ),
        (
            "fractional accessor count",
            json!([{ "bufferView": 0, "componentType": 5126, "count": 1.5, "type": "VEC3" }]),
        ),
        (
            "bufferView index out of range",
            json!([{ "bufferView": 99, "componentType": 5126, "count": 1, "type": "VEC3" }]),
        ),
        (
            "invalid component type",
            json!([{ "bufferView": 0, "componentType": 9999, "count": 1, "type": "VEC3" }]),
        ),
        (
            "invalid accessor type",
            json!([{ "bufferView": 0, "componentType": 5126, "count": 1, "type": "VEC9" }]),
        ),
    ];
    for (name, accessors) in invalid_json_accessors {
        let doc = mesh_doc(
            accessors,
            json!([{ "buffer": 0, "byteOffset": 0, "byteLength": 36 }]),
            json!([{ "byteLength": 36 }]),
        );
        let glb = wrap_glb_owned(doc, Some(bin.clone()));
        assert_rejected(&glb, "ERR_GLTF_JSON_INVALID", name);
    }

    // NaN / non-numeric / out-of-range accessor bounds.
    let invalid_bounds_accessors = [
        (
            "string NaN bound",
            r#"{"bufferView":0,"componentType":5126,"count":1,"type":"VEC3","min":["NaN",0,0]}"#,
        ),
        (
            "string Infinity bound",
            r#"{"bufferView":0,"componentType":5126,"count":1,"type":"VEC3","max":["Infinity",1,0]}"#,
        ),
        (
            "unquoted NaN bound",
            r#"{"bufferView":0,"componentType":5126,"count":1,"type":"VEC3","min":[NaN,0,0]}"#,
        ),
        (
            "overflow numeric bound",
            r#"{"bufferView":0,"componentType":5126,"count":1,"type":"VEC3","max":[1e999,1,0]}"#,
        ),
    ];
    for (name, accessor_body) in invalid_bounds_accessors {
        let glb = wrap_glb_owned(raw_mesh_json(accessor_body), Some(bin.clone()));
        let code = sanitize_code(&glb, 2048, name);
        assert!(
            code.starts_with("ERR_GLTF"),
            "{name}: expected glTF rejection, got {code}"
        );
    }

    // Image structural validation must reject malformed image descriptors without
    // letting gltf::Image::source unwrap on missing mimeType / uri.
    let structural_images: Vec<(&str, serde_json::Value)> = vec![
        (
            "image bufferView missing mimeType",
            json!({
                "asset": { "version": "2.0" },
                "buffers": [{ "byteLength": 16 }],
                "bufferViews": [{ "buffer": 0, "byteOffset": 0, "byteLength": 16 }],
                "images": [{ "bufferView": 0 }]
            }),
        ),
        (
            "image with neither bufferView nor uri",
            json!({
                "asset": { "version": "2.0" },
                "images": [{}]
            }),
        ),
        (
            "image with both bufferView and uri",
            json!({
                "asset": { "version": "2.0" },
                "buffers": [{ "byteLength": 16 }],
                "bufferViews": [{ "buffer": 0, "byteOffset": 0, "byteLength": 16 }],
                "images": [{ "bufferView": 0, "mimeType": "image/png", "uri": "data:image/png;base64,AAAA" }]
            }),
        ),
    ];
    for (name, doc_value) in structural_images {
        let json_bytes = serde_json::to_vec(&doc_value).expect("serialize image doc");
        let glb = wrap_glb_owned(json_bytes, Some(pad_to_four(vec![0u8; 16], 0)));
        assert_rejected(&glb, "ERR_GLTF_IMAGE_INVALID", name);
    }

    // Unknown extensions/extras must never panic; unknown required extensions fail cleanly.
    let unknown_used = serde_json::to_vec(&json!({
        "asset": {
            "version": "2.0",
            "extras": { "nested": [1, 2, 3], "text": "opaque" }
        },
        "extensionsUsed": ["KHR_unknown_extension", "EXT_mystery"],
        "extensions": {
            "KHR_unknown_extension": {
                "uri": "http://evil.example/x",
                "data": [1, 2, 3]
            }
        },
        "extras": { "weird": true }
    }))
    .expect("serialize extensions glTF");
    let unknown_used_glb = wrap_glb(&unknown_used, None);
    match sanitize_glb_bytes(&unknown_used_glb, 2048) {
        Ok(metrics) => {
            assert_eq!(metrics.triangle_count, 0);
            assert_eq!(metrics.vertex_count, 0);
            assert_eq!(metrics.texture_count, 0);
        }
        Err(WorkerError::SanitizerRejected { code, .. }) => {
            assert!(code.starts_with("ERR_"), "unexpected rejection code {code}");
        }
        Err(other) => panic!("unexpected error variant for unknown extensions: {other:?}"),
    }

    let unknown_required = serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "extensionsUsed": ["KHR_unknown_extension"],
        "extensionsRequired": ["KHR_unknown_extension"]
    }))
    .expect("serialize required extension glTF");
    assert_rejected(
        &wrap_glb(&unknown_required, None),
        "ERR_GLTF_JSON_INVALID",
        "unknown required extension",
    );
}

#[test]
fn valid_minimal_glb_round_trips_cleanly() {
    let minimal = wrap_glb(MINIMAL_JSON, None);
    let first = sanitize_glb_bytes(&minimal, 2048).expect("minimal GLB accepted");
    assert_eq!(
        metrics_fingerprint(&first),
        (0, 0, 0, 0, 0.0f64.to_bits(), false, false, 0)
    );
    let second = sanitize_glb_bytes(&minimal, 2048).expect("minimal GLB accepted twice");
    assert_eq!(metrics_fingerprint(&first), metrics_fingerprint(&second));

    let positions: Vec<u8> = [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    let mesh_json = serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "buffers": [{ "byteLength": positions.len() }],
        "bufferViews": [{ "buffer": 0, "byteOffset": 0, "byteLength": positions.len() }],
        "accessors": [{
            "bufferView": 0,
            "componentType": 5126,
            "count": 3,
            "type": "VEC3",
            "min": [0.0, 0.0, 0.0],
            "max": [1.0, 1.0, 0.0]
        }],
        "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 } }] }]
    }))
    .expect("serialize triangle mesh glTF");
    let mesh_glb = wrap_glb_owned(mesh_json, Some(positions));
    let metrics = sanitize_glb_bytes(&mesh_glb, 2048).expect("minimal triangle GLB accepted");
    assert_eq!(metrics.triangle_count, 1);
    assert_eq!(metrics.vertex_count, 3);
    assert_eq!(metrics.draw_calls, 1);
    assert_eq!(metrics.max_texture_dimension, 0);
    assert_eq!(metrics.texture_count, 0);
    assert!(!metrics.has_skinning);
    assert!(!metrics.has_morph_targets);
    // 36 bytes of geometry rounds down to 0.00 MiB at two-decimal precision.
    assert_eq!(metrics.estimated_vram_mb, 0.0);

    let png = make_png(64, 64, 512);
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let png_uri = format!("data:image/png;base64,{png_b64}");
    let png_glb = wrap_glb(&image_uri_doc(&png_uri), None);
    let png_metrics = sanitize_glb_bytes(&png_glb, 2048).expect("valid PNG data URI accepted");
    assert_eq!(png_metrics.max_texture_dimension, 64);
    assert_eq!(png_metrics.texture_count, 1);
    assert!(png_metrics.estimated_vram_mb > 0.0);

    let png_img = make_png(64, 64, 512);
    let png_img_len = png_img.len() as u64;
    let embedded_json = serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "buffers": [{ "byteLength": png_img_len }],
        "bufferViews": [{ "buffer": 0, "byteOffset": 0, "byteLength": png_img_len }],
        "images": [{ "bufferView": 0, "mimeType": "image/png" }],
        "textures": [{ "source": 0 }],
        "materials": [{ "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } }]
    }))
    .expect("serialize embedded image glTF");
    let embedded_glb = wrap_glb_owned(embedded_json, Some(png_img));
    let embedded_metrics =
        sanitize_glb_bytes(&embedded_glb, 2048).expect("valid bufferView PNG accepted");
    assert_eq!(embedded_metrics.max_texture_dimension, 64);
    assert_eq!(embedded_metrics.texture_count, 1);
    assert!(embedded_metrics.estimated_vram_mb > 0.0);
}

#[test]
fn seeded_fuzz_600_adversarial_payloads_never_panic_and_are_bounded() {
    let mut rng = SplitMix64::new(0x5EED_2026_0005_0001);
    let minimal = wrap_glb(MINIMAL_JSON, None);
    let padded_json = pad_to_four(MINIMAL_JSON.to_vec(), b' ');
    let began = Instant::now();
    let mut rejected = 0usize;

    for case in 0..600usize {
        let payload = match rng.next_usize(8) {
            0 => {
                // Random non-GLB bytes with explicit non-GLB magic.
                let len = rng.next_usize(96);
                let mut bytes = rng.fill_bytes(len);
                if bytes.len() >= 4 {
                    bytes[0..4].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
                }
                bytes
            }
            1 => {
                // Valid magic, unsupported version.
                let mut bytes = minimal.clone();
                let mut version = rng.next_u32();
                if version == 2 {
                    version = 3;
                }
                bytes[4..8].copy_from_slice(&version.to_le_bytes());
                bytes
            }
            2 => {
                // Valid magic/version, corrupt total declared length.
                let mut bytes = minimal.clone();
                let mut declared = rng.next_u32();
                if declared == minimal.len() as u32 {
                    declared = declared.wrapping_add(1);
                }
                bytes[8..12].copy_from_slice(&declared.to_le_bytes());
                bytes
            }
            3 => {
                // Truncated valid GLB at a random prefix.
                let cut = rng.next_usize(minimal.len());
                minimal[..cut].to_vec()
            }
            4 => {
                // Corrupt the first chunk type away from JSON.
                let mut bytes = minimal.clone();
                let mut bad_type = rng.next_u32();
                if bad_type == GLB_CHUNK_JSON {
                    bad_type = GLB_CHUNK_BIN;
                }
                bytes[16..20].copy_from_slice(&bad_type.to_le_bytes());
                bytes
            }
            5 => {
                // Append 1..=7 trailing garbage bytes and update total length.
                let mut bytes = minimal.clone();
                let garbage_len = 1 + rng.next_usize(7);
                bytes.extend(rng.fill_bytes(garbage_len));
                let total = bytes.len() as u32;
                bytes[8..12].copy_from_slice(&total.to_le_bytes());
                bytes
            }
            6 => {
                // Unaligned or oversized JSON chunk length.
                let chunk_len = if rng.next_byte() & 1 == 0 {
                    [1u32, 2, 3][rng.next_usize(3)]
                } else {
                    padded_json.len() as u32 + 4 + (rng.next_u32() % 60)
                };
                build_glb_with_declared_chunk_len(GLB_CHUNK_JSON, chunk_len, &padded_json)
            }
            _ => {
                // Duplicate / out-of-order chunk layouts.
                match rng.next_usize(3) {
                    0 => build_glb_with_chunks(
                        &[
                            (GLB_CHUNK_JSON, padded_json.clone()),
                            (GLB_CHUNK_JSON, padded_json.clone()),
                        ],
                        None,
                    ),
                    1 => {
                        let bin = pad_to_four(vec![0u8; 16], 0);
                        build_glb_with_chunks(
                            &[
                                (GLB_CHUNK_JSON, padded_json.clone()),
                                (GLB_CHUNK_BIN, bin.clone()),
                                (GLB_CHUNK_BIN, bin),
                            ],
                            None,
                        )
                    }
                    _ => {
                        let unknown = pad_to_four(vec![0u8; 8], 0);
                        let bin = pad_to_four(vec![0u8; 16], 0);
                        build_glb_with_chunks(
                            &[
                                (GLB_CHUNK_JSON, padded_json.clone()),
                                (UNKNOWN_CHUNK, unknown),
                                (GLB_CHUNK_BIN, bin),
                            ],
                            None,
                        )
                    }
                }
            }
        };

        let result = sanitize_glb_bytes(&payload, 2048);
        assert!(
            result.is_err(),
            "fuzz case {case} unexpectedly accepted: {result:?}"
        );
        rejected += 1;
    }

    assert_eq!(rejected, 600, "all seeded adversarial payloads must be rejected");
    assert!(
        began.elapsed() < Duration::from_secs(15),
        "seeded fuzz corpus exceeded time budget: {:?}",
        began.elapsed()
    );
}

#[test]
fn gltf_validation_hook_panic_payloads_are_rejected_without_panicking() {
    let cases: [(&str, &str); 8] = [
        (
            "POSITION accessor index out of bounds (gltf-json primitive_validate_hook panic)",
            r#"{"asset":{"version":"2.0"},"meshes":[{"primitives":[{"attributes":{"POSITION":99}}]}]}"#,
        ),
        (
            "primitive indices accessor index out of bounds",
            r#"{"asset":{"version":"2.0"},"meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":99}]}]}"#,
        ),
        (
            "image missing both bufferView and uri",
            r#"{"asset":{"version":"2.0"},"images":[{}]}"#,
        ),
        (
            "image bufferView index out of bounds",
            r#"{"asset":{"version":"2.0"},"images":[{"bufferView":99,"mimeType":"image/png"}]}"#,
        ),
        (
            "accessor bufferView index out of bounds",
            r#"{"asset":{"version":"2.0"},"accessors":[{"bufferView":99,"componentType":5126,"count":1,"type":"VEC3"}]}"#,
        ),
        (
            "bufferView buffer index out of bounds",
            r#"{"asset":{"version":"2.0"},"bufferViews":[{"buffer":99,"byteLength":4}]}"#,
        ),
        (
            "texture source image index out of bounds",
            r#"{"asset":{"version":"2.0"},"textures":[{"source":99}]}"#,
        ),
        (
            "material texture index out of bounds",
            r#"{"asset":{"version":"2.0"},"materials":[{"pbrMetallicRoughness":{"baseColorTexture":{"index":99}}}]}"#,
        ),
    ];
    for (name, json) in cases {
        let glb = wrap_glb(json.as_bytes(), None);
        let code = assert_rejected_any(&glb, name);
        assert!(
            code.starts_with("ERR_GLTF"),
            "{name}: expected ERR_GLTF* rejection, got {code}"
        );
    }
}

#[test]
fn png_16_bit_bpp_and_webp_vp8l_are_validated_in_sanitizer() {
    // 16-bit RGBA PNG: bpp = 4 channels * 2 bytes/sample = 8 bytes/pixel.
    let mut png16 = Vec::new();
    png16.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    png16.extend_from_slice(&13u32.to_be_bytes());
    png16.extend_from_slice(b"IHDR");
    png16.extend_from_slice(&256u32.to_be_bytes());
    png16.extend_from_slice(&256u32.to_be_bytes());
    png16.extend_from_slice(&[16, 6, 0, 0, 0, 0, 0, 0, 0]);
    png16.extend(std::iter::repeat_n(0u8, 16_384));
    let b64_png16 = base64::engine::general_purpose::STANDARD.encode(&png16);
    let gltf_png16 = wrap_glb(
        &image_uri_doc(&format!("data:image/png;base64,{b64_png16}")),
        None,
    );
    let metrics_png16 =
        sanitize_glb_bytes(&gltf_png16, 2048).expect("valid 16-bit PNG data URI passes");
    assert_eq!(metrics_png16.max_texture_dimension, 256);
    // 256*256*8 = 524,288 bytes -> *1.33 = 697,303 bytes -> 0.66 MiB (8-bit would be 0.33).
    assert!(
        metrics_png16.estimated_vram_mb > 0.6,
        "16-bit RGBA PNG must count 8 bytes/pixel, got {}",
        metrics_png16.estimated_vram_mb
    );

    // Minimal WebP VP8L header (25 bytes) with dimensions 320x200.
    let mut vp8l = Vec::new();
    vp8l.extend_from_slice(b"RIFF");
    vp8l.extend_from_slice(&21u32.to_le_bytes());
    vp8l.extend_from_slice(b"WEBP");
    vp8l.extend_from_slice(b"VP8L");
    vp8l.extend_from_slice(&5u32.to_le_bytes());
    vp8l.push(0x2F);
    let bits = (320u32 - 1) | ((200u32 - 1) << 14);
    vp8l.extend_from_slice(&bits.to_le_bytes());
    let b64_vp8l = base64::engine::general_purpose::STANDARD.encode(&vp8l);
    let gltf_vp8l = wrap_glb(
        &image_uri_doc(&format!("data:image/webp;base64,{b64_vp8l}")),
        None,
    );
    // Tiny 25-byte compressed payload for 320x200x4 = 256,000 bytes -> ratio > 50:1,
    // so the dimension parser must read 320x200 and reject as decompression bomb.
    let code = sanitize_code(&gltf_vp8l, 2048, "WebP VP8L minimal header");
    assert_eq!(code, "ERR_DECOMPRESSION_BOMB");
}
