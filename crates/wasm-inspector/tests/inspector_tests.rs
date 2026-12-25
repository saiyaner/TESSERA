use sha2::{Digest, Sha256};
use shared_protocol::rest::{BudgetStatus, CompressionRecommendation, TechnicalBudgetSpec};
use wasm_inspector::{inspect_asset, InspectorError};

/// Builds a minimal valid PNG header + IHDR chunk with arbitrary width & height (RGBA, 8-bit).
fn make_synthetic_png_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut png = Vec::new();
    // 8-byte PNG signature
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    // IHDR length = 13
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&width.to_be_bytes());
    png.extend_from_slice(&height.to_be_bytes());
    png.push(8); // bit depth
    png.push(6); // color type 6 = RGBA (4 bytes per pixel)
    png.push(0); // compression
    png.push(0); // filter
    png.push(0); // interlace
    png.extend_from_slice(&0u32.to_be_bytes()); // dummy CRC for header-only dimension parse
    png
}

/// Packs a glTF JSON string and BIN buffer into a strictly valid GLB v2 container.
fn pack_glb(json_str: &str, bin_data: &[u8]) -> Vec<u8> {
    let mut json_bytes = json_str.as_bytes().to_vec();
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(0x20); // JSON chunk padding = ASCII space
    }

    let mut bin_bytes = bin_data.to_vec();
    while !bin_bytes.len().is_multiple_of(4) {
        bin_bytes.push(0x00); // BIN chunk padding = NUL
    }

    let has_bin = !bin_bytes.is_empty();
    let total_len = 12
        + 8
        + json_bytes.len()
        + if has_bin { 8 + bin_bytes.len() } else { 0 };

    let mut out = Vec::with_capacity(total_len);
    // GLB header: magic (0x46546C67 LE = "glTF"), version = 2, total_length
    out.extend_from_slice(&0x46546C67u32.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total_len as u32).to_le_bytes());

    // Chunk 0: JSON (0x4E4F534A)
    out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
    out.extend_from_slice(&json_bytes);

    // Chunk 1: BIN (0x004E4942)
    if has_bin {
        out.extend_from_slice(&(bin_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x004E4942u32.to_le_bytes());
        out.extend_from_slice(&bin_bytes);
    }

    out
}

/// Builds a synthetic GLB with configurable triangle count, texture dimensions,
/// skinning, and morph targets.
fn build_synthetic_glb(
    triangle_count: u32,
    tex_w: u32,
    tex_h: u32,
    with_skinning: bool,
    with_morph_targets: bool,
) -> Vec<u8> {
    // 3 vertices * 12 bytes (vec3<f32>) = 36 bytes
    let vertex_bytes: Vec<u8> = [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]
        .iter()
        .flat_map(|f| f.to_le_bytes())
        .collect();
    let vertex_len = vertex_bytes.len(); // 36

    // Indices: triangle_count * 3 * u16 (repeated [0, 1, 2])
    let index_count = triangle_count * 3;
    let mut index_bytes = Vec::with_capacity((index_count * 2) as usize);
    for _ in 0..triangle_count {
        index_bytes.extend_from_slice(&0u16.to_le_bytes());
        index_bytes.extend_from_slice(&1u16.to_le_bytes());
        index_bytes.extend_from_slice(&2u16.to_le_bytes());
    }
    while !index_bytes.len().is_multiple_of(4) {
        index_bytes.push(0);
    }
    let index_offset = vertex_len;
    let index_len = index_bytes.len();

    // Embedded PNG image
    let png_bytes = make_synthetic_png_bytes(tex_w, tex_h);
    let img_offset = index_offset + index_len;
    let img_len = png_bytes.len();

    let mut bin = Vec::with_capacity(img_offset + img_len);
    bin.extend_from_slice(&vertex_bytes);
    bin.extend_from_slice(&index_bytes);
    bin.extend_from_slice(&png_bytes);

    let skins_json = if with_skinning {
        r#","skins":[{"joints":[0]}]"#
    } else {
        ""
    };
    let targets_json = if with_morph_targets {
        r#","targets":[{"POSITION":0}]"#
    } else {
        ""
    };

    let json = format!(
        r#"{{
  "asset": {{"version": "2.0", "generator": "tessera-test"}},
  "scene": 0,
  "scenes": [{{"nodes": [0]}}],
  "nodes": [{{"name": "chassis_root", "mesh": 0}}],
  "buffers": [{{"byteLength": {buf_len}}}],
  "bufferViews": [
    {{"buffer": 0, "byteOffset": 0, "byteLength": {vertex_len}, "target": 34962}},
    {{"buffer": 0, "byteOffset": {index_offset}, "byteLength": {index_len}, "target": 34963}},
    {{"buffer": 0, "byteOffset": {img_offset}, "byteLength": {img_len}}}
  ],
  "accessors": [
    {{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0,0,0], "max": [1,1,0]}},
    {{"bufferView": 1, "componentType": 5123, "count": {index_count}, "type": "SCALAR"}}
  ],
  "images": [{{"bufferView": 2, "mimeType": "image/png"}}],
  "textures": [{{"source": 0}}],
  "materials": [{{"name": "paint_graphite", "pbrMetallicRoughness": {{"baseColorTexture": {{"index": 0}}}}}}],
  "meshes": [{{
    "name": "chassis_mesh",
    "primitives": [{{
      "attributes": {{"POSITION": 0}},
      "indices": 1,
      "material": 0{targets_json}
    }}]
  }}]{skins_json}
}}"#,
        buf_len = bin.len(),
        vertex_len = vertex_len,
        index_offset = index_offset,
        index_len = index_len,
        img_offset = img_offset,
        img_len = img_len,
        index_count = index_count,
        targets_json = targets_json,
        skins_json = skins_json,
    );

    pack_glb(&json, &bin)
}

#[test]
fn valid_synthetic_glb_computes_exact_metrics_vram_and_sha256() {
    let glb = build_synthetic_glb(1_000, 1024, 512, false, false);
    let expected_sha256 = hex::encode(Sha256::digest(&glb));

    let budget = TechnicalBudgetSpec {
        max_poly_budget: 150_000,
        max_vram_mb: 128,
        max_draw_calls: 120,
        max_texture_res: 2048,
    };

    let report = inspect_asset(&glb, Some(&budget)).expect("valid GLB must inspect cleanly");

    assert_eq!(report.byte_length, glb.len() as u64);
    assert_eq!(report.triangle_count, 1_000);
    assert_eq!(report.vertex_count, 3);
    assert_eq!(report.draw_calls, 1);
    assert_eq!(report.material_count, 1);
    assert_eq!(report.texture_count, 1);
    assert_eq!(report.max_texture_dimension, 1024);
    assert!(!report.has_skinning);
    assert!(!report.has_morph_targets);
    assert_eq!(report.sha256_hash, expected_sha256);
    assert_eq!(report.recommended_compression, CompressionRecommendation::None);
    assert_eq!(report.budget_status, BudgetStatus::Passed);

    // Heuristic VRAM check: (1024 * 512 * 4 * 1.33) + (36 vertex + 6000 index)
    let expected_tex_vram = ((1024u64 * 512 * 4) as f64 * 1.33).round() as u64;
    let expected_geo_vram = 36u64 + (1_000 * 3 * 2);
    assert_eq!(report.estimated_vram_bytes, expected_tex_vram + expected_geo_vram);
}

#[test]
fn corrupt_glb_chunks_invalid_magic_and_external_uris_are_rejected() {
    let valid = build_synthetic_glb(10, 64, 64, false, false);

    // 1. Invalid magic bytes
    let mut bad_magic = valid.clone();
    bad_magic[0..4].copy_from_slice(b"NOPE");
    assert!(matches!(
        inspect_asset(&bad_magic, None),
        Err(InspectorError::InvalidMagic)
    ));

    // 2. Unsupported glTF version (v1)
    let mut bad_ver = valid.clone();
    bad_ver[4..8].copy_from_slice(&1u32.to_le_bytes());
    assert!(matches!(
        inspect_asset(&bad_ver, None),
        Err(InspectorError::UnsupportedGltfVersion(1))
    ));

    // 3. Corrupt chunk length exceeding buffer bounds
    let mut bad_chunk = valid.clone();
    bad_chunk[12..16].copy_from_slice(&999_999u32.to_le_bytes());
    assert!(matches!(
        inspect_asset(&bad_chunk, None),
        Err(InspectorError::CorruptChunkBounds { .. })
    ));

    // 4. External URI rejection (`http://` and `file://`)
    let evil_http_json = r#"{
        "asset": {"version": "2.0"},
        "buffers": [{"byteLength": 16, "uri": "http://evil.example/payload.bin"}]
    }"#;
    let evil_http_glb = pack_glb(evil_http_json, &[]);
    assert!(matches!(
        inspect_asset(&evil_http_glb, None),
        Err(InspectorError::ExternalUriForbidden(_))
    ));

    let evil_file_json = r#"{
        "asset": {"version": "2.0"},
        "images": [{"uri": "file:///etc/passwd"}]
    }"#;
    let evil_file_glb = pack_glb(evil_file_json, &[]);
    assert!(matches!(
        inspect_asset(&evil_file_glb, None),
        Err(InspectorError::ExternalUriForbidden(_))
    ));
}

#[test]
fn budget_warning_and_exceeded_thresholds_are_detected() {
    let budget = TechnicalBudgetSpec {
        max_poly_budget: 10_000,
        max_vram_mb: 128,
        max_draw_calls: 50,
        max_texture_res: 2048,
    };

    // 85% of triangle budget -> Warning
    let warn_glb = build_synthetic_glb(8_500, 512, 512, false, false);
    let warn_report = inspect_asset(&warn_glb, Some(&budget)).expect("warning GLB");
    assert_eq!(warn_report.budget_status, BudgetStatus::Warning);
    assert!(!warn_report.warnings.is_empty());

    // 105% of triangle budget -> Exceeded
    let exceeded_glb = build_synthetic_glb(10_500, 512, 512, false, false);
    let exceeded_report = inspect_asset(&exceeded_glb, Some(&budget)).expect("exceeded GLB");
    assert_eq!(exceeded_report.budget_status, BudgetStatus::Exceeded);
    assert!(!exceeded_report.warnings.is_empty());

    // Texture resolution exceeding max_texture_res -> Exceeded
    let oversized_tex_glb = build_synthetic_glb(100, 4096, 4096, false, false);
    let tex_report = inspect_asset(&oversized_tex_glb, Some(&budget)).expect("oversized tex GLB");
    assert_eq!(tex_report.max_texture_dimension, 4096);
    assert_eq!(tex_report.budget_status, BudgetStatus::Exceeded);
}

#[test]
fn adaptive_compression_recommendation_chooses_meshopt_or_draco() {
    // Static geometry > 50,000 triangles -> DRACO_GLB
    let heavy_static = build_synthetic_glb(55_000, 256, 256, false, false);
    let draco_report = inspect_asset(&heavy_static, None).unwrap();
    assert_eq!(
        draco_report.recommended_compression,
        CompressionRecommendation::DracoGlb
    );

    // Skinned mesh (> 50,000 triangles) -> MESHOPT_GLB takes precedence over Draco
    let skinned = build_synthetic_glb(55_000, 256, 256, true, false);
    let meshopt_skin = inspect_asset(&skinned, None).unwrap();
    assert!(meshopt_skin.has_skinning);
    assert_eq!(
        meshopt_skin.recommended_compression,
        CompressionRecommendation::MeshoptGlb
    );

    // Morph target mesh -> MESHOPT_GLB
    let morph = build_synthetic_glb(1_000, 256, 256, false, true);
    let meshopt_morph = inspect_asset(&morph, None).unwrap();
    assert!(meshopt_morph.has_morph_targets);
    assert_eq!(
        meshopt_morph.recommended_compression,
        CompressionRecommendation::MeshoptGlb
    );
}
