use shared_protocol::rest::{
    ApiErrorResponse, ApprovalDecision, ArtifactType, AuditActorType, BudgetStatus,
    CompressionRecommendation, ConflictResolutionStrategy, InitiateUploadRequest,
    PreFlightAuditReport, ReviewStatus, TechnicalBudgetSpec, Vec3,
};
use shared_protocol::ws::{
    decode_frame, encode_frame, frame_flags, NodeLockProof, ProtocolError, ReplayFromSequence,
    WsEvent, WsFrame, WsFrameHeader, WsMessageType, FRAME_HEADER_BYTES, MAX_FRAME_BYTES,
    PROTOCOL_MAGIC, PROTOCOL_VERSION,
};
use uuid::Uuid;

#[test]
fn frame_round_trip_big_endian_preserves_all_header_fields_and_payload() {
    let payload = b"{\"hello\":\"tessera\"}".to_vec();
    let frame = WsFrame {
        header: WsFrameHeader {
            magic: PROTOCOL_MAGIC,
            protocol_version: PROTOCOL_VERSION,
            flags: frame_flags::RELIABLE | frame_flags::ACK_REQUIRED,
            message_type: WsMessageType::CrdtUpdate,
            payload_len: payload.len() as u32,
            message_id: 0x0102_0304_0506_0708,
            correlation_id: 0x1112_1314_1516_1718,
            branch_sequence: 42_000_000_099,
        },
        payload: payload.clone(),
    };

    let encoded = encode_frame(&frame).expect("valid frame should encode");
    assert_eq!(encoded.len(), FRAME_HEADER_BYTES + payload.len());
    // Verify Big-Endian magic bytes 0x54, 0x53
    assert_eq!(&encoded[0..2], &[0x54, 0x53]);
    assert_eq!(encoded[2], PROTOCOL_VERSION);
    assert_eq!(encoded[3], frame_flags::RELIABLE | frame_flags::ACK_REQUIRED);

    let decoded = decode_frame(&encoded).expect("valid frame should decode");
    assert_eq!(decoded, frame);
}

#[test]
fn decode_rejects_invalid_magic_bytes() {
    let frame = WsFrame::new_reliable(
        WsMessageType::UserJoined,
        1,
        0,
        1,
        b"{}".to_vec(),
        true,
    )
    .expect("valid frame");
    let mut bytes = encode_frame(&frame).unwrap();
    bytes[0] = 0xDE;
    bytes[1] = 0xAD;

    let err = decode_frame(&bytes).unwrap_err();
    assert!(matches!(err, ProtocolError::InvalidMagic(0xDEAD)));
}

#[test]
fn decode_rejects_unsupported_protocol_version() {
    let frame = WsFrame::new_ephemeral(WsMessageType::CursorMovement, 7, 0, b"{}".to_vec())
        .expect("valid ephemeral frame");
    let mut bytes = encode_frame(&frame).unwrap();
    bytes[2] = 99;

    let err = decode_frame(&bytes).unwrap_err();
    assert!(matches!(err, ProtocolError::UnsupportedVersion(99)));
}

#[test]
fn encode_and_decode_reject_frames_exceeding_256kb_hard_cap() {
    let max_payload = MAX_FRAME_BYTES - FRAME_HEADER_BYTES;

    // Exact boundary must succeed
    let at_cap = WsFrame::new_reliable(
        WsMessageType::CrdtUpdate,
        10,
        0,
        1,
        vec![0xAB; max_payload],
        true,
    )
    .expect("exact 256KB frame should be accepted");
    let encoded = encode_frame(&at_cap).expect("encode at 256KB cap");
    assert_eq!(encoded.len(), MAX_FRAME_BYTES);
    assert_eq!(decode_frame(&encoded).unwrap().payload.len(), max_payload);

    // 1 byte over 256KB must be rejected by both encode_frame and decode_frame
    let over_cap = WsFrame {
        header: WsFrameHeader {
            magic: PROTOCOL_MAGIC,
            protocol_version: PROTOCOL_VERSION,
            flags: frame_flags::RELIABLE,
            message_type: WsMessageType::CrdtUpdate,
            payload_len: (max_payload + 1) as u32,
            message_id: 11,
            correlation_id: 0,
            branch_sequence: 2,
        },
        payload: vec![0xCD; max_payload + 1],
    };
    assert!(matches!(
        encode_frame(&over_cap),
        Err(ProtocolError::FrameTooLarge { .. })
    ));

    let oversized_raw = vec![0u8; MAX_FRAME_BYTES + 1];
    assert!(matches!(
        decode_frame(&oversized_raw),
        Err(ProtocolError::FrameTooLarge { .. })
    ));
}

#[test]
fn all_12_ws_events_and_replay_serialize_round_trip() {
    let org_id = Uuid::new_v4();
    let branch_id = Uuid::new_v4();
    let user_id = Uuid::new_v4();
    let session_id = Uuid::new_v4();
    let asset_version_id = Uuid::new_v4();
    let merge_id = Uuid::new_v4();

    let events = vec![
        WsEvent::UserJoined {
            branch_id,
            user_id,
            session_id,
            display_name: "Raka".into(),
        },
        WsEvent::UserLeft {
            branch_id,
            user_id,
            session_id,
        },
        WsEvent::CursorMovement {
            branch_id,
            user_id,
            session_id,
            position: Vec3 { x: 1.0, y: 2.0, z: 3.0 },
            target: Vec3 { x: 0.0, y: 0.0, z: 0.0 },
        },
        WsEvent::CrdtUpdate {
            branch_id,
            client_op_id: Uuid::new_v4(),
            payload_hash: "a".repeat(64),
            update_bytes: vec![1, 2, 3, 4],
            lock_proofs: vec![NodeLockProof {
                node_uuid_path: "root/chassis/wheel_fl".into(),
                fencing_token: 42,
            }],
        },
        WsEvent::NodeLockAcquired {
            branch_id,
            node_uuid_path: "root/chassis/wheel_fl".into(),
            holder_user_id: user_id,
            holder_session_id: session_id,
            acquire_request_id: Uuid::new_v4(),
            fencing_token: 42,
            expires_at_epoch_ms: 1_900_000_000_000,
        },
        WsEvent::NodeLockRenewed {
            branch_id,
            node_uuid_path: "root/chassis/wheel_fl".into(),
            fencing_token: 42,
            expires_at_epoch_ms: 1_900_000_015_000,
        },
        WsEvent::NodeLockReleased {
            branch_id,
            node_uuid_path: "root/chassis/wheel_fl".into(),
            fencing_token: 42,
        },
        WsEvent::NodeLockExpired {
            branch_id,
            node_uuid_path: "root/chassis/wheel_fl".into(),
            fencing_token: 42,
        },
        WsEvent::AssetProcessingCompleted {
            org_id,
            branch_id,
            asset_version_id,
            artifact_type: ArtifactType::MeshoptGlb,
            storage_key: "artifacts/chassis_meshopt.glb".into(),
            sha256_hash: "b".repeat(64),
        },
        WsEvent::BranchUpdated {
            branch_id,
            head_snapshot_id: Some(Uuid::new_v4()),
            review_status: ReviewStatus::QaGate,
            is_release_locked: false,
        },
        WsEvent::MergeStatusChanged {
            branch_id,
            merge_request_id: merge_id,
            status: shared_protocol::rest::MergeStatus::ConflictDetected,
            conflict_count: 2,
        },
        WsEvent::ReviewNotification {
            branch_id,
            annotation_id: Uuid::new_v4(),
            severity: shared_protocol::rest::AnnotationSeverity::Blocker,
            summary: "Mesh clipping near intake".into(),
        },
    ];

    assert_eq!(events.len(), 12);
    for event in events {
        let json = serde_json::to_vec(&event).expect("serialize event");
        if matches!(event, WsEvent::CrdtUpdate { .. }) {
            let val: serde_json::Value = serde_json::from_slice(&json).unwrap();
            assert_eq!(
                val["data"]["update_bytes"].as_str(),
                Some("AQIDBA=="),
                "CrdtUpdate.update_bytes must serialize as Base64 string"
            );
        }
        let parsed: WsEvent = serde_json::from_slice(&json).expect("deserialize event");
        assert_eq!(parsed, event);
    }

    let replay = ReplayFromSequence {
        branch_id,
        local_state_vector: vec![0, 1, 2],
        last_acked_branch_sequence: 1428,
    };
    let replay_json = serde_json::to_string(&replay).unwrap();
    let replay_val: serde_json::Value = serde_json::from_str(&replay_json).unwrap();
    assert_eq!(
        replay_val["local_state_vector"].as_str(),
        Some("AAEC"),
        "ReplayFromSequence.local_state_vector must serialize as Base64 string"
    );
    let replay_back: ReplayFromSequence = serde_json::from_str(&replay_json).unwrap();
    assert_eq!(replay_back, replay);
}

#[test]
fn rest_contracts_and_tsify_typescript_export_are_non_empty() {
    let req = InitiateUploadRequest {
        original_filename: "chassis.glb".into(),
        expected_size_bytes: 10_485_760,
        expected_sha256: "c".repeat(64),
        part_size_bytes: 5_242_880,
    };
    let json = serde_json::to_string(&req).unwrap();
    let back: InitiateUploadRequest = serde_json::from_str(&json).unwrap();
    assert_eq!(back, req);

    // Ensure key REST domain types instantiate and serialize cleanly
    let _budget = TechnicalBudgetSpec {
        max_poly_budget: 150_000,
        max_vram_mb: 128,
        max_draw_calls: 120,
        max_texture_res: 2048,
    };
    let _report = PreFlightAuditReport {
        byte_length: 1024,
        triangle_count: 1000,
        vertex_count: 1500,
        draw_calls: 2,
        material_count: 1,
        texture_count: 1,
        max_texture_dimension: 1024,
        has_skinning: false,
        has_morph_targets: false,
        estimated_vram_bytes: 4_000_000,
        estimated_vram_mb: 3.81,
        sha256_hash: "d".repeat(64),
        recommended_compression: CompressionRecommendation::None,
        budget_status: BudgetStatus::Passed,
        warnings: vec![],
    };
    let _err = ApiErrorResponse {
        code: "ERR_MERGE_HEAD_DRIFT".into(),
        message: "Target head snapshot changed".into(),
        request_id: Some(Uuid::new_v4()),
    };
    let _decision = ApprovalDecision::Approved;
    let _actor = AuditActorType::User;
    let _strategy = ConflictResolutionStrategy::Ours;

    // Verify Tsify declaration bundle covers both REST & WS contracts
    let ts_bundle = shared_protocol::export_typescript_declarations();
    assert!(ts_bundle.contains("export interface WsFrameHeader"));
    assert!(ts_bundle.contains("export type WsEvent"));
    assert!(ts_bundle.contains("export interface NodeLockProof"));
    assert!(ts_bundle.contains("export interface ReplayFromSequence"));
    assert!(ts_bundle.contains("export interface InitiateUploadRequest"));
    assert!(ts_bundle.contains("export interface ReleaseGateEvaluationDto"));
    assert!(ts_bundle.contains("export interface AuditLogDto"));
    assert!(ts_bundle.contains("export interface PreFlightAuditReport"));
    assert!(ts_bundle.contains("export interface ActiveNodeLockDto"));
    assert!(ts_bundle.contains("export interface BranchSnapshotResponse"));
    assert!(ts_bundle.contains("export interface UpdateSceneRequest"));
    assert!(ts_bundle.contains("export interface SetActiveAssetVersionRequest"));
    assert!(ts_bundle.contains("export interface UpdateAnnotationRequest"));

    // Drift guard: apps/web/src/types/protocol.ts must match Tsify output exactly
    let ts_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/web/src/types/protocol.ts");
    let on_disk = std::fs::read_to_string(&ts_path)
        .expect("apps/web/src/types/protocol.ts should exist");
    assert_eq!(
        on_disk, ts_bundle,
        "apps/web/src/types/protocol.ts is out of sync; run `cargo run -p shared-protocol --bin export_ts`"
    );
}

#[test]
fn decode_rejects_contradictory_flags_truncated_header_and_length_mismatch() {
    // Contradictory flags: RELIABLE + EPHEMERAL
    let bad_flags = WsFrame {
        header: WsFrameHeader {
            magic: PROTOCOL_MAGIC,
            protocol_version: PROTOCOL_VERSION,
            flags: frame_flags::RELIABLE | frame_flags::EPHEMERAL,
            message_type: WsMessageType::CrdtUpdate,
            payload_len: 0,
            message_id: 1,
            correlation_id: 0,
            branch_sequence: 1,
        },
        payload: vec![],
    };
    assert!(matches!(
        encode_frame(&bad_flags),
        Err(ProtocolError::InvalidFlags(_))
    ));

    // Truncated header
    assert!(matches!(
        decode_frame(&[0x54, 0x53, 1, 1]),
        Err(ProtocolError::FrameTooShort { .. })
    ));

    // Declared payload_len mismatch
    let valid = WsFrame::new_ephemeral(WsMessageType::CursorMovement, 1, 0, vec![1, 2, 3]).unwrap();
    let mut raw = encode_frame(&valid).unwrap();
    raw.pop();
    assert!(matches!(
        decode_frame(&raw),
        Err(ProtocolError::PayloadLengthMismatch { declared: 3, actual: 2 })
    ));
}
