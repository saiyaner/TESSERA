//! Server-Side GLB/glTF 2.0 Sanitizer & Decompression Bomb Guard.
//!
//! Validates container header & chunk bounds, rejects external URIs, inspects
//! both `bufferView` images and bounded base64 `data:` URI textures BEFORE pixel
//! RAM allocation (rejecting dimensions > `max_texture_res` or compression
//! expansion ratio > `1:50`), and extracts authoritative scene telemetry.

use crate::error::WorkerError;
use base64::Engine as _;
use gltf::mesh::Mode;
use gltf::Semantic;
use std::collections::HashSet;

pub const GLB_MAGIC: u32 = 0x4654_6C67;
pub const GLB_CHUNK_JSON: u32 = 0x4E4F_534A;
pub const GLB_CHUNK_BIN: u32 = 0x004E_4942;

/// Maximum permitted uncompressed-to-compressed image expansion ratio (`50:1`).
pub const MAX_DECOMPRESSION_RATIO: f64 = 50.0;

/// Hard ceiling on raw base64 payload bytes in `data:` image URIs prior to decode (32 MiB).
pub const MAX_DATA_URI_BASE64_BYTES: usize = 32 * 1024 * 1024;

/// Hard ceiling on `data:` buffer URIs embedded in glTF/GLB documents (64 MiB).
pub const MAX_DATA_BUFFER_URI_BYTES: usize = 64 * 1024 * 1024;

/// Hard ceiling on the GLB JSON chunk byte length before handing it to the glTF
/// parser (16 MiB). Prevents a huge JSON chunk from forcing excessive parser
/// allocations/OOM inside the worker.
pub const MAX_GLB_JSON_CHUNK_BYTES: usize = 16 * 1024 * 1024;

/// Maximum JSON container nesting accepted before handing the JSON chunk to the
/// glTF parser (mirrors serde_json's default recursion limit and prevents
/// adversarial deeply nested `extras` from risking stack exhaustion).
const MAX_JSON_NESTING_DEPTH: usize = 128;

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
    let header_too_short = || WorkerError::SanitizerRejected {
        code: "ERR_GLB_HEADER_INVALID",
        message: format!("GLB buffer too short: {} bytes", bytes.len()),
    };
    let Some(magic) = read_u32_le(bytes, 0) else {
        return Err(header_too_short());
    };
    let Some(version) = read_u32_le(bytes, 4) else {
        return Err(header_too_short());
    };
    let Some(declared_len_raw) = read_u32_le(bytes, 8) else {
        return Err(header_too_short());
    };
    if magic != GLB_MAGIC {
        if bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{') {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLB_HEADER_INVALID",
                message: "raw JSON glTF is not accepted; upload a binary GLB 2.0 container".into(),
            });
        }
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_GLB_MAGIC_INVALID",
            message: format!("invalid GLB magic: 0x{magic:08X}"),
        });
    }
    if version != 2 {
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_GLB_VERSION_UNSUPPORTED",
            message: format!("unsupported GLB version: {version}"),
        });
    }
    let declared_len = declared_len_raw as usize;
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
        let Some(header_end) = offset.checked_add(8) else {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLB_CORRUPT_CHUNK",
                message: "truncated chunk header".into(),
            });
        };
        if header_end > bytes.len() {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLB_CORRUPT_CHUNK",
                message: "truncated chunk header".into(),
            });
        }
        let Some(chunk_len_raw) = read_u32_le(bytes, offset) else {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLB_CORRUPT_CHUNK",
                message: "truncated chunk header".into(),
            });
        };
        let Some(chunk_type) = read_u32_le(bytes, offset + 4) else {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLB_CORRUPT_CHUNK",
                message: "truncated chunk header".into(),
            });
        };
        let chunk_len = chunk_len_raw as usize;
        let end = header_end
            .checked_add(chunk_len)
            .ok_or_else(|| WorkerError::SanitizerRejected {
                code: "ERR_GLB_CORRUPT_CHUNK",
                message: "chunk size overflow".into(),
            })?;
        if !chunk_len.is_multiple_of(4) || end > bytes.len() {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLB_CORRUPT_CHUNK",
                message: "chunk bounds invalid or unaligned".into(),
            });
        }
        let Some(chunk_data) = bytes.get(header_end..end) else {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLB_CORRUPT_CHUNK",
                message: "chunk bounds invalid or unaligned".into(),
            });
        };
        if idx == 0 {
            if chunk_type != GLB_CHUNK_JSON {
                return Err(WorkerError::SanitizerRejected {
                    code: "ERR_GLB_CORRUPT_CHUNK",
                    message: "chunk 0 is not JSON".into(),
                });
            }
            json_chunk = Some(chunk_data);
        } else if chunk_type == GLB_CHUNK_BIN {
            if idx != 1 || bin_chunk.is_some() {
                return Err(WorkerError::SanitizerRejected {
                    code: "ERR_GLB_CORRUPT_CHUNK",
                    message: "duplicate or out-of-order BIN chunk".into(),
                });
            }
            bin_chunk = Some(chunk_data);
        } else if chunk_type == GLB_CHUNK_JSON {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLB_CORRUPT_CHUNK",
                message: "duplicate JSON chunk".into(),
            });
        }
        // Unknown chunk types are ignored for glTF forward compatibility.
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
/// Supports PNG, JPEG, WebP (`VP8X` / `VP8L` / `VP8 `), and KTX2.
fn parse_image_dims(data: &[u8]) -> Option<(u32, u32, u32)> {
    // PNG IHDR
    if data.len() >= 26
        && data.starts_with(b"\x89PNG\r\n\x1a\n")
        && data.get(12..16).is_some_and(|chunk| chunk == b"IHDR")
    {
        let w = read_u32_be(data, 16)?;
        let h = read_u32_be(data, 20)?;
        if w == 0 || h == 0 {
            return None;
        }
        let bpp = match data.get(25).copied()? {
            0 => 1,
            4 => 2,
            _ => 4,
        };
        return Some((w, h, bpp));
    }

    // KTX2
    if data.len() >= 28 && data.starts_with(b"\xABKTX 20\xBB\r\n\x1A\n") {
        let w = read_u32_le(data, 20)?;
        let h = read_u32_le(data, 24)?;
        if w == 0 || h == 0 {
            return None;
        }
        return Some((w, h, 1));
    }

    // WebP (RIFF....WEBP)
    if data.len() >= 20
        && data.starts_with(b"RIFF")
        && data.get(8..12).is_some_and(|chunk| chunk == b"WEBP")
    {
        let chunk = data.get(12..16);
        if chunk.is_some_and(|c| c == b"VP8X") && data.len() >= 30 {
            let w = read_u24_le(data, 24)? + 1;
            let h = read_u24_le(data, 27)? + 1;
            return (w > 0 && h > 0).then_some((w, h, 4));
        }
        if chunk.is_some_and(|c| c == b"VP8L") && data.len() >= 25 && data.get(20) == Some(&0x2F) {
            let bits = read_u32_le(data, 21)?;
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            return (w > 0 && h > 0).then_some((w, h, 4));
        }
        if chunk.is_some_and(|c| c == b"VP8 ")
            && data.len() >= 30
            && data.get(23) == Some(&0x9D)
            && data.get(24) == Some(&0x01)
            && data.get(25) == Some(&0x2A)
        {
            let w = (read_u16_le(data, 26)? & 0x3FFF) as u32;
            let h = (read_u16_le(data, 28)? & 0x3FFF) as u32;
            return (w > 0 && h > 0).then_some((w, h, 4));
        }
    }

    // JPEG SOF0/1/2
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
            if marker == 0xD9 || marker == 0xDA || i + 2 > data.len() {
                break;
            }
            let seg_len = usize::from(read_u16_be(data, i)?);
            if matches!(marker, 0xC0..=0xC2) && i + 7 <= data.len() {
                let h = u32::from(read_u16_be(data, i + 3)?);
                let w = u32::from(read_u16_be(data, i + 5)?);
                if w == 0 || h == 0 {
                    return None;
                }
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

fn validate_and_account_image(
    raw_img: &[u8],
    max_texture_res: u32,
    max_tex_dim: &mut u32,
    tex_vram_bytes: &mut u64,
    require_known_format: bool,
) -> Result<(), WorkerError> {
    let Some((w, h, bpp)) = parse_image_dims(raw_img) else {
        if require_known_format {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_UNVERIFIABLE_IMAGE_FORMAT",
                message: "data: URI image format or pixel dimensions could not be verified".into(),
            });
        }
        return Ok(());
    };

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

    *max_tex_dim = (*max_tex_dim).max(w.max(h));
    *tex_vram_bytes =
        tex_vram_bytes.saturating_add(((uncompressed_bytes as f64) * 1.33).round() as u64);
    Ok(())
}

fn decode_bounded_data_uri(uri: &str) -> Result<Vec<u8>, WorkerError> {
    let trimmed = uri.trim();
    if !trimmed.to_ascii_lowercase().starts_with("data:") {
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_EXTERNAL_URI_FORBIDDEN",
            message: format!("external image URI forbidden: {uri}"),
        });
    }

    let Some(comma_idx) = trimmed.find(',') else {
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_DATA_URI_INVALID",
            message: "data: URI missing metadata/payload separator".into(),
        });
    };
    let Some(meta_raw) = trimmed.get(5..comma_idx) else {
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_DATA_URI_INVALID",
            message: "data: URI metadata is out of bounds".into(),
        });
    };
    let meta = meta_raw.to_ascii_lowercase();
    if !meta.split(';').any(|part| part.trim() == "base64") {
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_DATA_URI_INVALID",
            message: "data: URI must use ;base64 encoding".into(),
        });
    }

    let Some(b64_raw) = trimmed.get(comma_idx + 1..) else {
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_DATA_URI_INVALID",
            message: "data: URI payload is out of bounds".into(),
        });
    };
    let b64_payload = b64_raw.trim();
    if b64_payload.is_empty() {
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_DATA_URI_INVALID",
            message: "data: URI payload is empty".into(),
        });
    }
    if b64_payload.len() > MAX_DATA_URI_BASE64_BYTES {
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_DATA_URI_TOO_LARGE",
            message: format!(
                "data: URI base64 payload {} bytes exceeds {} byte limit",
                b64_payload.len(),
                MAX_DATA_URI_BASE64_BYTES
            ),
        });
    }

    base64::engine::general_purpose::STANDARD
        .decode(b64_payload)
        .map_err(|e| WorkerError::SanitizerRejected {
            code: "ERR_DATA_URI_INVALID",
            message: format!("invalid base64 in data: URI: {e}"),
        })
}

fn validate_json_chunk_prelude(json_bytes: &[u8]) -> Result<(), WorkerError> {
    let Some(first_non_whitespace) = json_bytes.iter().find(|b| !b.is_ascii_whitespace()) else {
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_GLTF_JSON_INVALID",
            message: "GLB JSON chunk is empty".into(),
        });
    };
    // glTF JSON documents are always objects. This also prevents the gltf crate
    // from treating a JSON chunk that starts with `glTF` as a nested binary GLB.
    if *first_non_whitespace != b'{' {
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_GLTF_JSON_INVALID",
            message: "GLB JSON chunk must start with a JSON object".into(),
        });
    }

    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for &byte in json_bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > MAX_JSON_NESTING_DEPTH {
                    return Err(WorkerError::SanitizerRejected {
                        code: "ERR_GLTF_JSON_INVALID",
                        message: format!(
                            "GLTF JSON nesting depth exceeds limit of {MAX_JSON_NESTING_DEPTH}"
                        ),
                    });
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

fn contains_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| {
            window
                .iter()
                .zip(needle)
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
        })
}

/// Detects an embedded `data:` URI whose base64 payload alone exceeds the
/// dedicated image data-URI ceiling, so oversized data URIs keep returning the
/// specific `ERR_DATA_URI_TOO_LARGE` rejection even when they sit inside a JSON
/// chunk larger than [`MAX_GLB_JSON_CHUNK_BYTES`].
fn contains_oversized_data_uri(json_bytes: &[u8]) -> bool {
    let mut search_from = 0usize;
    while search_from < json_bytes.len() {
        let Some(search_slice) = json_bytes.get(search_from..) else {
            break;
        };
        let Some(rel) = contains_ascii_case_insensitive(search_slice, b"data:") else {
            break;
        };
        let after_meta = search_from + rel + 5;
        if after_meta >= json_bytes.len() {
            break;
        }
        let Some(after_meta_slice) = json_bytes.get(after_meta..) else {
            break;
        };
        let Some(comma_rel) = after_meta_slice
            .iter()
            .take(512)
            .position(|&b| b == b',')
        else {
            search_from = after_meta;
            continue;
        };
        let payload_start = after_meta + comma_rel + 1;
        let Some(payload_slice) = json_bytes.get(payload_start..) else {
            break;
        };
        let payload_end = payload_slice
            .iter()
            .position(|&b| b == b'"')
            .map(|p| payload_start + p)
            .unwrap_or(json_bytes.len());
        if payload_end.saturating_sub(payload_start) > MAX_DATA_URI_BASE64_BYTES {
            return true;
        }
        search_from = payload_end.max(payload_start);
    }
    false
}

/// Validates GLB/glTF 2.0 bytes on the server, enforcing external URI blocking,
/// bounded base64 `data:` URI image inspection, and decompression bomb protection
/// (`dim <= max_texture_res` and `expansion_ratio <= 50.0`).
pub fn sanitize_glb_bytes(
    bytes: &[u8],
    max_texture_res: u32,
) -> Result<SanitizedAssetMetrics, WorkerError> {
    let (json_bytes, bin_chunk) = extract_glb_chunks(bytes)?;
    if json_bytes.len() > MAX_GLB_JSON_CHUNK_BYTES {
        if contains_oversized_data_uri(json_bytes) {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_DATA_URI_TOO_LARGE",
                message: format!(
                    "data: URI base64 payload exceeds {} byte limit",
                    MAX_DATA_URI_BASE64_BYTES
                ),
            });
        }
        return Err(WorkerError::SanitizerRejected {
            code: "ERR_GLB_JSON_TOO_LARGE",
            message: format!(
                "GLB JSON chunk {} bytes exceeds {} byte limit",
                json_bytes.len(),
                MAX_GLB_JSON_CHUNK_BYTES
            ),
        });
    }
    validate_json_chunk_prelude(json_bytes)?;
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

    // Block all external buffer URIs and enforce bounded data: buffer URIs
    let mut buffer_lengths: Vec<usize> = Vec::with_capacity(doc.buffers().len());
    for buf in doc.buffers() {
        let declared_len = buf.length();
        match buf.source() {
            gltf::buffer::Source::Uri(uri) => {
                if !uri.trim().to_ascii_lowercase().starts_with("data:") {
                    return Err(WorkerError::SanitizerRejected {
                        code: "ERR_EXTERNAL_URI_FORBIDDEN",
                        message: format!("external buffer URI forbidden: {uri}"),
                    });
                }
                if uri.len() > MAX_DATA_BUFFER_URI_BYTES {
                    return Err(WorkerError::SanitizerRejected {
                        code: "ERR_DATA_URI_TOO_LARGE",
                        message: format!(
                            "data: buffer URI {} bytes exceeds {} byte limit",
                            uri.len(),
                            MAX_DATA_BUFFER_URI_BYTES
                        ),
                    });
                }
            }
            gltf::buffer::Source::Bin => {
                let Some(bin) = bin_chunk else {
                    return Err(WorkerError::SanitizerRejected {
                        code: "ERR_GLB_MISSING_BIN_CHUNK",
                        message: "GLB declares a BIN buffer but contains no BIN chunk".into(),
                    });
                };
                if declared_len > bin.len() {
                    return Err(WorkerError::SanitizerRejected {
                        code: "ERR_GLTF_BUFFER_OUT_OF_BOUNDS",
                        message: format!(
                            "GLB buffer declares {declared_len} bytes but BIN chunk contains {} bytes",
                            bin.len()
                        ),
                    });
                }
            }
        }
        buffer_lengths.push(declared_len);
    }

    // Validate bufferView bounds/stride and accessor byte ranges before telemetry.
    for view in doc.views() {
        let buffer_index = view.buffer().index();
        let Some(&declared_len) = buffer_lengths.get(buffer_index) else {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLTF_BUFFER_VIEW_OUT_OF_BOUNDS",
                message: format!("bufferView references missing buffer {buffer_index}"),
            });
        };
        let start = view.offset();
        let Some(end) = start.checked_add(view.length()) else {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLTF_BUFFER_VIEW_OUT_OF_BOUNDS",
                message: "bufferView offset+length overflows address space".into(),
            });
        };
        if end > declared_len {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLTF_BUFFER_VIEW_OUT_OF_BOUNDS",
                message: format!(
                    "bufferView end offset {end} exceeds buffer {buffer_index} length {declared_len}"
                ),
            });
        }
        if let Some(stride) = view.stride() {
            if !(4..=252).contains(&stride) || !stride.is_multiple_of(4) {
                return Err(WorkerError::SanitizerRejected {
                    code: "ERR_GLTF_BUFFER_VIEW_INVALID",
                    message: format!("invalid bufferView byteStride {stride}"),
                });
            }
        }
    }
    for accessor in doc.accessors() {
        let Some(view) = accessor.view() else {
            continue;
        };
        let count = accessor.count();
        let element_size = accessor.size();
        let stride = view.stride().unwrap_or(element_size);
        if count == 0 || stride < element_size {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLTF_ACCESSOR_OUT_OF_BOUNDS",
                message: format!(
                    "accessor count {count}, stride {stride}, element size {element_size} is invalid"
                ),
            });
        }
        let needed = (count - 1)
            .checked_mul(stride)
            .and_then(|span| accessor.offset().checked_add(span))
            .and_then(|end| end.checked_add(element_size))
            .ok_or_else(|| WorkerError::SanitizerRejected {
                code: "ERR_GLTF_ACCESSOR_OUT_OF_BOUNDS",
                message: "accessor byte range overflows address space".into(),
            })?;
        if needed > view.length() {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLTF_ACCESSOR_OUT_OF_BOUNDS",
                message: format!(
                    "accessor byte range {needed} exceeds bufferView length {}",
                    view.length()
                ),
            });
        }
    }

    // Validate image descriptors structurally before `Image::source()` unwraps
    // its optional mimeType/uri fields inside the gltf crate.
    for (index, image) in doc.as_json().images.iter().enumerate() {
        let has_view = image.buffer_view.is_some();
        let has_uri = image.uri.is_some();
        if has_view && has_uri {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLTF_IMAGE_INVALID",
                message: format!("image[{index}] defines both bufferView and uri"),
            });
        }
        if has_view && image.mime_type.is_none() {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLTF_IMAGE_INVALID",
                message: format!("image[{index}] with bufferView is missing mimeType"),
            });
        }
        if !has_view && !has_uri {
            return Err(WorkerError::SanitizerRejected {
                code: "ERR_GLTF_IMAGE_INVALID",
                message: format!("image[{index}] defines neither bufferView nor uri"),
            });
        }
    }

    // Inspect all embedded `bufferView` and `data:` URI textures BEFORE any pixel allocation
    let mut max_tex_dim = 0u32;
    let mut tex_vram_bytes = 0u64;
    for img in doc.images() {
        match img.source() {
            gltf::image::Source::Uri { uri, .. } => {
                let decoded = decode_bounded_data_uri(uri)?;
                validate_and_account_image(
                    &decoded,
                    max_texture_res,
                    &mut max_tex_dim,
                    &mut tex_vram_bytes,
                    true,
                )?;
            }
            gltf::image::Source::View { view, .. } => {
                if !matches!(view.buffer().source(), gltf::buffer::Source::Bin) {
                    return Err(WorkerError::SanitizerRejected {
                        code: "ERR_GLB_CORRUPT_CHUNK",
                        message: "image bufferView must reference the GLB BIN buffer".into(),
                    });
                }
                let Some(bin) = bin_chunk else {
                    return Err(WorkerError::SanitizerRejected {
                        code: "ERR_GLB_MISSING_BIN_CHUNK",
                        message: "image bufferView references missing BIN chunk".into(),
                    });
                };
                let start = view.offset();
                let end = start.saturating_add(view.length());
                let Some(raw_img) = bin.get(start..end) else {
                    return Err(WorkerError::SanitizerRejected {
                        code: "ERR_GLB_CORRUPT_CHUNK",
                        message: "image bufferView exceeds BIN chunk".into(),
                    });
                };
                validate_and_account_image(
                    raw_img,
                    max_texture_res,
                    &mut max_tex_dim,
                    &mut tex_vram_bytes,
                    true,
                )?;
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
                        let blen = idx.count().saturating_mul(idx.size());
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
                        let blen = acc.count().saturating_mul(acc.size());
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

#[cfg(test)]
mod tests {
    use super::*;

    fn make_png(w: u32, h: u32, pad_bytes: usize) -> Vec<u8> {
        let mut png = Vec::new();
        png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&w.to_be_bytes());
        png.extend_from_slice(&h.to_be_bytes());
        png.push(8);
        png.push(6); // RGBA (4 bpp)
        png.push(0);
        png.push(0);
        png.push(0);
        png.extend_from_slice(&0u32.to_be_bytes());
        png.extend(std::iter::repeat_n(0u8, pad_bytes));
        png
    }

    fn make_webp_vp8l(w: u32, h: u32, pad_bytes: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let payload_len = 13 + pad_bytes;
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((payload_len + 4) as u32).to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(b"VP8L");
        out.extend_from_slice(&((5 + pad_bytes) as u32).to_le_bytes());
        out.push(0x2F);
        let bits = ((w - 1) & 0x3FFF) | (((h - 1) & 0x3FFF) << 14);
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend(std::iter::repeat_n(0u8, pad_bytes));
        out
    }

    fn gltf_json_with_image_uri(uri: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "asset": { "version": "2.0" },
            "images": [{ "uri": uri }],
            "textures": [{ "source": 0 }],
            "materials": [{ "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } }]
        }))
        .unwrap()
    }

    fn wrap_glb(json: &[u8], bin: Option<&[u8]>) -> Vec<u8> {
        let mut json_chunk = json.to_vec();
        while !json_chunk.len().is_multiple_of(4) {
            json_chunk.push(b' ');
        }
        let mut bin_chunk = bin.map(|b| b.to_vec()).unwrap_or_default();
        while !bin_chunk.len().is_multiple_of(4) {
            bin_chunk.push(0);
        }
        let total = 12
            + 8
            + json_chunk.len()
            + if bin.is_some() { 8 + bin_chunk.len() } else { 0 };
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(json_chunk.len() as u32).to_le_bytes());
        out.extend_from_slice(&GLB_CHUNK_JSON.to_le_bytes());
        out.extend_from_slice(&json_chunk);
        if bin.is_some() {
            out.extend_from_slice(&(bin_chunk.len() as u32).to_le_bytes());
            out.extend_from_slice(&GLB_CHUNK_BIN.to_le_bytes());
            out.extend_from_slice(&bin_chunk);
        }
        out
    }

    fn gltf_glb_with_image_uri(uri: &str) -> Vec<u8> {
        wrap_glb(&gltf_json_with_image_uri(uri), None)
    }

    #[test]
    fn data_uri_valid_png_and_webp_compute_dims_and_vram() {
        // 512x512x4 = 1,048,576 uncompressed; compressed 32,768 -> ratio 32:1 (<= 50:1)
        let png = make_png(512, 512, 32_768);
        let b64_png = base64::engine::general_purpose::STANDARD.encode(&png);
        let gltf_png = gltf_glb_with_image_uri(&format!("data:image/png;base64,{b64_png}"));
        let metrics_png = sanitize_glb_bytes(&gltf_png, 2048).expect("valid PNG data URI passes");
        assert_eq!(metrics_png.max_texture_dimension, 512);
        assert!(metrics_png.estimated_vram_mb > 1.0);

        let webp = make_webp_vp8l(256, 256, 8_192);
        let b64_webp = base64::engine::general_purpose::STANDARD.encode(&webp);
        let gltf_webp = gltf_glb_with_image_uri(&format!("data:image/webp;base64,{b64_webp}"));
        let metrics_webp =
            sanitize_glb_bytes(&gltf_webp, 2048).expect("valid WebP VP8L data URI passes");
        assert_eq!(metrics_webp.max_texture_dimension, 256);
        assert!(metrics_webp.estimated_vram_mb > 0.2);
    }

    #[test]
    fn data_uri_exceeding_max_texture_res_and_decompression_bomb_are_rejected() {
        // Dimension exceeds max_texture_res (4096 > 2048)
        let oversized_png = make_png(4096, 2048, 800_000);
        let b64_over = base64::engine::general_purpose::STANDARD.encode(&oversized_png);
        let gltf_over = gltf_glb_with_image_uri(&format!("data:image/png;base64,{b64_over}"));
        let err = sanitize_glb_bytes(&gltf_over, 2048).unwrap_err();
        match err {
            WorkerError::SanitizerRejected { code, .. } => {
                assert_eq!(code, "ERR_TEXTURE_DIM_EXCEEDS_MAX")
            }
            other => panic!("expected ERR_TEXTURE_DIM_EXCEEDS_MAX, got {other:?}"),
        }

        // Decompression bomb via data: URI (2048x2048x4 = 16 MiB compressed in only 128 bytes)
        let bomb_png = make_png(2048, 2048, 95);
        let b64_bomb = base64::engine::general_purpose::STANDARD.encode(&bomb_png);
        let gltf_bomb = gltf_glb_with_image_uri(&format!("data:image/png;base64,{b64_bomb}"));
        let err_bomb = sanitize_glb_bytes(&gltf_bomb, 2048).unwrap_err();
        match err_bomb {
            WorkerError::SanitizerRejected { code, .. } => {
                assert_eq!(code, "ERR_DECOMPRESSION_BOMB")
            }
            other => panic!("expected ERR_DECOMPRESSION_BOMB, got {other:?}"),
        }
    }

    #[test]
    fn data_uri_corrupt_unverifiable_and_oversized_base64_are_rejected() {
        // Corrupt base64
        let gltf_bad_b64 = gltf_glb_with_image_uri("data:image/png;base64,!!!not-base64!!!");
        let err1 = sanitize_glb_bytes(&gltf_bad_b64, 2048).unwrap_err();
        match err1 {
            WorkerError::SanitizerRejected { code, .. } => assert_eq!(code, "ERR_DATA_URI_INVALID"),
            other => panic!("expected ERR_DATA_URI_INVALID, got {other:?}"),
        }

        // Valid base64 but unverifiable image format
        let bogus = base64::engine::general_purpose::STANDARD.encode(b"NOT_A_REAL_IMAGE_FORMAT");
        let gltf_bogus = gltf_glb_with_image_uri(&format!("data:image/png;base64,{bogus}"));
        let err2 = sanitize_glb_bytes(&gltf_bogus, 2048).unwrap_err();
        match err2 {
            WorkerError::SanitizerRejected { code, .. } => {
                assert_eq!(code, "ERR_UNVERIFIABLE_IMAGE_FORMAT")
            }
            other => panic!("expected ERR_UNVERIFIABLE_IMAGE_FORMAT, got {other:?}"),
        }

        // Base64 length exceeding MAX_DATA_URI_BASE64_BYTES rejected BEFORE decoding
        let oversized_uri = format!(
            "data:image/png;base64,{}",
            "A".repeat(MAX_DATA_URI_BASE64_BYTES + 4)
        );
        let gltf_too_large = gltf_glb_with_image_uri(&oversized_uri);
        let err3 = sanitize_glb_bytes(&gltf_too_large, 2048).unwrap_err();
        match err3 {
            WorkerError::SanitizerRejected { code, .. } => {
                assert_eq!(code, "ERR_DATA_URI_TOO_LARGE")
            }
            other => panic!("expected ERR_DATA_URI_TOO_LARGE, got {other:?}"),
        }
    }

    #[test]
    fn rejects_non_glb_json_upload_and_missing_bin_chunk() {
        let raw_json = gltf_json_with_image_uri("data:image/png;base64,AAAA");
        let err = sanitize_glb_bytes(&raw_json, 2048).unwrap_err();
        match err {
            WorkerError::SanitizerRejected { code, .. } => {
                assert_eq!(code, "ERR_GLB_HEADER_INVALID")
            }
            other => panic!("expected ERR_GLB_HEADER_INVALID, got {other:?}"),
        }

        // Leading whitespace before raw JSON is still rejected as non-GLB.
        let mut padded_raw_json = b"  \n\t".to_vec();
        padded_raw_json.extend_from_slice(&raw_json);
        let err_ws = sanitize_glb_bytes(&padded_raw_json, 2048).unwrap_err();
        match err_ws {
            WorkerError::SanitizerRejected { code, .. } => {
                assert_eq!(code, "ERR_GLB_HEADER_INVALID")
            }
            other => panic!("expected ERR_GLB_HEADER_INVALID, got {other:?}"),
        }

        // GLB whose image bufferView references a missing BIN chunk is rejected.
        let json = serde_json::to_vec(&serde_json::json!({
            "asset": { "version": "2.0" },
            "buffers": [{ "byteLength": 16 }],
            "bufferViews": [{ "buffer": 0, "byteOffset": 0, "byteLength": 16 }],
            "images": [{ "bufferView": 0, "mimeType": "image/png" }],
            "textures": [{ "source": 0 }],
            "materials": [{ "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } }]
        }))
        .unwrap();
        let missing_bin_glb = wrap_glb(&json, None);
        let err_bin = sanitize_glb_bytes(&missing_bin_glb, 2048).unwrap_err();
        match err_bin {
            WorkerError::SanitizerRejected { code, .. } => {
                assert_eq!(code, "ERR_GLB_MISSING_BIN_CHUNK")
            }
            other => panic!("expected ERR_GLB_MISSING_BIN_CHUNK, got {other:?}"),
        }
    }

    #[test]
    fn rejects_oversized_glb_json_chunk_before_gltf_parser() {
        let oversized_json = vec![b' '; MAX_GLB_JSON_CHUNK_BYTES + 4];
        let glb = wrap_glb(&oversized_json, None);
        let err = sanitize_glb_bytes(&glb, 2048).unwrap_err();
        match err {
            WorkerError::SanitizerRejected { code, .. } => {
                assert_eq!(code, "ERR_GLB_JSON_TOO_LARGE")
            }
            other => panic!("expected ERR_GLB_JSON_TOO_LARGE, got {other:?}"),
        }
    }

    #[test]
    fn rejects_truncated_chunk_header_after_valid_json_chunk() {
        let mut glb = Vec::new();
        glb.extend_from_slice(&GLB_MAGIC.to_le_bytes());
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&28u32.to_le_bytes());
        glb.extend_from_slice(&4u32.to_le_bytes());
        glb.extend_from_slice(&GLB_CHUNK_JSON.to_le_bytes());
        glb.extend_from_slice(b"{}  ");
        glb.extend_from_slice(&[0u8; 4]);
        let err = sanitize_glb_bytes(&glb, 2048).unwrap_err();
        match err {
            WorkerError::SanitizerRejected { code, .. } => {
                assert_eq!(code, "ERR_GLB_CORRUPT_CHUNK")
            }
            other => panic!("expected ERR_GLB_CORRUPT_CHUNK, got {other:?}"),
        }
    }

    #[test]
    fn rejects_unknown_or_obfuscated_image_format_inside_glb_bin_view() {
        let bogus_img = b"NOT_A_REAL_IMAGE_FORMAT_OBFUSCATED";
        let json = serde_json::to_vec(&serde_json::json!({
            "asset": { "version": "2.0" },
            "buffers": [{ "byteLength": bogus_img.len() }],
            "bufferViews": [{ "buffer": 0, "byteOffset": 0, "byteLength": bogus_img.len() }],
            "images": [{ "bufferView": 0, "mimeType": "image/png" }],
            "textures": [{ "source": 0 }],
            "materials": [{ "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } }]
        }))
        .unwrap();
        let glb = wrap_glb(&json, Some(bogus_img));
        let err = sanitize_glb_bytes(&glb, 2048).unwrap_err();
        match err {
            WorkerError::SanitizerRejected { code, .. } => {
                assert_eq!(code, "ERR_UNVERIFIABLE_IMAGE_FORMAT")
            }
            other => panic!("expected ERR_UNVERIFIABLE_IMAGE_FORMAT, got {other:?}"),
        }
    }
}
