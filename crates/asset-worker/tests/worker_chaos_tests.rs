//! Wave 11 chaos suite for `asset-worker` zombie lease/attempt key isolation,
//! WORM Ed25519 checkpoint domain separation, and malformed GLB sanitization.
//!
//! 100% non-DB: zero PostgreSQL and zero Redis. The artifact key-isolation test
//! uses an in-process loopback TCP mock of the S3 object API so every upload,
//! round-trip verification, stale cleanup, and retry read is executed against
//! real `WorkerS3Client` code paths in memory.

use asset_worker::error::WorkerError;
use asset_worker::pipeline::artifacts::{
    build_geometry_compressed_artifact_for_attempt, build_ktx2_pack_artifact_for_attempt,
    build_lod_manifests_for_attempt, build_thumbnail_artifact_for_attempt,
    upload_verified_artifact, upload_verified_artifact_for_attempt,
};
use asset_worker::pipeline::sanitizer::{
    sanitize_glb_bytes, SanitizedAssetMetrics, GLB_CHUNK_BIN, GLB_CHUNK_JSON, GLB_MAGIC,
    MAX_GLB_JSON_CHUNK_BYTES,
};
use asset_worker::reapers::{
    compute_merkle_root_hex, load_worm_signing_key_from_values, load_worm_signing_key_with_policy,
    parse_ed25519_private_key, sign_worm_checkpoint, worm_signature_payload,
};
use asset_worker::s3::{WorkerS3Buckets, WorkerS3Client};
use asset_worker::worker::is_terminal_execution_error;
use base64::Engine as _;
use ed25519_dalek::{Signature, SigningKey};
use serde_json::json;
use shared_protocol::rest::ArtifactType;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

// =============================================================================
// 1. Zombie worker attempt-scoped S3 key isolation (in-process mock S3)
// =============================================================================

struct MockS3 {
    endpoint: String,
    objects: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    accept_task: tokio::task::JoinHandle<()>,
}

impl MockS3 {
    fn stored_paths(&self) -> BTreeSet<String> {
        self.objects
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .keys()
            .cloned()
            .collect()
    }
}

impl Drop for MockS3 {
    fn drop(&mut self) {
        self.accept_task.abort();
    }
}

async fn handle_mock_s3_connection(
    mut socket: TcpStream,
    objects: &Arc<Mutex<HashMap<String, Vec<u8>>>>,
) {
    let mut buffer = Vec::with_capacity(2048);
    let mut chunk = [0_u8; 2048];
    let header_end = loop {
        let read = match socket.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(pos) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos;
        }
        if buffer.len() > 64 * 1024 {
            return;
        }
    };
    let header_text = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = header_text.split("\r\n");
    let Some(request_line) = lines.next() else {
        return;
    };
    let mut parts = request_line.split_whitespace();
    let Some(method) = parts.next() else {
        return;
    };
    let Some(target) = parts.next() else {
        return;
    };
    let mut content_length = 0_usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse::<usize>().unwrap_or(0);
            }
        }
    }
    let mut body = buffer[header_end + 4..].to_vec();
    while body.len() < content_length {
        let read = match socket.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);
    let path = target.to_string();
    let (status, response_body) = match method {
        "PUT" => {
            objects
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(path, body);
            ("200 OK", Vec::new())
        }
        "GET" => {
            let found = objects
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&path)
                .cloned();
            match found {
                Some(data) => ("200 OK", data),
                None => ("404 Not Found", Vec::new()),
            }
        }
        "DELETE" => {
            objects
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&path);
            ("204 No Content", Vec::new())
        }
        "HEAD" => {
            let exists = objects
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains_key(&path);
            if exists {
                ("200 OK", Vec::new())
            } else {
                ("404 Not Found", Vec::new())
            }
        }
        _ => ("405 Method Not Allowed", Vec::new()),
    };
    let body_len = response_body.len();
    let mut response =
        format!("HTTP/1.1 {status}\r\nContent-Length: {body_len}\r\nConnection: close\r\n\r\n")
            .into_bytes();
    response.extend_from_slice(&response_body);
    let _ = socket.write_all(&response).await;
    let _ = socket.flush().await;
}

async fn start_mock_s3() -> MockS3 {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback mock S3");
    let addr = listener.local_addr().expect("mock S3 local addr");
    let objects = Arc::new(Mutex::new(HashMap::new()));
    let objects_bg = Arc::clone(&objects);
    let accept_task = tokio::spawn(async move {
        loop {
            let (socket, _) = match listener.accept().await {
                Ok(pair) => pair,
                Err(_) => break,
            };
            let objects = Arc::clone(&objects_bg);
            tokio::spawn(async move {
                handle_mock_s3_connection(socket, &objects).await;
            });
        }
    });
    MockS3 {
        endpoint: format!("http://{addr}"),
        objects,
        accept_task,
    }
}

fn mock_client(mock: &MockS3) -> WorkerS3Client {
    WorkerS3Client::new(
        mock.endpoint.clone(),
        "test-access-key",
        "test-secret-key",
        WorkerS3Buckets {
            raw: "raw".to_string(),
            artifacts: "artifacts".to_string(),
            worm: "worm".to_string(),
        },
    )
    .expect("construct WorkerS3Client")
}

fn test_metrics() -> SanitizedAssetMetrics {
    SanitizedAssetMetrics {
        triangle_count: 1_200,
        vertex_count: 3_600,
        draw_calls: 2,
        max_texture_dimension: 512,
        estimated_vram_mb: 1.5,
        has_skinning: false,
        has_morph_targets: false,
        texture_count: 1,
    }
}

#[tokio::test]
async fn zombie_worker_attempt_keys_are_disjoint_and_stale_cleanup_cannot_touch_retry() {
    let mock = start_mock_s3().await;
    let s3 = mock_client(&mock);
    let org_id = Uuid::from_u128(0x1111_0000_0000_0000_0000_0000_0000_0001);
    let scene_id = Uuid::from_u128(0x2222_0000_0000_0000_0000_0000_0000_0002);
    let branch_id = Uuid::from_u128(0x3333_0000_0000_0000_0000_0000_0000_0003);
    let asset_version_id = Uuid::from_u128(0x4444_0000_0000_0000_0000_0000_0000_0004);
    let zombie_attempt = Uuid::from_u128(0xAAAA_0000_0000_0000_0000_0000_0000_0001);
    let retry_attempt = Uuid::from_u128(0xBBBB_0000_0000_0000_0000_0000_0000_0002);
    assert_ne!(zombie_attempt, retry_attempt);
    let metrics = test_metrics();

    // Zombie attempt generates every derived artifact family under its attempt prefix.
    let zombie_geometry = build_geometry_compressed_artifact_for_attempt(
        &s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        zombie_attempt,
        vec![0x11_u8; 256],
        &metrics,
    )
    .await
    .expect("zombie geometry upload");
    let zombie_ktx2 = build_ktx2_pack_artifact_for_attempt(
        &s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        zombie_attempt,
        &metrics,
    )
    .await
    .expect("zombie ktx2 upload");
    let zombie_lods = build_lod_manifests_for_attempt(
        &s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        zombie_attempt,
        &metrics,
    )
    .await
    .expect("zombie lod uploads");
    let zombie_thumbnail = build_thumbnail_artifact_for_attempt(
        &s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        zombie_attempt,
        &metrics,
    )
    .await
    .expect("zombie thumbnail upload");
    let zombie_custom = upload_verified_artifact_for_attempt(
        &s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        zombie_attempt,
        ArtifactType::MeshoptGlb,
        "MESHOPT_GLB",
        "custom_zombie.bin",
        "application/octet-stream",
        vec![9, 8, 7],
        None,
        None,
        json!({ "attempt": "zombie" }),
    )
    .await
    .expect("zombie custom upload");

    assert_eq!(zombie_geometry.artifact_type, ArtifactType::MeshoptGlb);
    assert_eq!(zombie_geometry.db_enum_name, "MESHOPT_GLB");
    assert_eq!(zombie_ktx2.artifact_type, ArtifactType::Ktx2Textures);
    assert_eq!(zombie_lods.len(), 3);
    assert_eq!(
        zombie_lods
            .iter()
            .map(|lod| lod.lod_level)
            .collect::<Vec<_>>(),
        vec![Some(0), Some(1), Some(2)]
    );
    assert_eq!(zombie_thumbnail.artifact_type, ArtifactType::Thumbnail);

    let mut zombie_keys: BTreeSet<String> = BTreeSet::new();
    for artifact in [
        zombie_geometry,
        zombie_ktx2,
        zombie_thumbnail,
        zombie_custom,
    ] {
        zombie_keys.insert(artifact.storage_key);
    }
    for lod in &zombie_lods {
        zombie_keys.insert(lod.storage_key.clone());
    }
    assert_eq!(zombie_keys.len(), 7);
    let zombie_prefix =
        format!("{org_id}/{scene_id}/{branch_id}/{asset_version_id}/{zombie_attempt}/");
    let zombie_attempt_str = zombie_attempt.to_string();
    let retry_attempt_str = retry_attempt.to_string();
    for key in &zombie_keys {
        assert!(
            key.starts_with(&zombie_prefix),
            "zombie key {key} must carry attempt-scoped prefix {zombie_prefix}"
        );
        assert_eq!(key.split('/').count(), 6);
        assert_eq!(key.split('/').nth(4), Some(zombie_attempt_str.as_str()));
        assert!(!key.contains(&retry_attempt_str));
    }

    // Valid retry attempt produces the exact same artifact family under a disjoint prefix.
    let retry_geometry_payload = vec![0x22_u8; 320];
    let retry_geometry = build_geometry_compressed_artifact_for_attempt(
        &s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        retry_attempt,
        retry_geometry_payload.clone(),
        &metrics,
    )
    .await
    .expect("retry geometry upload");
    let retry_ktx2 = build_ktx2_pack_artifact_for_attempt(
        &s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        retry_attempt,
        &metrics,
    )
    .await
    .expect("retry ktx2 upload");
    let retry_lods = build_lod_manifests_for_attempt(
        &s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        retry_attempt,
        &metrics,
    )
    .await
    .expect("retry lod uploads");
    let retry_thumbnail = build_thumbnail_artifact_for_attempt(
        &s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        retry_attempt,
        &metrics,
    )
    .await
    .expect("retry thumbnail upload");
    let retry_custom = upload_verified_artifact_for_attempt(
        &s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        retry_attempt,
        ArtifactType::MeshoptGlb,
        "MESHOPT_GLB",
        "custom_retry.bin",
        "application/octet-stream",
        vec![10, 20, 30],
        None,
        None,
        json!({ "attempt": "retry" }),
    )
    .await
    .expect("retry custom upload");

    let retry_geometry_key = retry_geometry.storage_key.clone();
    let mut retry_keys: BTreeSet<String> = BTreeSet::new();
    for artifact in [retry_geometry, retry_ktx2, retry_thumbnail, retry_custom] {
        retry_keys.insert(artifact.storage_key);
    }
    for lod in &retry_lods {
        retry_keys.insert(lod.storage_key.clone());
    }
    assert_eq!(retry_keys.len(), 7);
    let retry_prefix =
        format!("{org_id}/{scene_id}/{branch_id}/{asset_version_id}/{retry_attempt}/");
    assert_ne!(zombie_prefix, retry_prefix);
    for key in &retry_keys {
        assert!(key.starts_with(&retry_prefix));
        assert_eq!(key.split('/').count(), 6);
        assert_eq!(key.split('/').nth(4), Some(retry_attempt_str.as_str()));
        assert!(!key.contains(&zombie_attempt_str));
    }
    assert!(
        zombie_keys.is_disjoint(&retry_keys),
        "two attempts for the same job must have disjoint artifact keys"
    );

    // Unscoped/legacy keys stay outside both attempt namespaces.
    let legacy = upload_verified_artifact(
        &s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        ArtifactType::MeshoptGlb,
        "MESHOPT_GLB",
        "legacy_unscoped.bin",
        "application/octet-stream",
        vec![1, 2, 3, 4],
        None,
        None,
        json!({}),
    )
    .await
    .expect("legacy unscoped upload");
    assert_eq!(
        legacy.storage_key,
        format!("{org_id}/{scene_id}/{branch_id}/{asset_version_id}/legacy_unscoped.bin")
    );
    assert!(!zombie_keys.contains(&legacy.storage_key));
    assert!(!retry_keys.contains(&legacy.storage_key));

    // Empty artifact upload must be rejected before any S3 PUT/GET.
    let empty_err = upload_verified_artifact_for_attempt(
        &s3,
        org_id,
        scene_id,
        branch_id,
        asset_version_id,
        zombie_attempt,
        ArtifactType::Thumbnail,
        "THUMBNAIL",
        "empty_never_uploaded.bin",
        "application/octet-stream",
        Vec::new(),
        None,
        None,
        json!({}),
    )
    .await
    .expect_err("empty artifact must be rejected");
    match empty_err {
        WorkerError::Internal(message) => {
            assert!(message.contains("refusing to upload empty derived artifact"));
        }
        other => panic!("expected Internal error for empty artifact, got {other:?}"),
    }
    let stored_before_cleanup = mock.stored_paths();
    assert!(!stored_before_cleanup
        .iter()
        .any(|path| path.ends_with("empty_never_uploaded.bin")));

    // Stale zombie cleanup deletes ONLY zombie keys; every retry artifact remains intact.
    for key in &zombie_keys {
        s3.delete_object(&s3.buckets.artifacts, key)
            .await
            .expect("stale key cleanup");
    }
    let stored_after_cleanup = mock.stored_paths();
    for key in &zombie_keys {
        let path = format!("/{}/{key}", s3.buckets.artifacts);
        assert!(
            !stored_after_cleanup.contains(&path),
            "stale cleanup should remove {path}"
        );
    }
    for key in &retry_keys {
        let path = format!("/{}/{key}", s3.buckets.artifacts);
        assert!(
            stored_after_cleanup.contains(&path),
            "stale cleanup must never delete valid retry artifact {path}"
        );
        let bytes = s3
            .get_object_bytes(&s3.buckets.artifacts, key)
            .await
            .unwrap_or_else(|err| {
                panic!("retry artifact {key} unreadable after stale cleanup: {err}")
            });
        assert!(!bytes.is_empty());
    }
    let retry_geometry_bytes = s3
        .get_object_bytes(&s3.buckets.artifacts, &retry_geometry_key)
        .await
        .expect("retry geometry still readable");
    assert_eq!(retry_geometry_bytes, retry_geometry_payload);
    // Legacy object is also untouched by zombie cleanup.
    let legacy_path = format!(
        "/{}/{legacy_key}",
        s3.buckets.artifacts,
        legacy_key = legacy.storage_key
    );
    assert!(stored_after_cleanup.contains(&legacy_path));

    // Zombie fencing semantics at the classification layer: zombie rejections are not
    // terminal execution failures and unknown job types / sanitizer rejections are terminal.
    let zombie_job_id = Uuid::new_v4();
    let zombie_error = WorkerError::ZombieAttemptRejected {
        job_id: zombie_job_id,
        attempt_id: zombie_attempt,
    };
    assert!(!is_terminal_execution_error(&zombie_error));
    let rendered = zombie_error.to_string();
    assert!(rendered.contains(&zombie_job_id.to_string()));
    assert!(rendered.contains(&zombie_attempt.to_string()));
    assert!(is_terminal_execution_error(
        &WorkerError::SanitizerRejected {
            code: "ERR_GLB_MAGIC_INVALID",
            message: "bad magic".to_string(),
        }
    ));
    assert!(is_terminal_execution_error(&WorkerError::Internal(
        "unknown job_type EXPLODER".to_string()
    )));
    assert!(!is_terminal_execution_error(&WorkerError::Internal(
        "transient-ish".to_string()
    )));
    assert!(!is_terminal_execution_error(&WorkerError::S3(
        "temporary MinIO 503".to_string()
    )));
}

// =============================================================================
// 2. WORM Ed25519 checkpoint domain separation & tamper chaos
// =============================================================================

fn alter_first_char(value: &str) -> String {
    let mut chars: Vec<char> = value.chars().collect();
    if let Some(first) = chars.first_mut() {
        *first = if *first == '0' { '1' } else { '0' };
    }
    chars.into_iter().collect()
}

fn toggle_first_hex_letter(value: &str) -> String {
    let mut chars: Vec<char> = value.chars().collect();
    if let Some(first_letter) = chars.iter_mut().find(|ch| ch.is_ascii_alphabetic()) {
        *first_letter = first_letter.to_ascii_uppercase();
    } else {
        chars.push('a');
    }
    chars.into_iter().collect()
}

#[test]
fn worm_ed25519_checkpoint_domain_separation_and_tamper_matrix_fails_closed() {
    let seed = [0x42_u8; 32];
    let signing_key =
        parse_ed25519_private_key(&hex::encode(seed)).expect("parse 64-char hex Ed25519 seed");
    assert_eq!(signing_key.to_bytes(), seed);
    assert!(parse_ed25519_private_key("not-hex-at-all").is_err());
    assert!(parse_ed25519_private_key("abcd").is_err());
    assert!(parse_ed25519_private_key(&"a".repeat(63)).is_err());
    assert!(parse_ed25519_private_key(&"a".repeat(65)).is_err());
    assert!(load_worm_signing_key_from_values(true, None).is_err());
    assert!(load_worm_signing_key_from_values(true, Some("   ")).is_err());
    assert!(load_worm_signing_key_with_policy(false, true, false, None).is_err());
    assert!(load_worm_signing_key_with_policy(true, false, true, None).is_err());
    assert!(load_worm_signing_key_with_policy(false, true, true, None).is_ok());
    assert!(load_worm_signing_key_from_values(false, None).is_ok());

    let leaves = vec![
        "aa".repeat(32),
        "bb".repeat(32),
        "cc".repeat(32),
        "dd".repeat(32),
    ];
    let root = compute_merkle_root_hex(&leaves);
    assert_eq!(compute_merkle_root_hex(&[]), "0".repeat(64));
    assert_eq!(root.len(), 64);
    assert!(root.chars().all(|ch| ch.is_ascii_hexdigit()));
    assert_eq!(compute_merkle_root_hex(&leaves), root);
    let mut reordered_leaves = leaves.clone();
    reordered_leaves.swap(0, 3);
    let reordered_root = compute_merkle_root_hex(&reordered_leaves);
    assert_ne!(reordered_root, root);
    let mut duplicated_leaves = leaves.clone();
    duplicated_leaves.push(leaves[0].clone());
    let duplicated_root = compute_merkle_root_hex(&duplicated_leaves);
    assert_ne!(duplicated_root, root);
    let mut changed_leaf_leaves = leaves.clone();
    changed_leaf_leaves[1] = "ab".repeat(32);
    let changed_leaf_root = compute_merkle_root_hex(&changed_leaf_leaves);
    assert_ne!(changed_leaf_root, root);
    let mut uppercase_leaves = leaves.clone();
    let uppercase_first_leaf = uppercase_leaves[0].to_uppercase();
    uppercase_leaves[0] = uppercase_first_leaf;
    assert_ne!(compute_merkle_root_hex(&uppercase_leaves), root);

    let org_a = Uuid::from_u128(0x1111_1111_1111_1111_1111_1111_1111_1111);
    let org_b = Uuid::from_u128(0x2222_2222_2222_2222_2222_2222_2222_2222);
    let start = 1_i64;
    let end = 10_i64;
    let payload = worm_signature_payload(org_a, start, end, &root);
    assert_eq!(payload, format!("tessera-worm-v1:{org_a}:1:10:{root}"));

    let (signed_payload, signature_b64) =
        sign_worm_checkpoint(&signing_key, org_a, start, end, &root);
    assert_eq!(signed_payload, payload);
    let (signed_payload_again, signature_b64_again) =
        sign_worm_checkpoint(&signing_key, org_a, start, end, &root);
    assert_eq!(signed_payload_again, signed_payload);
    assert_eq!(signature_b64_again, signature_b64);
    let signature_bytes = base64::engine::general_purpose::STANDARD
        .decode(&signature_b64)
        .expect("signature base64");
    assert_eq!(signature_bytes.len(), 64);
    let signature = Signature::from_slice(&signature_bytes).expect("64-byte Ed25519 signature");
    let verifying_key = signing_key.verifying_key();
    verifying_key
        .verify_strict(payload.as_bytes(), &signature)
        .expect("domain-separated payload verifies");
    assert!(
        verifying_key
            .verify_strict(root.as_bytes(), &signature)
            .is_err(),
        "signature must never verify over raw Merkle root"
    );
    assert!(verifying_key
        .verify_strict(
            format!("tessera-worm-v0:{org_a}:1:10:{root}").as_bytes(),
            &signature
        )
        .is_err());

    // Tamper matrix: swapped org, shifted/reversed sequences, altered Merkle roots.
    let tampered_tuples: Vec<(Uuid, i64, i64, String)> = vec![
        (org_b, start, end, root.clone()),
        (org_a, start - 1, end, root.clone()),
        (org_a, start + 1, end, root.clone()),
        (org_a, start + 2, end, root.clone()),
        (org_a, -1, end, root.clone()),
        (org_a, start, end - 1, root.clone()),
        (org_a, start, end + 1, root.clone()),
        (org_a, start, 0, root.clone()),
        (org_a, start, -1, root.clone()),
        (org_a, end, start, root.clone()),
        (org_a, i64::MAX, i64::MAX, root.clone()),
        (org_b, end, start, reordered_root.clone()),
        (org_a, start, end, reordered_root.clone()),
        (org_a, start, end, duplicated_root.clone()),
        (org_a, start, end, changed_leaf_root.clone()),
        (org_a, start, end, alter_first_char(&root)),
        (org_a, start, end, toggle_first_hex_letter(&root)),
        (org_a, start, end, format!("{root}0")),
        (org_a, start, end, root[..root.len() - 1].to_string()),
        (org_a, start, end, format!("{root}{root}")),
        (org_a, start, end, "0".repeat(64)),
        (org_a, start, end, String::new()),
    ];
    let mut rejected = 0_usize;
    let mut payloads = BTreeSet::new();
    payloads.insert(payload.clone());
    for (org, tampered_start, tampered_end, tampered_root) in &tampered_tuples {
        let tampered_payload =
            worm_signature_payload(*org, *tampered_start, *tampered_end, tampered_root);
        assert_ne!(
            tampered_payload, payload,
            "tampered tuple must produce a distinct domain-separated payload"
        );
        assert!(
            payloads.insert(tampered_payload.clone()),
            "domain-separated payloads must be collision-free"
        );
        assert!(
            verifying_key
                .verify_strict(tampered_payload.as_bytes(), &signature)
                .is_err(),
            "tampered payload unexpectedly verified: {tampered_payload}"
        );
        rejected += 1;
    }
    assert_eq!(rejected, tampered_tuples.len());
    assert_eq!(rejected, 22);

    // Signature tampering fails closed 100%.
    let mut flipped_signature_bytes = signature_bytes.clone();
    flipped_signature_bytes[0] ^= 0x01;
    let flipped_signature =
        Signature::from_slice(&flipped_signature_bytes).expect("flipped signature shape");
    assert!(verifying_key
        .verify_strict(payload.as_bytes(), &flipped_signature)
        .is_err());
    assert!(Signature::from_slice(&signature_bytes[..63]).is_err());
    assert!(base64::engine::general_purpose::STANDARD
        .decode("!!!not-base64!!!")
        .is_err());

    // Signature produced by a different checkpoint key must not verify under org A's key.
    let other_key = SigningKey::from_bytes(&[0x55_u8; 32]);
    let (other_payload, other_signature_b64) =
        sign_worm_checkpoint(&other_key, org_a, start, end, &root);
    assert_eq!(other_payload, payload);
    assert_ne!(other_signature_b64, signature_b64);
    let other_signature = Signature::from_slice(
        &base64::engine::general_purpose::STANDARD
            .decode(&other_signature_b64)
            .expect("other signature b64"),
    )
    .expect("other signature shape");
    assert!(verifying_key
        .verify_strict(payload.as_bytes(), &other_signature)
        .is_err());
    other_key
        .verifying_key()
        .verify_strict(other_payload.as_bytes(), &other_signature)
        .expect("other key verifies its own domain-separated signature");
}

// =============================================================================
// 3. Malformed / decompression-bomb / polyglot GLB chaos variants
// =============================================================================

fn pad_to_four(mut bytes: Vec<u8>, pad: u8) -> Vec<u8> {
    while !bytes.len().is_multiple_of(4) {
        bytes.push(pad);
    }
    bytes
}

fn wrap_glb_owned(json: Vec<u8>, bin: Option<Vec<u8>>) -> Vec<u8> {
    let json_chunk = pad_to_four(json, b' ');
    let bin_chunk = bin.map(|bytes| pad_to_four(bytes, 0));
    let bin_total = bin_chunk.as_ref().map_or(0, |chunk| 8 + chunk.len());
    let total = 12 + 8 + json_chunk.len() + bin_total;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    out.extend_from_slice(&2_u32.to_le_bytes());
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
    out.extend_from_slice(&2_u32.to_le_bytes());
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
    out.extend_from_slice(&2_u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&chunk_len.to_le_bytes());
    out.extend_from_slice(&chunk_type.to_le_bytes());
    out.extend_from_slice(data);
    out
}

fn sanitize_code(bytes: &[u8], context: &str) -> String {
    match sanitize_glb_bytes(bytes, 2048) {
        Err(WorkerError::SanitizerRejected { code, message }) => {
            assert!(
                !code.is_empty(),
                "{context}: empty sanitizer rejection code"
            );
            assert!(
                !message.is_empty(),
                "{context}: empty sanitizer rejection message"
            );
            code.to_string()
        }
        Err(other) => panic!("{context}: expected SanitizerRejected, got {other:?}"),
        Ok(metrics) => panic!("{context}: expected rejection, got {metrics:?}"),
    }
}

fn assert_rejected(bytes: &[u8], expected_code: &str, context: &str) {
    assert_eq!(
        sanitize_code(bytes, context),
        expected_code,
        "{context}: unexpected rejection code"
    );
}

fn assert_rejected_prefix(bytes: &[u8], prefix: &str, context: &str) {
    let code = sanitize_code(bytes, context);
    assert!(
        code.starts_with(prefix),
        "{context}: rejection code {code} does not start with {prefix}"
    );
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

#[test]
fn glb_polyglot_bomb_duplicate_chunk_image_uri_and_accessor_overflow_chaos() {
    let minimal_json = br#"{"asset":{"version":"2.0"}}"#;
    let valid_minimal = wrap_glb(minimal_json, None);
    assert!(sanitize_glb_bytes(&valid_minimal, 2048).is_ok());

    // --- Polyglot HTML + GLB / raw JSON / nested glTF magic confusion ---
    assert_rejected(
        b"<!DOCTYPE html><html><body>polyglot</body></html>",
        "ERR_GLB_MAGIC_INVALID",
        "raw HTML",
    );
    let mut html_then_glb = b"<html><script>alert(1)</script>".to_vec();
    html_then_glb.extend_from_slice(&valid_minimal);
    assert_rejected(
        &html_then_glb,
        "ERR_GLB_MAGIC_INVALID",
        "HTML prefix before GLB",
    );
    let mut glb_then_html = valid_minimal.clone();
    glb_then_html.extend_from_slice(b"<html>polyglot tail</html>");
    assert_rejected(
        &glb_then_html,
        "ERR_GLB_CORRUPT_LENGTH",
        "GLB declared length smaller than HTML tail",
    );
    assert_rejected(
        &wrap_glb(br#"{"asset":{"version":"2.0"}}<html></html>"#, None),
        "ERR_GLTF_JSON_INVALID",
        "HTML inside JSON chunk",
    );
    assert_rejected(
        &wrap_glb(b"   \n\t<html><script></script></html>", None),
        "ERR_GLTF_JSON_INVALID",
        "whitespace-prefixed HTML JSON chunk",
    );
    let mut nested_gltf = b"glTF".to_vec();
    nested_gltf.extend_from_slice(&2_u32.to_le_bytes());
    nested_gltf.extend_from_slice(&0_u32.to_le_bytes());
    nested_gltf.extend_from_slice(b"    ");
    assert_rejected(
        &wrap_glb(&nested_gltf, None),
        "ERR_GLTF_JSON_INVALID",
        "nested GLB magic inside JSON chunk",
    );
    assert_rejected(
        minimal_json,
        "ERR_GLB_HEADER_INVALID",
        "raw JSON glTF rejected",
    );

    // --- ZIP / PNG / truncated PNG disguised as GLB or embedded image ---
    let mut zip_bytes = b"PK\x03\x04".to_vec();
    zip_bytes.extend(std::iter::repeat_n(0x5A_u8, 128));
    assert_rejected(&zip_bytes, "ERR_GLB_MAGIC_INVALID", "ZIP disguised as GLB");
    let mut png_top = b"\x89PNG\r\n\x1a\n".to_vec();
    png_top.extend(std::iter::repeat_n(0_u8, 64));
    assert_rejected(&png_top, "ERR_GLB_MAGIC_INVALID", "PNG disguised as GLB");

    let zip_image_doc = serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "buffers": [{ "byteLength": zip_bytes.len() }],
        "bufferViews": [{ "buffer": 0, "byteOffset": 0, "byteLength": zip_bytes.len() }],
        "images": [{ "bufferView": 0, "mimeType": "image/png" }],
        "textures": [{ "source": 0 }],
        "materials": [{ "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } }]
    }))
    .expect("serialize zip image glTF");
    assert_rejected(
        &wrap_glb_owned(zip_image_doc, Some(zip_bytes)),
        "ERR_UNVERIFIABLE_IMAGE_FORMAT",
        "ZIP bytes in image bufferView",
    );
    let mut truncated_png = b"\x89PNG\r\n\x1a\n".to_vec();
    truncated_png.extend_from_slice(&[0_u8; 8]);
    let truncated_png_doc = serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "buffers": [{ "byteLength": truncated_png.len() }],
        "bufferViews": [{ "buffer": 0, "byteOffset": 0, "byteLength": truncated_png.len() }],
        "images": [{ "bufferView": 0, "mimeType": "image/png" }],
        "textures": [{ "source": 0 }],
        "materials": [{ "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } }]
    }))
    .expect("serialize truncated png glTF");
    assert_rejected(
        &wrap_glb_owned(truncated_png_doc, Some(truncated_png)),
        "ERR_UNVERIFIABLE_IMAGE_FORMAT",
        "truncated PNG in image bufferView",
    );

    // --- 16 MiB + 1 JSON chunk bombs ---
    let oversized_json = vec![b' '; MAX_GLB_JSON_CHUNK_BYTES + 4];
    let oversized_json_glb = wrap_glb_owned(oversized_json, None);
    assert_rejected(
        &oversized_json_glb,
        "ERR_GLB_JSON_TOO_LARGE",
        "16 MiB + 4 JSON chunk bomb",
    );
    let unaligned_bomb = build_glb_with_declared_chunk_len(
        GLB_CHUNK_JSON,
        (MAX_GLB_JSON_CHUNK_BYTES as u32) + 1,
        &[b' '; 16],
    );
    assert_rejected(
        &unaligned_bomb,
        "ERR_GLB_CORRUPT_CHUNK",
        "16 MiB + 1 unaligned declared JSON chunk",
    );
    let aligned_past_end_bomb = build_glb_with_declared_chunk_len(
        GLB_CHUNK_JSON,
        (MAX_GLB_JSON_CHUNK_BYTES as u32) + 4,
        &[b' '; 16],
    );
    assert_rejected(
        &aligned_past_end_bomb,
        "ERR_GLB_CORRUPT_CHUNK",
        "16 MiB + 4 declared JSON chunk past buffer end",
    );

    // --- Duplicate / out-of-order / trailing JSON & BIN chunk layouts ---
    let padded_json = pad_to_four(minimal_json.to_vec(), b' ');
    let padded_bin = pad_to_four(vec![0_u8; 16], 0);
    let padded_unknown = pad_to_four(b"JUNK".to_vec(), 0);
    let chunk_matrix: Vec<(&str, Vec<u8>)> = vec![
        (
            "duplicate JSON",
            build_glb_with_chunks(
                &[
                    (GLB_CHUNK_JSON, padded_json.clone()),
                    (GLB_CHUNK_JSON, padded_json.clone()),
                ],
                None,
            ),
        ),
        (
            "duplicate BIN",
            build_glb_with_chunks(
                &[
                    (GLB_CHUNK_JSON, padded_json.clone()),
                    (GLB_CHUNK_BIN, padded_bin.clone()),
                    (GLB_CHUNK_BIN, padded_bin.clone()),
                ],
                None,
            ),
        ),
        (
            "BIN before JSON",
            build_glb_with_chunks(
                &[
                    (GLB_CHUNK_BIN, padded_bin.clone()),
                    (GLB_CHUNK_JSON, padded_json.clone()),
                ],
                None,
            ),
        ),
        (
            "JSON after BIN",
            build_glb_with_chunks(
                &[
                    (GLB_CHUNK_JSON, padded_json.clone()),
                    (GLB_CHUNK_BIN, padded_bin.clone()),
                    (GLB_CHUNK_JSON, padded_json.clone()),
                ],
                None,
            ),
        ),
        (
            "BIN after unknown third-slot chunk",
            build_glb_with_chunks(
                &[
                    (GLB_CHUNK_JSON, padded_json.clone()),
                    (0x4A55_4E4B, padded_unknown.clone()),
                    (GLB_CHUNK_BIN, padded_bin.clone()),
                ],
                None,
            ),
        ),
        (
            "first chunk is BIN",
            build_glb_with_chunks(&[(GLB_CHUNK_BIN, padded_bin.clone())], None),
        ),
        ("declared BIN length past end", {
            let mut glb = build_glb_with_chunks(
                &[
                    (GLB_CHUNK_JSON, padded_json.clone()),
                    (GLB_CHUNK_BIN, padded_bin.clone()),
                ],
                None,
            );
            let bin_header_offset = 12 + 8 + padded_json.len();
            glb[bin_header_offset..bin_header_offset + 4].copy_from_slice(&999_u32.to_le_bytes());
            glb
        }),
        (
            "unaligned JSON chunk length",
            build_glb_with_declared_chunk_len(GLB_CHUNK_JSON, 5, &padded_json),
        ),
    ];
    for (name, glb) in &chunk_matrix {
        assert_rejected(glb, "ERR_GLB_CORRUPT_CHUNK", name);
    }
    for garbage_len in 1..=7_usize {
        let mut glb = valid_minimal.clone();
        glb.extend(std::iter::repeat_n(0xAA_u8, garbage_len));
        let total = glb.len() as u32;
        glb[8..12].copy_from_slice(&total.to_le_bytes());
        assert_rejected(
            &glb,
            "ERR_GLB_CORRUPT_CHUNK",
            &format!("trailing garbage {garbage_len} bytes"),
        );
    }

    // --- Malformed image bufferView / mimeType combinations ---
    let missing_mime = serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "buffers": [{ "byteLength": 16 }],
        "bufferViews": [{ "buffer": 0, "byteOffset": 0, "byteLength": 16 }],
        "images": [{ "bufferView": 0 }]
    }))
    .expect("serialize missing mimeType glTF");
    assert_rejected(
        &wrap_glb_owned(missing_mime, Some(pad_to_four(vec![0_u8; 16], 0))),
        "ERR_GLTF_IMAGE_INVALID",
        "image bufferView missing mimeType",
    );
    let both_view_and_uri = serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "buffers": [{ "byteLength": 16 }],
        "bufferViews": [{ "buffer": 0, "byteOffset": 0, "byteLength": 16 }],
        "images": [{
            "bufferView": 0,
            "mimeType": "image/png",
            "uri": "data:image/png;base64,AAAA"
        }]
    }))
    .expect("serialize both image sources glTF");
    assert_rejected(
        &wrap_glb_owned(both_view_and_uri, Some(pad_to_four(vec![0_u8; 16], 0))),
        "ERR_GLTF_IMAGE_INVALID",
        "image defines both bufferView and uri",
    );
    let neither_source = serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "images": [{}]
    }))
    .expect("serialize image neither source glTF");
    assert_rejected(
        &wrap_glb(&neither_source, None),
        "ERR_GLTF_IMAGE_INVALID",
        "image defines neither bufferView nor uri",
    );
    let non_bin_image_view = serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "buffers": [{ "byteLength": 3, "uri": "data:application/octet-stream;base64,AAAA" }],
        "bufferViews": [{ "buffer": 0, "byteOffset": 0, "byteLength": 3 }],
        "images": [{ "bufferView": 0, "mimeType": "image/png" }]
    }))
    .expect("serialize non-BIN image view glTF");
    assert_rejected(
        &wrap_glb(&non_bin_image_view, None),
        "ERR_GLB_CORRUPT_CHUNK",
        "image bufferView must reference GLB BIN buffer",
    );
    let missing_bin_chunk = serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "buffers": [{ "byteLength": 16 }],
        "bufferViews": [{ "buffer": 0, "byteOffset": 0, "byteLength": 16 }],
        "images": [{ "bufferView": 0, "mimeType": "image/png" }]
    }))
    .expect("serialize missing BIN glTF");
    assert_rejected(
        &wrap_glb(&missing_bin_chunk, None),
        "ERR_GLB_MISSING_BIN_CHUNK",
        "image bufferView references missing BIN chunk",
    );

    // --- External file:// / http:// / protocol-relative URIs and malformed data: URIs ---
    let external_uris = [
        "file:///etc/passwd",
        "file:///C:/Windows/win.ini",
        "FILE:///etc/passwd",
        " file:///etc/passwd",
        "http://evil.example/texture.png",
        "https://evil.example/texture.png",
        "//cdn.evil.example/texture.png",
    ];
    for uri in external_uris {
        assert_rejected(
            &wrap_glb(&image_uri_doc(uri), None),
            "ERR_EXTERNAL_URI_FORBIDDEN",
            &format!("external image URI {uri:?}"),
        );
        assert_rejected(
            &wrap_glb(&buffer_uri_doc(uri, 4), None),
            "ERR_EXTERNAL_URI_FORBIDDEN",
            &format!("external buffer URI {uri:?}"),
        );
    }
    for (name, uri) in [
        ("missing comma", "data:image/png;base64"),
        ("missing base64 marker", "data:image/png,AAAA"),
        ("empty payload", "data:image/png;base64,"),
        ("bad base64", "data:image/png;base64,***"),
    ] {
        assert_rejected(
            &wrap_glb(&image_uri_doc(uri), None),
            "ERR_DATA_URI_INVALID",
            name,
        );
    }

    // --- NaN / Inf accessor min/max bombs ---
    let nan_inf_accessors = [
        r#"{"bufferView":0,"componentType":5126,"count":1,"type":"VEC3","min":[NaN,0,0],"max":[1,1,1]}"#,
        r#"{"bufferView":0,"componentType":5126,"count":1,"type":"VEC3","min":[-Infinity,0,0],"max":[1,1,1]}"#,
        r#"{"bufferView":0,"componentType":5126,"count":1,"type":"VEC3","min":[Infinity,0,0],"max":[1,1,1]}"#,
        r#"{"bufferView":0,"componentType":5126,"count":1,"type":"VEC3","min":["NaN",0,0],"max":[1,1,1]}"#,
        r#"{"bufferView":0,"componentType":5126,"count":1,"type":"VEC3","min":["Infinity",0,0],"max":[1,1,1]}"#,
        r#"{"bufferView":0,"componentType":5126,"count":1,"type":"VEC3","min":["-Infinity",0,0],"max":[1,1,1]}"#,
        r#"{"bufferView":0,"componentType":5126,"count":1,"type":"VEC3","min":[0,0,0],"max":[1e999,1,1]}"#,
        r#"{"bufferView":0,"componentType":5126,"count":1,"type":"VEC3","min":[0,0,0],"max":[-1e999,1,1]}"#,
    ];
    let bin_36 = pad_to_four(vec![0_u8; 36], 0);
    for (idx, accessor_body) in nan_inf_accessors.iter().enumerate() {
        let glb = wrap_glb_owned(raw_mesh_json(accessor_body), Some(bin_36.clone()));
        assert_rejected_prefix(
            &glb,
            "ERR_GLTF",
            &format!("NaN/Inf accessor bounds case {idx}"),
        );
    }

    // --- Accessor stride/count integer overflow and bufferView bounds bombs ---
    let position_bounds = json!({ "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 1.0] });
    for count in [u64::from(u32::MAX), 4_294_967_296_u64, u64::MAX] {
        let doc = mesh_doc(
            json!([{
                "bufferView": 0,
                "componentType": 5126,
                "count": count,
                "type": "VEC3",
                "min": position_bounds["min"].clone(),
                "max": position_bounds["max"].clone()
            }]),
            json!([{ "buffer": 0, "byteOffset": 0, "byteLength": 36 }]),
            json!([{ "byteLength": 36 }]),
        );
        assert_rejected(
            &wrap_glb_owned(doc, Some(bin_36.clone())),
            "ERR_GLTF_ACCESSOR_OUT_OF_BOUNDS",
            &format!("accessor count overflow bomb {count}"),
        );
    }
    let offset_bomb = mesh_doc(
        json!([{
            "bufferView": 0,
            "byteOffset": u32::MAX,
            "componentType": 5126,
            "count": 1,
            "type": "VEC3",
            "min": position_bounds["min"].clone(),
            "max": position_bounds["max"].clone()
        }]),
        json!([{ "buffer": 0, "byteOffset": 0, "byteLength": 36 }]),
        json!([{ "byteLength": 36 }]),
    );
    assert_rejected(
        &wrap_glb_owned(offset_bomb, Some(bin_36.clone())),
        "ERR_GLTF_ACCESSOR_OUT_OF_BOUNDS",
        "accessor byteOffset u32::MAX",
    );
    let mut view_bombs: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "view byteOffset u32::MAX",
            json!([{ "buffer": 0, "byteOffset": u32::MAX, "byteLength": 16 }]),
            "ERR_GLTF_BUFFER_VIEW_OUT_OF_BOUNDS",
        ),
        (
            "view offset+length overflow",
            json!([{ "buffer": 0, "byteOffset": u32::MAX - 4, "byteLength": 16 }]),
            "ERR_GLTF_BUFFER_VIEW_OUT_OF_BOUNDS",
        ),
        (
            "view byteLength u32::MAX",
            json!([{ "buffer": 0, "byteOffset": 0, "byteLength": u32::MAX }]),
            "ERR_GLTF_BUFFER_VIEW_OUT_OF_BOUNDS",
        ),
        (
            "view stride unaligned",
            json!([{ "buffer": 0, "byteOffset": 0, "byteLength": 36, "byteStride": 6 }]),
            "ERR_GLTF_BUFFER_VIEW_INVALID",
        ),
        (
            "view stride 10 unaligned",
            json!([{ "buffer": 0, "byteOffset": 0, "byteLength": 36, "byteStride": 10 }]),
            "ERR_GLTF_BUFFER_VIEW_INVALID",
        ),
    ];
    view_bombs.push((
        "accessor count exceeds strided view",
        json!([{ "buffer": 0, "byteOffset": 0, "byteLength": 36, "byteStride": 12 }]),
        "ERR_GLTF_ACCESSOR_OUT_OF_BOUNDS",
    ));
    for (name, views, expected_code) in view_bombs {
        let accessors = if name == "accessor count exceeds strided view" {
            json!([{
                "bufferView": 0,
                "componentType": 5126,
                "count": 4,
                "type": "VEC3",
                "min": position_bounds["min"].clone(),
                "max": position_bounds["max"].clone()
            }])
        } else {
            json!([{
                "bufferView": 0,
                "componentType": 5126,
                "count": 1,
                "type": "VEC3",
                "min": position_bounds["min"].clone(),
                "max": position_bounds["max"].clone()
            }])
        };
        let doc = mesh_doc(accessors, views, json!([{ "byteLength": 36 }]));
        assert_rejected(
            &wrap_glb_owned(doc, Some(bin_36.clone())),
            expected_code,
            name,
        );
    }
    let huge_buffer_len = mesh_doc(
        json!([{
            "bufferView": 0,
            "componentType": 5126,
            "count": 1,
            "type": "VEC3",
            "min": position_bounds["min"].clone(),
            "max": position_bounds["max"].clone()
        }]),
        json!([{ "buffer": 0, "byteOffset": 0, "byteLength": 36 }]),
        json!([{ "byteLength": u64::MAX }]),
    );
    assert_rejected_prefix(
        &wrap_glb_owned(huge_buffer_len, Some(bin_36.clone())),
        "ERR_GLTF",
        "buffer byteLength u64::MAX",
    );
    let declared_past_bin = serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "buffers": [{ "byteLength": 64 }]
    }))
    .expect("serialize oversized buffer glTF");
    assert_rejected(
        &wrap_glb_owned(declared_past_bin, Some(bin_36)),
        "ERR_GLTF_BUFFER_OUT_OF_BOUNDS",
        "BIN byteLength exceeds BIN chunk",
    );
}
