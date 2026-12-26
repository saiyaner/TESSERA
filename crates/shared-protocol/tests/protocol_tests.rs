use shared_protocol::rest::{
    ApiErrorResponse, ApprovalDecision, ArtifactType, AuditActorType, BudgetStatus,
    CompressionRecommendation, ConflictResolutionStrategy, InitiateUploadRequest,
    PreFlightAuditReport, ReviewStatus, TechnicalBudgetSpec, Vec3,
};
use shared_protocol::ws::{
    decode_frame, encode_frame, frame_flags, is_js_safe_u64, FrameAck, NodeLockProof, ProtocolError,
    ReplayFromSequence, WsEvent, WsFrame, WsFrameHeader, WsMessageType, FRAME_HEADER_BYTES,
    MAX_FRAME_BYTES, MAX_SAFE_JS_INTEGER, PROTOCOL_MAGIC, PROTOCOL_VERSION,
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
            branch_sequence: 1_428,
            requires_full_reload: true,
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

    // All 10 Session & Password Reset DTOs must be exported.
    for dto in [
        "SessionDto",
        "SessionListResponse",
        "SessionRevokeRequest",
        "SessionRevokeResponse",
        "PasswordResetRequest",
        "PasswordResetResponse",
        "PasswordResetVerifyRequest",
        "PasswordResetTokenValidatedResponse",
        "PasswordResetCompleteRequest",
        "PasswordResetCompleteResponse",
    ] {
        assert!(
            ts_bundle.contains(&format!("export interface {dto}")),
            "generated TypeScript must export {dto}"
        );
    }
    assert!(ts_bundle.contains("fencing_token"));
    assert!(ts_bundle.contains("requires_full_reload"));
    assert!(ts_bundle.contains("branch_sequence"));
    assert!(ts_bundle.contains("export const MAX_SAFE_JS_INTEGER = 9007199254740991 as const;"));

    // Drift guard: apps/web/src/types/protocol.ts must match Tsify output exactly
    // (normalize CRLF/LF so Windows checkouts pass cleanly).
    let ts_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/web/src/types/protocol.ts");
    let on_disk = std::fs::read_to_string(&ts_path)
        .expect("apps/web/src/types/protocol.ts should exist");
    let on_disk_normalized = on_disk.replace("\r\n", "\n");
    let expected_normalized = ts_bundle.replace("\r\n", "\n");
    assert_eq!(
        on_disk_normalized, expected_normalized,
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

#[test]
fn hardened_flag_validation_rejects_empty_unknown_and_contradictory_flags() {
    let make_frame = |flags: u8| WsFrame {
        header: WsFrameHeader {
            magic: PROTOCOL_MAGIC,
            protocol_version: PROTOCOL_VERSION,
            flags,
            message_type: WsMessageType::CrdtUpdate,
            payload_len: 0,
            message_id: 1,
            correlation_id: 0,
            branch_sequence: 1,
        },
        payload: vec![],
    };

    for bad in [
        0u8,
        frame_flags::RELIABLE | frame_flags::EPHEMERAL,
        frame_flags::EPHEMERAL | frame_flags::ACK_REQUIRED,
        frame_flags::ACK_REQUIRED,
        0x80,
        frame_flags::RELIABLE | 0x08,
    ] {
        assert_eq!(
            encode_frame(&make_frame(bad)).unwrap_err(),
            ProtocolError::InvalidFlags(bad),
            "flags 0x{bad:02X} must be rejected on encode"
        );
    }

    // Decode path must apply the same hardening to raw wire flags.
    let valid = encode_frame(&make_frame(frame_flags::RELIABLE)).unwrap();
    let mut raw_zero = valid.clone();
    raw_zero[3] = 0;
    assert_eq!(
        decode_frame(&raw_zero).unwrap_err(),
        ProtocolError::InvalidFlags(0)
    );
    let mut raw_ephemeral_ack = valid;
    raw_ephemeral_ack[3] = frame_flags::EPHEMERAL | frame_flags::ACK_REQUIRED;
    assert_eq!(
        decode_frame(&raw_ephemeral_ack).unwrap_err(),
        ProtocolError::InvalidFlags(frame_flags::EPHEMERAL | frame_flags::ACK_REQUIRED)
    );

    for good in [
        frame_flags::RELIABLE,
        frame_flags::RELIABLE | frame_flags::ACK_REQUIRED,
        frame_flags::EPHEMERAL,
    ] {
        assert!(
            encode_frame(&make_frame(good)).is_ok(),
            "flags 0x{good:02X} must be accepted"
        );
    }
}

#[test]
fn frame_ack_lock_operation_carries_fencing_token_with_zero_branch_sequence() {
    let client_op_id = Uuid::new_v4();
    let ack = FrameAck {
        acked_message_id: 77,
        client_op_id: Some(client_op_id),
        branch_sequence: 0,
        fencing_token: Some(9001),
        accepted: true,
        error_code: None,
    };

    let json = serde_json::to_value(&ack).unwrap();
    assert_eq!(json["acked_message_id"], serde_json::json!(77));
    assert_eq!(json["client_op_id"], serde_json::json!(client_op_id.to_string()));
    assert_eq!(json["branch_sequence"], serde_json::json!(0));
    assert_eq!(json["fencing_token"], serde_json::json!(9001));
    assert_eq!(json["accepted"], serde_json::json!(true));
    let parsed: FrameAck = serde_json::from_value(json).unwrap();
    assert_eq!(parsed, ack);

    // Non-lock acknowledgements omit fencing_token when absent and remain backwards-compatible.
    let without_token = FrameAck {
        fencing_token: None,
        ..ack
    };
    let json = serde_json::to_value(&without_token).unwrap();
    assert!(json.get("fencing_token").is_none());
    let parsed: FrameAck = serde_json::from_value(json).unwrap();
    assert_eq!(parsed, without_token);
}

#[test]
fn branch_updated_event_carries_sequence_and_requires_full_reload() {
    let branch_id = Uuid::new_v4();
    let event = WsEvent::BranchUpdated {
        branch_id,
        head_snapshot_id: None,
        branch_sequence: 1_428,
        requires_full_reload: true,
        review_status: ReviewStatus::QaGate,
        is_release_locked: false,
    };

    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(json["event"], serde_json::json!("BranchUpdated"));
    assert_eq!(json["data"]["branch_sequence"], serde_json::json!(1_428));
    assert_eq!(json["data"]["requires_full_reload"], serde_json::json!(true));
    let parsed: WsEvent = serde_json::from_value(json).unwrap();
    assert_eq!(parsed, event);

    // Backwards-compatible deserialization: older payloads omit the new fields.
    let legacy = serde_json::json!({
        "event": "BranchUpdated",
        "data": {
            "branch_id": branch_id.to_string(),
            "head_snapshot_id": null,
            "review_status": "QA_GATE",
            "is_release_locked": false
        }
    });
    let parsed: WsEvent = serde_json::from_value(legacy).unwrap();
    assert_eq!(
        parsed,
        WsEvent::BranchUpdated {
            branch_id,
            head_snapshot_id: None,
            branch_sequence: 0,
            requires_full_reload: false,
            review_status: ReviewStatus::QaGate,
            is_release_locked: false,
        }
    );
}

#[test]
fn max_safe_js_integer_boundary_is_enforced() {
    assert_eq!(MAX_SAFE_JS_INTEGER, 9_007_199_254_740_991);
    assert_eq!(MAX_SAFE_JS_INTEGER, (1u64 << 53) - 1);
    assert!(is_js_safe_u64(0));
    assert!(is_js_safe_u64(MAX_SAFE_JS_INTEGER));
    assert!(!is_js_safe_u64(MAX_SAFE_JS_INTEGER + 1));
    assert!(!is_js_safe_u64(1u64 << 53));
    assert!(!is_js_safe_u64(u64::MAX));
    assert_eq!(MAX_SAFE_JS_INTEGER as f64 as u64, MAX_SAFE_JS_INTEGER);
    assert_eq!(
        (MAX_SAFE_JS_INTEGER + 2) as f64 as u64,
        MAX_SAFE_JS_INTEGER + 1,
        "first unsafe integer must lose precision as f64"
    );
}
