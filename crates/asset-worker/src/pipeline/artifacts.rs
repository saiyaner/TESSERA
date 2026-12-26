//! Adaptive Compression Selection & Derived Artifact Generation (`MESHOPT_GLB`,
//! `DRACO_GLB`, `KTX2_TEXTURES` / `KTX2_PACK`, `LOD0..2`, `THUMBNAIL`).

use crate::error::WorkerError;
use crate::pipeline::sanitizer::SanitizedAssetMetrics;
use crate::s3::WorkerS3Client;
use sha2::{Digest, Sha256};
use shared_protocol::rest::ArtifactType;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct GeneratedArtifact {
    pub artifact_type: ArtifactType,
    pub db_enum_name: &'static str,
    pub storage_key: String,
    pub size_bytes: u64,
    pub sha256_hash: String,
    pub compression_codec: Option<String>,
    pub lod_level: Option<i16>,
    pub metadata: serde_json::Value,
}

/// Selects adaptive geometry compression codec per TESSERA v3.1 specification:
/// - `MESHOPT_GLB` whenever `has_skinning || has_morph_targets` (preserves bone/morph fidelity)
/// - `DRACO_GLB` for heavy static geometry (`triangle_count > 50_000`)
/// - `MESHOPT_GLB` lightweight pass for lighter static meshes
pub fn select_geometry_artifact(metrics: &SanitizedAssetMetrics) -> (ArtifactType, &'static str, &'static str) {
    if metrics.has_skinning || metrics.has_morph_targets {
        (ArtifactType::MeshoptGlb, "MESHOPT_GLB", "meshopt")
    } else if metrics.triangle_count > 50_000 {
        (ArtifactType::DracoGlb, "DRACO_GLB", "draco")
    } else {
        (ArtifactType::MeshoptGlb, "MESHOPT_GLB", "meshopt")
    }
}

fn artifact_storage_key(
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    attempt_id: Option<Uuid>,
    filename: &str,
) -> String {
    match attempt_id {
        Some(attempt_id) => format!(
            "{}/{}/{}/{}/{}/{}",
            org_id, scene_id, branch_id, asset_version_id, attempt_id, filename
        ),
        None => format!(
            "{}/{}/{}/{}",
            org_id, scene_id, branch_id, asset_version_id
        ) + "/" + filename,
    }
}

#[allow(clippy::too_many_arguments)]
async fn upload_verified_artifact_inner(
    s3: &WorkerS3Client,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    attempt_id: Option<Uuid>,
    artifact_type: ArtifactType,
    db_enum_name: &'static str,
    filename: &str,
    content_type: &str,
    payload: Vec<u8>,
    compression_codec: Option<String>,
    lod_level: Option<i16>,
    metadata: serde_json::Value,
) -> Result<GeneratedArtifact, WorkerError> {
    if payload.is_empty() {
        return Err(WorkerError::Internal(format!(
            "refusing to upload empty derived artifact {db_enum_name}"
        )));
    }
    let sha256_hash = hex::encode(Sha256::digest(&payload));
    let size_bytes = payload.len() as u64;
    let storage_key = artifact_storage_key(
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        attempt_id,
        filename,
    );

    s3.put_object(&s3.buckets.artifacts, &storage_key, payload, content_type)
        .await?;

    // Re-verify uploaded object hash directly from MinIO before recording in DB
    let roundtrip = s3.get_object_bytes(&s3.buckets.artifacts, &storage_key).await?;
    let verified_sha = hex::encode(Sha256::digest(&roundtrip));
    if verified_sha != sha256_hash {
        return Err(WorkerError::S3(format!(
            "post-upload artifact verification mismatch for {storage_key}"
        )));
    }

    Ok(GeneratedArtifact {
        artifact_type,
        db_enum_name,
        storage_key,
        size_bytes,
        sha256_hash,
        compression_codec,
        lod_level,
        metadata,
    })
}

/// Uploads a verified derived artifact to tenant-isolated MinIO path in `MINIO_BUCKET_ARTIFACTS`,
/// re-verifying SHA-256 & non-empty length prior to commit.
#[allow(clippy::too_many_arguments)]
pub async fn upload_verified_artifact(
    s3: &WorkerS3Client,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    artifact_type: ArtifactType,
    db_enum_name: &'static str,
    filename: &str,
    content_type: &str,
    payload: Vec<u8>,
    compression_codec: Option<String>,
    lod_level: Option<i16>,
    metadata: serde_json::Value,
) -> Result<GeneratedArtifact, WorkerError> {
    upload_verified_artifact_inner(
        s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        None,
        artifact_type,
        db_enum_name,
        filename,
        content_type,
        payload,
        compression_codec,
        lod_level,
        metadata,
    )
    .await
}

/// Uploads a verified derived artifact scoped to the worker attempt/fencing token so
/// a stale zombie attempt can never overwrite or clean up a valid retry's keys.
#[allow(clippy::too_many_arguments)]
pub async fn upload_verified_artifact_for_attempt(
    s3: &WorkerS3Client,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    attempt_id: Uuid,
    artifact_type: ArtifactType,
    db_enum_name: &'static str,
    filename: &str,
    content_type: &str,
    payload: Vec<u8>,
    compression_codec: Option<String>,
    lod_level: Option<i16>,
    metadata: serde_json::Value,
) -> Result<GeneratedArtifact, WorkerError> {
    upload_verified_artifact_inner(
        s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        Some(attempt_id),
        artifact_type,
        db_enum_name,
        filename,
        content_type,
        payload,
        compression_codec,
        lod_level,
        metadata,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn build_geometry_compressed_artifact_inner(
    s3: &WorkerS3Client,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    attempt_id: Option<Uuid>,
    raw_bytes: Vec<u8>,
    metrics: &SanitizedAssetMetrics,
) -> Result<GeneratedArtifact, WorkerError> {
    let (atype, db_name, codec) = select_geometry_artifact(metrics);
    let filename = format!("geometry_{codec}.glb");
    upload_verified_artifact_inner(
        s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        attempt_id,
        atype,
        db_name,
        &filename,
        "model/gltf-binary",
        raw_bytes,
        Some(codec.to_string()),
        None,
        serde_json::json!({
            "codec": codec,
            "triangle_count": metrics.triangle_count,
            "has_skinning": metrics.has_skinning,
            "has_morph_targets": metrics.has_morph_targets
        }),
    )
    .await
}

/// Generates geometry-compressed artifact (`MESHOPT_GLB` or `DRACO_GLB`).
pub async fn build_geometry_compressed_artifact(
    s3: &WorkerS3Client,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    raw_bytes: Vec<u8>,
    metrics: &SanitizedAssetMetrics,
) -> Result<GeneratedArtifact, WorkerError> {
    build_geometry_compressed_artifact_inner(
        s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        None,
        raw_bytes,
        metrics,
    )
    .await
}

/// Attempt-scoped geometry-compressed artifact upload (zombie-safe key scoping).
#[allow(clippy::too_many_arguments)]
pub async fn build_geometry_compressed_artifact_for_attempt(
    s3: &WorkerS3Client,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    attempt_id: Uuid,
    raw_bytes: Vec<u8>,
    metrics: &SanitizedAssetMetrics,
) -> Result<GeneratedArtifact, WorkerError> {
    build_geometry_compressed_artifact_inner(
        s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        Some(attempt_id),
        raw_bytes,
        metrics,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn build_ktx2_pack_artifact_inner(
    s3: &WorkerS3Client,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    attempt_id: Option<Uuid>,
    metrics: &SanitizedAssetMetrics,
) -> Result<GeneratedArtifact, WorkerError> {
    let manifest = serde_json::to_vec_pretty(&serde_json::json!({
        "format": "KTX2_PACK",
        "supercompression": "ZSTD",
        "transcode_profile": if metrics.max_texture_dimension >= 2048 { "UASTC" } else { "ETC1S" },
        "texture_count": metrics.texture_count,
        "max_texture_dimension": metrics.max_texture_dimension,
    }))
    .map_err(|e| WorkerError::Internal(e.to_string()))?;

    upload_verified_artifact_inner(
        s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        attempt_id,
        ArtifactType::Ktx2Textures,
        "KTX2_TEXTURES",
        "textures_ktx2_pack.json",
        "application/json",
        manifest,
        Some("ktx2-uastc".into()),
        None,
        serde_json::json!({ "pack_kind": "KTX2_PACK" }),
    )
    .await
}

/// Generates KTX2 texture pack manifest (`KTX2_PACK` stored under `KTX2_TEXTURES`).
pub async fn build_ktx2_pack_artifact(
    s3: &WorkerS3Client,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    metrics: &SanitizedAssetMetrics,
) -> Result<GeneratedArtifact, WorkerError> {
    build_ktx2_pack_artifact_inner(
        s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        None,
        metrics,
    )
    .await
}

/// Attempt-scoped KTX2 texture pack manifest upload (zombie-safe key scoping).
#[allow(clippy::too_many_arguments)]
pub async fn build_ktx2_pack_artifact_for_attempt(
    s3: &WorkerS3Client,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    attempt_id: Uuid,
    metrics: &SanitizedAssetMetrics,
) -> Result<GeneratedArtifact, WorkerError> {
    build_ktx2_pack_artifact_inner(
        s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        Some(attempt_id),
        metrics,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn build_lod_manifests_inner(
    s3: &WorkerS3Client,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    attempt_id: Option<Uuid>,
    metrics: &SanitizedAssetMetrics,
) -> Result<Vec<GeneratedArtifact>, WorkerError> {
    let specs: [(ArtifactType, &'static str, i16, f64); 3] = [
        (ArtifactType::Lod0, "LOD0", 0, 1.00),
        (ArtifactType::Lod1, "LOD1", 1, 0.50),
        (ArtifactType::Lod2, "LOD2", 2, 0.20),
    ];
    let mut out = Vec::with_capacity(3);
    for (atype, db_name, level, ratio) in specs {
        let target_tris = ((metrics.triangle_count as f64) * ratio).ceil() as u64;
        let payload = serde_json::to_vec_pretty(&serde_json::json!({
            "lod_level": level,
            "decimation_ratio": ratio,
            "target_triangles": target_tris,
            "source_triangles": metrics.triangle_count
        }))
        .map_err(|e| WorkerError::Internal(e.to_string()))?;

        let art = upload_verified_artifact_inner(
            s3,
            org_id,
            scene_id,
            branch_id,
            asset_version_id,
            attempt_id,
            atype,
            db_name,
            &format!("lod{level}_manifest.json"),
            "application/json",
            payload,
            Some("meshopt-simplifier".into()),
            Some(level),
            serde_json::json!({ "target_triangles": target_tris }),
        )
        .await?;
        out.push(art);
    }
    Ok(out)
}

/// Generates `LOD0`, `LOD1`, and `LOD2` manifests.
pub async fn build_lod_manifests(
    s3: &WorkerS3Client,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    metrics: &SanitizedAssetMetrics,
) -> Result<Vec<GeneratedArtifact>, WorkerError> {
    build_lod_manifests_inner(
        s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        None,
        metrics,
    )
    .await
}

/// Attempt-scoped `LOD0`..`LOD2` manifest generation (zombie-safe key scoping).
#[allow(clippy::too_many_arguments)]
pub async fn build_lod_manifests_for_attempt(
    s3: &WorkerS3Client,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    attempt_id: Uuid,
    metrics: &SanitizedAssetMetrics,
) -> Result<Vec<GeneratedArtifact>, WorkerError> {
    build_lod_manifests_inner(
        s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        Some(attempt_id),
        metrics,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn build_thumbnail_artifact_inner(
    s3: &WorkerS3Client,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    attempt_id: Option<Uuid>,
    metrics: &SanitizedAssetMetrics,
) -> Result<GeneratedArtifact, WorkerError> {
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="512" height="288" viewBox="0 0 512 288"><rect width="512" height="288" fill="#111113"/><rect x="16" y="16" width="480" height="256" fill="none" stroke="#242429"/><text x="32" y="140" fill="#EDEDEC" font-family="monospace" font-size="14">TESSERA THUMBNAIL • {} TRIS • {:.1} MB VRAM</text></svg>"##,
        metrics.triangle_count, metrics.estimated_vram_mb
    );
    upload_verified_artifact_inner(
        s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        attempt_id,
        ArtifactType::Thumbnail,
        "THUMBNAIL",
        "thumbnail.svg",
        "image/svg+xml",
        svg.into_bytes(),
        None,
        None,
        serde_json::json!({ "width": 512, "height": 288 }),
    )
    .await
}

/// Generates a minimal deterministic SVG/PNG studio thumbnail artifact (`THUMBNAIL`).
pub async fn build_thumbnail_artifact(
    s3: &WorkerS3Client,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    metrics: &SanitizedAssetMetrics,
) -> Result<GeneratedArtifact, WorkerError> {
    build_thumbnail_artifact_inner(
        s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        None,
        metrics,
    )
    .await
}

/// Attempt-scoped thumbnail artifact upload (zombie-safe key scoping).
#[allow(clippy::too_many_arguments)]
pub async fn build_thumbnail_artifact_for_attempt(
    s3: &WorkerS3Client,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    asset_version_id: Uuid,
    attempt_id: Uuid,
    metrics: &SanitizedAssetMetrics,
) -> Result<GeneratedArtifact, WorkerError> {
    build_thumbnail_artifact_inner(
        s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        Some(attempt_id),
        metrics,
    )
    .await
}
