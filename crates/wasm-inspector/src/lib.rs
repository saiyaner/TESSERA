#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
//! TESSERA v3.1 Client-Side Rust WASM `.glb`/`.gltf` Pre-Flight Inspector.
//!
//! Designed to execute inside a browser Web Worker (`wasm32-unknown-unknown`)
//! without blocking the UI main thread, while also reusable natively on the
//! server for deterministic validation parity.

use gltf::mesh::Mode;
use gltf::Semantic;
use sha2::{Digest, Sha256};
use shared_protocol::rest::{
    BudgetStatus, CompressionRecommendation, PreFlightAuditReport, TechnicalBudgetSpec,
};
use std::collections::HashSet;
use thiserror::Error;
use wasm_bindgen::prelude::*;

/// Little-Endian magic value for GLB binary container (`"glTF"` = `0x46546C67`).
pub const GLB_MAGIC: u32 = 0x4654_6C67;

/// GLB chunk type for UTF-8 JSON (`"JSON"` = `0x4E4F534A`).
pub const GLB_CHUNK_JSON: u32 = 0x4E4F_534A;

/// GLB chunk type for raw binary buffer (`"BIN\0"` = `0x004E4942`).
pub const GLB_CHUNK_BIN: u32 = 0x004E_4942;

/// Triangle threshold above which static geometry recommends Draco compression.
pub const DRACO_TRIANGLE_THRESHOLD: u64 = 50_000;

/// Mipmap chain multiplier applied to GPU texture VRAM heuristic (`+33%`).
pub const MIPMAP_VRAM_FACTOR: f64 = 1.33;

/// Maximum decoded payload size (64 KiB) accepted from an embedded base64 `data:` URI.
pub const MAX_ASSET_BYTES: usize = 65_536;

/// Maximum base64 input bytes inspected for a `MAX_ASSET_BYTES` payload.
const MAX_BASE64_INPUT_BYTES: usize = MAX_ASSET_BYTES.div_ceil(3).saturating_mul(4);

/// Default technical budget used when the caller does not pass scene-specific limits.
pub const DEFAULT_BUDGET: TechnicalBudgetSpec = TechnicalBudgetSpec {
    max_poly_budget: 150_000,
    max_vram_mb: 128,
    max_draw_calls: 120,
    max_texture_res: 2048,
};

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum InspectorError {
    #[error("invalid GLB magic bytes (expected 0x46546C67 'glTF' or valid glTF 2.0 JSON)")]
    InvalidMagic,

    #[error("unsupported glTF container version: {0} (only glTF 2.0 is supported)")]
    UnsupportedGltfVersion(u32),

    #[error("corrupt GLB header or chunk bounds: {detail}")]
    CorruptChunkBounds { detail: String },

    #[error("external URI is forbidden in TESSERA pre-flight inspection: {0}")]
    ExternalUriForbidden(String),

    #[error("data URI payload {size} bytes exceeds maximum {max} bytes")]
    DataUriTooLarge { size: usize, max: usize },

    #[error("glTF 2.0 JSON parse error: {0}")]
    GltfParseError(String),
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let arr: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u32::from_le_bytes(arr))
}

fn read_u32_be(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let arr: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u32::from_be_bytes(arr))
}

fn read_u24_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(3)?;
    let arr: [u8; 3] = bytes.get(offset..end)?.try_into().ok()?;
    let [b0, b1, b2] = arr;
    Some(u32::from(b0) | (u32::from(b1) << 8) | (u32::from(b2) << 16))
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let arr: [u8; 2] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u16::from_le_bytes(arr))
}

fn read_u16_be(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let arr: [u8; 2] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u16::from_be_bytes(arr))
}

/// Validates and extracts `(json_bytes, optional_bin_bytes)` from either a binary
/// `.glb` container or a standalone `.gltf` JSON payload.
fn extract_gltf_payloads(bytes: &[u8]) -> Result<(&[u8], Option<&[u8]>), InspectorError> {
    let Some(magic) = read_u32_le(bytes, 0) else {
        return Err(InspectorError::InvalidMagic);
    };
    if magic == GLB_MAGIC {
        if bytes.len() < 12 {
            return Err(InspectorError::CorruptChunkBounds {
                detail: format!("GLB truncated header: {} bytes < 12", bytes.len()),
            });
        }

        let Some(version) = read_u32_le(bytes, 4) else {
            return Err(InspectorError::CorruptChunkBounds {
                detail: format!("GLB truncated header: {} bytes < 12", bytes.len()),
            });
        };
        if version != 2 {
            return Err(InspectorError::UnsupportedGltfVersion(version));
        }

        let Some(declared_total_raw) = read_u32_le(bytes, 8) else {
            return Err(InspectorError::CorruptChunkBounds {
                detail: format!("GLB truncated header: {} bytes < 12", bytes.len()),
            });
        };
        let declared_total = declared_total_raw as usize;
        if declared_total < 20 || declared_total != bytes.len() {
            return Err(InspectorError::CorruptChunkBounds {
                detail: format!(
                    "GLB declared length {} does not match actual buffer length {}",
                    declared_total,
                    bytes.len()
                ),
            });
        }

        let mut offset: usize = 12;
        let mut json_chunk: Option<&[u8]> = None;
        let mut bin_chunk: Option<&[u8]> = None;
        let mut chunk_index: usize = 0;

        while offset < bytes.len() {
            let Some(header_end) = offset.checked_add(8) else {
                return Err(InspectorError::CorruptChunkBounds {
                    detail: format!("truncated chunk header at byte offset {}", offset),
                });
            };
            if header_end > bytes.len() {
                return Err(InspectorError::CorruptChunkBounds {
                    detail: format!("truncated chunk header at byte offset {}", offset),
                });
            }

            let Some(chunk_len_raw) = read_u32_le(bytes, offset) else {
                return Err(InspectorError::CorruptChunkBounds {
                    detail: format!("truncated chunk header at byte offset {}", offset),
                });
            };
            let Some(chunk_type) = read_u32_le(bytes, offset + 4) else {
                return Err(InspectorError::CorruptChunkBounds {
                    detail: format!("truncated chunk header at byte offset {}", offset),
                });
            };
            let chunk_len = chunk_len_raw as usize;

            if !chunk_len.is_multiple_of(4) {
                return Err(InspectorError::CorruptChunkBounds {
                    detail: format!(
                        "chunk {} length {} is not 4-byte aligned",
                        chunk_index, chunk_len
                    ),
                });
            }

            let data_end = header_end
                .checked_add(chunk_len)
                .ok_or_else(|| InspectorError::CorruptChunkBounds {
                    detail: "chunk length integer overflow".into(),
                })?;

            let Some(data) = bytes.get(header_end..data_end) else {
                return Err(InspectorError::CorruptChunkBounds {
                    detail: format!(
                        "chunk {} extends to {} beyond file length {}",
                        chunk_index,
                        data_end,
                        bytes.len()
                    ),
                });
            };
            if chunk_index == 0 {
                if chunk_type != GLB_CHUNK_JSON {
                    return Err(InspectorError::CorruptChunkBounds {
                        detail: format!(
                            "first GLB chunk must be JSON (0x4E4F534A), found 0x{:08X}",
                            chunk_type
                        ),
                    });
                }
                json_chunk = Some(data);
            } else if chunk_type == GLB_CHUNK_BIN {
                if chunk_index != 1 || bin_chunk.is_some() {
                    return Err(InspectorError::CorruptChunkBounds {
                        detail: "duplicate or out-of-order BIN chunk".into(),
                    });
                }
                bin_chunk = Some(data);
            } else if chunk_type == GLB_CHUNK_JSON {
                return Err(InspectorError::CorruptChunkBounds {
                    detail: "duplicate JSON chunk".into(),
                });
            }

            offset = data_end;
            chunk_index += 1;
        }

        let json = json_chunk.ok_or_else(|| InspectorError::CorruptChunkBounds {
            detail: "GLB is missing mandatory JSON chunk".into(),
        })?;
        return Ok((json, bin_chunk));
    }

    // Standalone `.gltf` JSON check (leading ASCII whitespace followed by '{')
    if let Some(&first_non_ws) = bytes.iter().find(|b| !b.is_ascii_whitespace()) {
        if first_non_ws == b'{' {
            return Ok((bytes, None));
        }
    }

    Err(InspectorError::InvalidMagic)
}

/// Validates that no buffer or image URI references external network or local filesystem paths.
fn reject_external_uri(uri: &str) -> Result<(), InspectorError> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("data:") {
        return Ok(());
    }
    Err(InspectorError::ExternalUriForbidden(trimmed.to_string()))
}

/// Lightweight image header dimension & GPU bytes-per-pixel reader supporting
/// PNG, JPEG, WebP, and KTX2 without requiring heavy full-image decoding in WASM.
fn inspect_image_header(data: &[u8]) -> Option<(u32, u32, u32)> {
    // 1. PNG: 8-byte signature + IHDR chunk (width @ 16..20, height @ 20..24)
    if data.len() >= 26
        && data.starts_with(b"\x89PNG\r\n\x1a\n")
        && data.get(12..16).is_some_and(|chunk| chunk == b"IHDR")
    {
        let w = read_u32_be(data, 16)?;
        let h = read_u32_be(data, 20)?;
        let color_type = data.get(25).copied()?;
        // GPU uploads RGB/RGBA as 4 bytes/pixel; single-channel grayscale as 1 bpp.
        let bpp = match color_type {
            0 => 1,
            4 => 2,
            _ => 4,
        };
        return Some((w, h, bpp));
    }

    // 2. KTX2: 12-byte identifier, pixelWidth @ 20..24 LE, pixelHeight @ 24..28 LE
    if data.len() >= 28 && data.starts_with(b"\xABKTX 20\xBB\r\n\x1A\n") {
        let w = read_u32_le(data, 20)?;
        let h = read_u32_le(data, 24)?;
        // GPU block-compressed KTX2 (UASTC/ETC1S) averages ~1 byte/pixel in VRAM
        return Some((w, h, 1));
    }

    // 3. JPEG: SOI (FF D8) followed by SOF0/SOF1/SOF2 marker
    if data.len() >= 4 && data.first() == Some(&0xFF) && data.get(1) == Some(&0xD8) {
        let mut i = 2;
        while i + 4 < data.len() {
            let Some(&byte) = data.get(i) else {
                break;
            };
            if byte != 0xFF {
                i += 1;
                continue;
            }
            while data.get(i) == Some(&0xFF) {
                i += 1;
            }
            let Some(&marker) = data.get(i) else {
                break;
            };
            i += 1;
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if i + 2 > data.len() {
                break;
            }
            let seg_len = usize::from(read_u16_be(data, i)?);
            if matches!(marker, 0xC0..=0xC2) && i + 7 <= data.len() {
                let h = u32::from(read_u16_be(data, i + 3)?);
                let w = u32::from(read_u16_be(data, i + 5)?);
                return Some((w, h, 4));
            }
            if seg_len < 2 {
                break;
            }
            i = i.saturating_add(seg_len);
        }
    }

    // 4. WebP: RIFF....WEBP (VP8X / VP8L / VP8 )
    if data.len() >= 30
        && data.starts_with(b"RIFF")
        && data.get(8..12).is_some_and(|chunk| chunk == b"WEBP")
    {
        let chunk = data.get(12..16);
        if chunk.is_some_and(|c| c == b"VP8X") {
            let w = 1 + read_u24_le(data, 24)?;
            let h = 1 + read_u24_le(data, 27)?;
            return Some((w, h, 4));
        }
        if chunk.is_some_and(|c| c == b"VP8 ")
            && data.get(23..26).is_some_and(|sig| sig == b"\x9d\x01\x2a")
        {
            let w = (read_u16_le(data, 26)? & 0x3FFF) as u32;
            let h = (read_u16_le(data, 28)? & 0x3FFF) as u32;
            return Some((w, h, 4));
        }
    }

    None
}

/// Decodes a base64 `data:` URI payload (at most [`MAX_ASSET_BYTES`]).
///
/// The base64 slice is length-checked BEFORE any allocation so an oversized
/// data URI is rejected explicitly instead of being silently truncated.
fn decode_data_uri_bytes(uri: &str) -> Result<Option<Vec<u8>>, InspectorError> {
    let uri = uri.trim();
    let Some(comma) = uri.find(',') else {
        return Ok(None);
    };
    let Some(header) = uri.get(..comma) else {
        return Ok(None);
    };
    let lower_header = header.to_ascii_lowercase();
    if !lower_header.starts_with("data:") || !lower_header.contains(";base64") {
        return Ok(None);
    }
    let Some(b64_bytes) = uri.as_bytes().get(comma + 1..) else {
        return Ok(None);
    };
    if b64_bytes.len() > MAX_BASE64_INPUT_BYTES {
        return Err(InspectorError::DataUriTooLarge {
            size: b64_bytes.len(),
            max: MAX_BASE64_INPUT_BYTES,
        });
    }
    let capacity = (b64_bytes.len() / 4)
        .saturating_mul(3)
        .min(MAX_ASSET_BYTES);
    let mut out = Vec::with_capacity(capacity);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;

    for &b in b64_bytes {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return Ok(None),
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            if out.len() >= MAX_ASSET_BYTES {
                return Err(InspectorError::DataUriTooLarge {
                    size: b64_bytes.len(),
                    max: MAX_ASSET_BYTES,
                });
            }
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(Some(out))
}

fn triangles_for_primitive(mode: Mode, element_count: u64) -> u64 {
    match mode {
        Mode::Triangles => element_count / 3,
        Mode::TriangleStrip | Mode::TriangleFan => element_count.saturating_sub(2),
        Mode::Points | Mode::Lines | Mode::LineLoop | Mode::LineStrip => 0,
    }
}

/// Evaluates asset metrics against a [`TechnicalBudgetSpec`], returning
/// `(BudgetStatus, warnings)`.
fn evaluate_budget(
    triangle_count: u64,
    estimated_vram_mb: f64,
    draw_calls: u32,
    max_texture_dimension: u32,
    budget: &TechnicalBudgetSpec,
) -> (BudgetStatus, Vec<String>) {
    let mut exceeded = false;
    let mut warning = false;
    let mut warnings = Vec::new();

    // 1. Triangle budget
    let max_poly = budget.max_poly_budget as u64;
    if triangle_count > max_poly {
        exceeded = true;
        warnings.push(format!(
            "triangle_count ({}) exceeds max_poly_budget ({})",
            triangle_count, max_poly
        ));
    } else if (triangle_count as f64) >= (max_poly as f64) * 0.80 {
        warning = true;
        warnings.push(format!(
            "triangle_count ({}) is >= 80% of max_poly_budget ({})",
            triangle_count, max_poly
        ));
    }

    // 2. VRAM budget
    let max_vram = budget.max_vram_mb as f64;
    if estimated_vram_mb > max_vram {
        exceeded = true;
        warnings.push(format!(
            "estimated_vram_mb ({:.2} MB) exceeds max_vram_mb ({} MB)",
            estimated_vram_mb, budget.max_vram_mb
        ));
    } else if estimated_vram_mb >= max_vram * 0.80 {
        warning = true;
        warnings.push(format!(
            "estimated_vram_mb ({:.2} MB) is >= 80% of max_vram_mb ({} MB)",
            estimated_vram_mb, budget.max_vram_mb
        ));
    }

    // 3. Draw calls budget
    if draw_calls > budget.max_draw_calls {
        exceeded = true;
        warnings.push(format!(
            "draw_calls ({}) exceeds max_draw_calls ({})",
            draw_calls, budget.max_draw_calls
        ));
    } else if (draw_calls as f64) >= (budget.max_draw_calls as f64) * 0.80 {
        warning = true;
        warnings.push(format!(
            "draw_calls ({}) is >= 80% of max_draw_calls ({})",
            draw_calls, budget.max_draw_calls
        ));
    }

    // 4. Max texture resolution
    if max_texture_dimension > budget.max_texture_res {
        exceeded = true;
        warnings.push(format!(
            "max_texture_dimension ({}px) exceeds max_texture_res ({}px)",
            max_texture_dimension, budget.max_texture_res
        ));
    } else if max_texture_dimension > 0
        && (max_texture_dimension as f64) >= (budget.max_texture_res as f64) * 0.80
        && max_texture_dimension < budget.max_texture_res
    {
        warning = true;
        warnings.push(format!(
            "max_texture_dimension ({}px) is >= 80% of max_texture_res ({}px)",
            max_texture_dimension, budget.max_texture_res
        ));
    }

    let status = if exceeded {
        BudgetStatus::Exceeded
    } else if warning {
        BudgetStatus::Warning
    } else {
        BudgetStatus::Passed
    };

    (status, warnings)
}

/// Rounds a byte count to two-decimal megabytes, matching `SceneRegistry` stats.
fn round_vram_mb(bytes: u64) -> f64 {
    ((bytes as f64) / (1024.0 * 1024.0) * 100.0).round() / 100.0
}

/// Inspects raw `.glb` or `.gltf` bytes, enforcing container security checks,
/// computing geometry/texture/VRAM telemetry, full-file SHA-256, compression
/// recommendation, and budget evaluation.
pub fn inspect_asset(
    bytes: &[u8],
    budget: Option<&TechnicalBudgetSpec>,
) -> Result<PreFlightAuditReport, InspectorError> {
    let (json_bytes, bin_chunk) = extract_gltf_payloads(bytes)?;

    let gltf_doc = gltf::Gltf::from_slice(json_bytes)
        .map_err(|e| InspectorError::GltfParseError(e.to_string()))?;

    // Verify glTF 2.0 version
    let version_str = gltf_doc.as_json().asset.version.trim();
    if !version_str.starts_with("2.") {
        let major = version_str
            .split('.')
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        return Err(InspectorError::UnsupportedGltfVersion(major));
    }

    // Security gate: reject external URIs (`file://`, `http://`, `https://`, relative paths)
    for buffer in gltf_doc.buffers() {
        if let gltf::buffer::Source::Uri(uri) = buffer.source() {
            reject_external_uri(uri)?;
        }
    }
    for image in gltf_doc.images() {
        if let gltf::image::Source::Uri { uri, .. } = image.source() {
            reject_external_uri(uri)?;
        }
    }

    // Full-file SHA-256
    let sha256_hash = hex::encode(Sha256::digest(bytes));

    // Collect mesh instances (respecting scene graph instancing when nodes exist)
    let mut mesh_indices: Vec<usize> = gltf_doc
        .nodes()
        .filter_map(|n| n.mesh().map(|m| m.index()))
        .collect();
    if mesh_indices.is_empty() {
        mesh_indices = gltf_doc.meshes().map(|m| m.index()).collect();
    }

    let meshes: Vec<gltf::Mesh<'_>> = gltf_doc.meshes().collect();

    let mut triangle_count: u64 = 0;
    let mut vertex_count: u64 = 0;
    let mut draw_calls: u32 = 0;
    let mut has_skinning = gltf_doc.skins().next().is_some();
    let mut has_morph_targets = false;

    // Deduplicated geometry (vertex + index) buffer regions for VRAM sum
    let mut seen_geo_regions: HashSet<(usize, usize, usize)> = HashSet::new();
    let mut geo_vram_bytes: u64 = 0;

    for mesh_idx in mesh_indices {
        if let Some(mesh) = meshes.get(mesh_idx) {
            for primitive in mesh.primitives() {
                draw_calls = draw_calls.saturating_add(1);

                let pos_count = primitive
                    .get(&Semantic::Positions)
                    .map(|acc| acc.count() as u64)
                    .unwrap_or(0);
                vertex_count = vertex_count.saturating_add(pos_count);

                let element_count = primitive
                    .indices()
                    .map(|acc| acc.count() as u64)
                    .unwrap_or(pos_count);
                triangle_count =
                    triangle_count.saturating_add(triangles_for_primitive(primitive.mode(), element_count));

                if primitive.morph_targets().next().is_some() {
                    has_morph_targets = true;
                }

                // Track index buffer bytes
                if let Some(idx_acc) = primitive.indices() {
                    if let Some(view) = idx_acc.view() {
                        let byte_len = idx_acc.count().saturating_mul(idx_acc.size());
                        let key = (view.index(), idx_acc.offset(), byte_len);
                        if seen_geo_regions.insert(key) {
                            geo_vram_bytes = geo_vram_bytes.saturating_add(byte_len as u64);
                        }
                    }
                }

                // Track vertex attribute buffer bytes + skinning semantics
                for (semantic, acc) in primitive.attributes() {
                    if matches!(semantic, Semantic::Joints(_) | Semantic::Weights(_)) {
                        has_skinning = true;
                    }
                    if let Some(view) = acc.view() {
                        let byte_len = acc.count().saturating_mul(acc.size());
                        let key = (view.index(), acc.offset(), byte_len);
                        if seen_geo_regions.insert(key) {
                            geo_vram_bytes = geo_vram_bytes.saturating_add(byte_len as u64);
                        }
                    }
                }
            }
        }
    }

    // Texture dimensions & mipmapped GPU VRAM heuristic: sum(w * h * bpp * 1.33)
    let mut max_texture_dimension: u32 = 0;
    let mut texture_vram_bytes: u64 = 0;

    for image in gltf_doc.images() {
        let dims = match image.source() {
            gltf::image::Source::View { view, .. } => {
                if let Some(bin) = bin_chunk {
                    let start = view.offset();
                    let end = start.saturating_add(view.length());
                    let Some(raw_image) = bin.get(start..end) else {
                        return Err(InspectorError::CorruptChunkBounds {
                            detail: format!(
                                "image bufferView {}..{} exceeds BIN chunk length {}",
                                start,
                                end,
                                bin.len()
                            ),
                        });
                    };
                    inspect_image_header(raw_image)
                } else {
                    None
                }
            }
            gltf::image::Source::Uri { uri, .. } => match decode_data_uri_bytes(uri)? {
                Some(decoded) => inspect_image_header(&decoded),
                None => None,
            },
        };

        if let Some((w, h, bpp)) = dims {
            max_texture_dimension = max_texture_dimension.max(w.max(h));
            let est = ((w as f64) * (h as f64) * (bpp as f64) * MIPMAP_VRAM_FACTOR).round() as u64;
            texture_vram_bytes = texture_vram_bytes.saturating_add(est);
        }
    }

    let estimated_vram_bytes = texture_vram_bytes.saturating_add(geo_vram_bytes);
    let estimated_vram_mb = round_vram_mb(estimated_vram_bytes);

    let recommended_compression = if has_skinning || has_morph_targets {
        CompressionRecommendation::MeshoptGlb
    } else if triangle_count > DRACO_TRIANGLE_THRESHOLD {
        CompressionRecommendation::DracoGlb
    } else {
        CompressionRecommendation::None
    };

    let active_budget = budget.unwrap_or(&DEFAULT_BUDGET);
    let (budget_status, warnings) = evaluate_budget(
        triangle_count,
        estimated_vram_mb,
        draw_calls,
        max_texture_dimension,
        active_budget,
    );

    Ok(PreFlightAuditReport {
        byte_length: bytes.len() as u64,
        triangle_count,
        vertex_count,
        draw_calls,
        material_count: gltf_doc.materials().len() as u32,
        texture_count: gltf_doc.textures().len() as u32,
        max_texture_dimension,
        has_skinning,
        has_morph_targets,
        estimated_vram_bytes,
        estimated_vram_mb,
        sha256_hash,
        recommended_compression,
        budget_status,
        warnings,
    })
}

/// WebAssembly entrypoint invoked from the browser Web Worker.
///
/// Accepts raw `.glb`/`.gltf` bytes (`Uint8Array`) and an optional JSON-encoded
/// `TechnicalBudgetSpec`, returning a JS object matching `PreFlightAuditReport`.
#[wasm_bindgen]
pub fn inspect_glb_wasm(bytes: &[u8], budget_json: Option<String>) -> Result<JsValue, JsValue> {
    let parsed_budget: Option<TechnicalBudgetSpec> = match budget_json {
        Some(raw) if !raw.trim().is_empty() => Some(
            serde_json::from_str(&raw)
                .map_err(|e| JsValue::from_str(&format!("invalid budget JSON: {}", e)))?,
        ),
        _ => None,
    };

    let report = inspect_asset(bytes, parsed_budget.as_ref())
        .map_err(|e| JsValue::from_str(&e.to_string()))?;

    serde_wasm_bindgen::to_value(&report)
        .map_err(|e| JsValue::from_str(&format!("failed to serialize audit report: {}", e)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack_glb_chunks(chunks: &[(u32, Vec<u8>)], declared_total: Option<u32>) -> Vec<u8> {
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

    fn padded_json(bytes: &[u8]) -> Vec<u8> {
        let mut out = bytes.to_vec();
        while !out.len().is_multiple_of(4) {
            out.push(b' ');
        }
        out
    }

    #[test]
    fn decode_data_uri_validates_header_and_base64() {
        assert_eq!(
            decode_data_uri_bytes("data:text/plain;base64,SGVsbG8="),
            Ok(Some(b"Hello".to_vec()))
        );
        assert_eq!(
            decode_data_uri_bytes("  DATA:image/png;BASE64,SGVs bG8=\r\n "),
            Ok(Some(b"Hello".to_vec()))
        );
        assert_eq!(
            decode_data_uri_bytes("http://evil.example;base64,AAAA"),
            Ok(None)
        );
        assert_eq!(decode_data_uri_bytes("data:image/png,AAAA"), Ok(None));
        assert_eq!(
            decode_data_uri_bytes("data:image/png;base64,!!!!"),
            Ok(None)
        );
        assert_eq!(decode_data_uri_bytes("data:image/png;base64"), Ok(None));
    }

    #[test]
    fn decode_data_uri_rejects_over_cap_before_allocation() {
        let huge = format!("data:image/png;base64,{}", "AAAA".repeat(100_000));
        let err = decode_data_uri_bytes(&huge).unwrap_err();
        assert!(matches!(err, InspectorError::DataUriTooLarge { .. }));

        // Exactly MAX_ASSET_BYTES of decoded payload is accepted.
        // 65_535 zero bytes -> 87_380 'A' chars, plus one zero byte -> "AA==".
        let b64 = format!(
            "{}AA==",
            "A".repeat((MAX_ASSET_BYTES / 3) * 4)
        );
        assert_eq!(b64.len(), MAX_BASE64_INPUT_BYTES);
        let uri = format!("data:application/octet-stream;base64,{b64}");
        let decoded = decode_data_uri_bytes(&uri)
            .expect("at-cap data URI decodes")
            .expect("payload present");
        assert_eq!(decoded.len(), MAX_ASSET_BYTES);
    }

    #[test]
    fn extract_rejects_duplicate_json_and_bin_glb_chunks() {
        let json = padded_json(br#"{"asset":{"version":"2.0"}}"#);
        let bin = vec![0u8; 16];

        let dup_json = pack_glb_chunks(
            &[(GLB_CHUNK_JSON, json.clone()), (GLB_CHUNK_JSON, json.clone())],
            None,
        );
        assert!(matches!(
            extract_gltf_payloads(&dup_json),
            Err(InspectorError::CorruptChunkBounds { .. })
        ));

        let dup_bin = pack_glb_chunks(
            &[
                (GLB_CHUNK_JSON, json.clone()),
                (GLB_CHUNK_BIN, bin.clone()),
                (GLB_CHUNK_BIN, bin.clone()),
            ],
            None,
        );
        assert!(matches!(
            extract_gltf_payloads(&dup_bin),
            Err(InspectorError::CorruptChunkBounds { .. })
        ));

        let out_of_order_bin = pack_glb_chunks(
            &[
                (GLB_CHUNK_JSON, json.clone()),
                (0x4A55_4E4B, vec![0u8; 8]),
                (GLB_CHUNK_BIN, bin),
            ],
            None,
        );
        assert!(matches!(
            extract_gltf_payloads(&out_of_order_bin),
            Err(InspectorError::CorruptChunkBounds { .. })
        ));
    }

    #[test]
    fn inspect_asset_rejects_oversized_data_uri_image_explicitly() {
        let huge_uri = format!(
            "data:image/png;base64,{}",
            "A".repeat(MAX_BASE64_INPUT_BYTES + 4)
        );
        let json = serde_json::to_vec(&serde_json::json!({
            "asset": { "version": "2.0" },
            "images": [{ "uri": huge_uri }],
            "textures": [{ "source": 0 }]
        }))
        .unwrap();
        let glb = pack_glb_chunks(&[(GLB_CHUNK_JSON, padded_json(&json))], None);
        let err = inspect_asset(&glb, None).unwrap_err();
        assert!(matches!(err, InspectorError::DataUriTooLarge { .. }));
    }

    #[test]
    fn malformed_headers_and_truncated_chunks_return_errors_without_panicking() {
        assert!(matches!(
            extract_gltf_payloads(&[]),
            Err(InspectorError::InvalidMagic)
        ));
        assert!(matches!(
            extract_gltf_payloads(&GLB_MAGIC.to_le_bytes()),
            Err(InspectorError::CorruptChunkBounds { .. })
        ));

        let mut truncated_chunk = Vec::new();
        truncated_chunk.extend_from_slice(&GLB_MAGIC.to_le_bytes());
        truncated_chunk.extend_from_slice(&2u32.to_le_bytes());
        truncated_chunk.extend_from_slice(&28u32.to_le_bytes());
        truncated_chunk.extend_from_slice(&4u32.to_le_bytes());
        truncated_chunk.extend_from_slice(&GLB_CHUNK_JSON.to_le_bytes());
        truncated_chunk.extend_from_slice(b"{}  ");
        truncated_chunk.extend_from_slice(&[0u8; 4]);
        assert!(matches!(
            extract_gltf_payloads(&truncated_chunk),
            Err(InspectorError::CorruptChunkBounds { .. })
        ));
    }

    #[test]
    fn data_uri_edge_cases_do_not_panic_on_missing_or_trailing_commas() {
        assert_eq!(decode_data_uri_bytes("data:image/png;base64"), Ok(None));
        assert_eq!(decode_data_uri_bytes("data:image/png;base64,"), Ok(Some(Vec::new())));
        assert_eq!(decode_data_uri_bytes(","), Ok(None));
    }

    #[test]
    fn vram_mb_rounding_is_consistent_two_decimals() {
        assert_eq!(round_vram_mb(0), 0.0);
        assert_eq!(round_vram_mb(1024 * 1024), 1.0);
        // 1.2345 MiB -> 1.23 MB; 1.235 MiB rounds half away from zero in f64::round.
        let one_mib = 1024 * 1024;
        assert_eq!(round_vram_mb(one_mib * 12345 / 10000), 1.23);
        assert_eq!(round_vram_mb(one_mib * 726 / 100), 7.26);
    }
}
