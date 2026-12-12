//! Server-Side GLB/glTF 2.0 Sanitizer & Decompression Bomb Guard.
//!
//! Validates container header & chunk bounds, rejects external URIs, inspects
//! embedded image dimensions BEFORE pixel RAM allocation (rejecting dimensions
//! > `max_texture_res` or compression expansion ratio > `1:50`), and extracts
//! authoritative scene telemetry.

use crate::error::WorkerError;
use gltf::mesh::Mode;
use gltf::Semantic;
use std::collections::HashSet;

pub const GLB_MAGIC: u32 = 0x4654_6C67;
pub const GLB_CHUNK_JSON: u32 = 0x4E4F_534A;
pub const GLB_CHUNK_BIN: u32 = 0x004E_4942;

/// Maximum permitted uncompressed-to-compressed image expansion ratio (`50:1`).
pub const MAX_DECOMPRESSION_RATIO: f64 = 50.0;

#[derive(Debug, Clone)]
pub struct SanitizedAssetMetrics {
    pub triangle_count: u64,
    pub vertex_count: u64,
    pub draw_calls: u32,
    pub max_texture_dimension: u32,
    pub estimated_vram_mb: f64,
    pub has_skinning: bool,
    pub has_morph_targets: bool,
    pub texture_count: u32,
}

fn extract_glb_chunks(bytes: &[u8]) -> Result<(&[u8], Option<&[u8]>), WorkerError> {
    if bytes.len() < 12 {
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_GLB_HEADER_INVALID",
            message: format!("GLB buffer too short: {} bytes", bytes.len()),
        });
    }
    let magic = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if magic != GLB_MAGIC {
        if bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{') {
            return Ok((bytes, None));
        }
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_GLB_MAGIC_INVALID",
            message: format!("invalid GLB magic: 0x{magic:08X}"),
        });
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if version != 2 {
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_GLB_VERSION_UNSUPPORTED",
            message: format!("unsupported GLB version: {version}"),
        });
    }
    let declared_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    if declared_len != bytes.len() || declared_len < 20 {
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_GLB_CORRUPT_LENGTH",
            message: format!("declared length {declared_len} != actual {}", bytes.len()),
        });
    }

    let mut offset = 12usize;
    let mut json_chunk: Option<&[u8]> = None;
    let mut bin_chunk: Option<&[u8]> = None;
    let mut idx = 0usize;

    while offset < bytes.len() {
        if offset + 8 > bytes.len() {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLB_CORRUPT_CHUNK",
                message: "truncated chunk header".into(),
            });
        }
        let chunk_len = u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let chunk_type = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]);
        let end = offset
            .checked_add(8)
            .and_then(|v| v.checked_add(chunk_len))
            .ok_or_else(|| WorkerError::SanitizerRejected {
                code: "ERR_GLB_CORRUPT_CHUNK",
                message: "chunk size overflow".into(),
            })?;
        if chunk_len % 4 != 0 || end > bytes.len() {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLB_CORRUPT_CHUNK",
                message: "chunk bounds invalid or unaligned".into(),
            });
        }
        if idx == 0 {
            if chunk_type != GLB_CHUNK_JSON {
                return Err(WorkerError::SanitizerRejected {
                    code: "ERR_GLB_CORRUPT_CHUNK",
                    message: "chunk 0 is not JSON".into(),
                });
            }
            json_chunk = Some(&bytes[offset + 8..end]);
        } else if chunk_type == GLB_CHUNK_BIN && bin_chunk.is_none() {
            bin_chunk = Some(&bytes[offset + 8..end]);
        }
        offset = end;
        idx += 1;
    }

    let json = json_chunk.ok_or_else(|| WorkerError::SanitizerRejected {
        code: "ERR_GLB_MISSING_JSON",
        message: "missing JSON chunk".into(),
    })?;
    Ok((json, bin_chunk))
}

/// Parses image header dimensions & BPP without decompressing pixels (zero RAM bomb risk).
fn parse_image_dims(data: &[u8]) -> Option<(u32, u32, u32)> {
    // PNG IHDR
    if data.len() >= 26 && &data[0..8] == b"\x89PNG\r\n\x1a\n" && &data[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
        let bpp = match data[25] {
            0 => 1,
            4 => 2,
            _ => 4,
        };
        return Some((w, h, bpp));
    }
    // KTX2
    if data.len() >= 28 && &data[0..12] == b"\xABKTX 20\xBB\r\n\x1A\n" {
        let w = u32::from_le_bytes([data[20], data[21], data[22], data[23]]);
        let h = u32::from_le_bytes([data[24], data[25], data[26], data[27]]);
        return Some((w, h, 1));
    }
    // JPEG SOF0/1/2
    if data.len() >= 4 && data[0] == 0xFF && data[1] == 0xD8 {
        let mut i = 2;
        while i + 4 < data.len() {
            if data[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < data.len() && data[i] == 0xFF {
                i += 1;
            }
            if i >= data.len() {
                break;
            }
            let marker = data[i];
            i += 1;
            if marker == 0xD9 || marker == 0xDA || i + 2 > data.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
            if matches!(marker, 0xC0 | 0xC1 | 0xC2) && i + 7 <= data.len() {
                let h = u16::from_be_bytes([data[i + 3], data[i + 4]]) as u32;
                let w = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
                return Some((w, h, 4));
            }
            if seg_len < 2 {
                break;
            }
            i = i.saturating_add(seg_len);
        }
    }
    None
}

/// Validates GLB/glTF 2.0 bytes on the server, enforcing external URI blocking and
/// decompression bomb protection (`dim <= max_texture_res` and `expansion_ratio <= 50.0`).
pub fn sanitize_glb_bytes(
    bytes: &[u8],
    max_texture_res: u32,
) -> Result<SanitizedAssetMetrics, WorkerError> {
    let (json_bytes, bin_chunk) = extract_glb_chunks(bytes)?;
    let doc = gltf::Gltf::from_slice(json_bytes).map_err(|e| WorkerError::SanitizerRejected {
        code: "ERR_GLTF_JSON_INVALID",
        message: e.to_string(),
    })?;

    if !doc.as_json().asset.version.trim().starts_with("2.") {
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_GLTF_VERSION_UNSUPPORTED",
            message: format!("unsupported glTF asset version '{}'", doc.as_json().asset.version),
        });
    }

    // Block all external URIs
    for buf in doc.buffers() {
        if let gltf::buffer::Source::Uri(uri) = buf.source() {
            if !uri.trim().to_ascii_lowercase().starts_with("data:") {
                return Err(WorkerError::SanitizerRejected {
                    code: "ERR_EXTERNAL_URI_FORBIDDEN",
                    message: format!("external buffer URI forbidden: {uri}"),
                });
            }
        }
    }
    for img in doc.images() {
        if let gltf::image::Source::Uri { uri, .. } = img.source() {
            if !uri.trim().to_ascii_lowercase().starts_with("data:") {
                return Err(WorkerError::SanitizerRejected {
                    code: "ERR_EXTERNAL_URI_FORBIDDEN",
                    message: format!("external image URI forbidden: {uri}"),
                });
            }
        }
    }

    // Decompression bomb inspection BEFORE pixel allocation
    let mut max_tex_dim = 0u32;
    let mut tex_vram_bytes = 0u64;
    for img in doc.images() {
        if let gltf::image::Source::View { view, .. } = img.source() {
            if let Some(bin) = bin_chunk {
                let start = view.offset();
                let end = start.saturating_add(view.length());
                if end > bin.len() {
                    return Err(WorkerError::SanitizerRejected {
                        code: "ERR_GLB_CORRUPT_CHUNK",
                        message: "image bufferView exceeds BIN chunk".into(),
                    });
                }
                let raw_img = &bin[start..end];
                if let Some((w, h, bpp)) = parse_image_dims(raw_img) {
                    if w > max_texture_res || h > max_texture_res {
                        return Err(WorkerError::SanitizerRejected {
                            code: "ERR_TEXTURE_DIM_EXCEEDS_MAX",
                            message: format!(
                                "texture dimension {}x{} exceeds max_texture_res {}",
                                w, h, max_texture_res
                            ),
                        });
                    }
                    let uncompressed_bytes = (w as u64)
                        .saturating_mul(h as u64)
                        .saturating_mul(bpp as u64);
                    let compressed_bytes = raw_img.len().max(1) as f64;
                    let expansion_ratio = (uncompressed_bytes as f64) / compressed_bytes;
                    if expansion_ratio > MAX_DECOMPRESSION_RATIO {
                        return Err(WorkerError::SanitizerRejected {
                            code: "ERR_DECOMPRESSION_BOMB",
                            message: format!(
                                "image {}x{} ({} bytes compressed) exceeds 1:50 expansion limit (ratio={:.1}:1)",
                                w,
                                h,
                                raw_img.len(),
                                expansion_ratio
                            ),
                        });
                    }
                    max_tex_dim = max_tex_dim.max(w.max(h));
                    tex_vram_bytes = tex_vram_bytes
                        .saturating_add(((uncompressed_bytes as f64) * 1.33).round() as u64);
                }
            }
        }
    }

    // Geometry telemetry
    let mut triangle_count = 0u64;
    let mut vertex_count = 0u64;
    let mut draw_calls = 0u32;
    let mut has_skinning = doc.skins().next().is_some();
    let mut has_morph_targets = false;
    let mut geo_regions: HashSet<(usize, usize, usize)> = HashSet::new();
    let mut geo_vram_bytes = 0u64;

    let meshes: Vec<gltf::Mesh<'_>> = doc.meshes().collect();
    let mut mesh_ids: Vec<usize> = doc
        .nodes()
        .filter_map(|n| n.mesh().map(|m| m.index()))
        .collect();
    if mesh_ids.is_empty() {
        mesh_ids = (0..meshes.len()).collect();
    }

    for mid in mesh_ids {
        if let Some(mesh) = meshes.get(mid) {
            for prim in mesh.primitives() {
                draw_calls = draw_calls.saturating_add(1);
                let pos = prim
                    .get(&Semantic::Positions)
                    .map(|a| a.count() as u64)
                    .unwrap_or(0);
                vertex_count = vertex_count.saturating_add(pos);

                let count = prim.indices().map(|a| a.count() as u64).unwrap_or(pos);
                let tris = match prim.mode() {
                    Mode::Triangles => count / 3,
                    Mode::TriangleStrip | Mode::TriangleFan => count.saturating_sub(2),
                    _ => 0,
                };
                triangle_count = triangle_count.saturating_add(tris);

                if prim.morph_targets().next().is_some() {
                    has_morph_targets = true;
                }
                if let Some(idx) = prim.indices() {
                    if let Some(v) = idx.view() {
                        let blen = idx.count() * idx.size();
                        if geo_regions.insert((v.index(), idx.offset(), blen)) {
                            geo_vram_bytes = geo_vram_bytes.saturating_add(blen as u64);
                        }
                    }
                }
                for (sem, acc) in prim.attributes() {
                    if matches!(sem, Semantic::Joints(_) | Semantic::Weights(_)) {
                        has_skinning = true;
                    }
                    if let Some(v) = acc.view() {
                        let blen = acc.count() * acc.size();
                        if geo_regions.insert((v.index(), acc.offset(), blen)) {
                            geo_vram_bytes = geo_vram_bytes.saturating_add(blen as u64);
                        }
                    }
                }
            }
        }
    }

    let total_vram = tex_vram_bytes.saturating_add(geo_vram_bytes);
    let estimated_vram_mb = ((total_vram as f64) / (1024.0 * 1024.0) * 100.0).round() / 100.0;

    Ok(SanitizedAssetMetrics {
        triangle_count,
        vertex_count,
        draw_calls,
        max_texture_dimension: max_tex_dim,
        estimated_vram_mb,
        has_skinning,
        has_morph_targets,
        texture_count: doc.textures().len() as u32,
    })
}
