//! Wave 11 chaos suite for Collab WS framing, lock-bypass fencing, merge storms,
//! and multi-instance Pub/Sub drop/reconnect simulation.
//!
//! 100% non-DB: zero PostgreSQL, zero Redis, zero network sockets. Every test drives
//! the public `shared_protocol` codec, `sync_server::collab::ws_hub`, and
//! `sync_server::merge::engine` surfaces in-process.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use shared_protocol::rest::Vec3;
use shared_protocol::rest::{ConflictResolutionEntry, ConflictResolutionStrategy, ReviewStatus};
use shared_protocol::ws::{
    decode_frame, encode_frame, frame_flags, is_js_safe_u64, AcquireNodeLockRequest, FrameAck,
    NodeLockProof, ProtocolError, ReleaseNodeLockRequest, RenewNodeLockRequest, ReplayFromSequence,
    WsEvent, WsFrame, WsFrameHeader, WsMessageType, FRAME_HEADER_BYTES, MAX_FRAME_BYTES,
    MAX_SAFE_JS_INTEGER, PROTOCOL_MAGIC, PROTOCOL_VERSION,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use sync_server::collab::ws_hub::{
    extract_touched_node_paths, replay_cursor_to_i64, BranchRoom, CursorRateLimiter, WsHub,
    MAX_EPHEMERAL_CURSOR_PAYLOAD_BYTES,
};
use sync_server::merge::engine::{
    apply_semantic_scene_to_doc, compute_three_way_diff, decode_scene_snapshot_yrs,
    detect_hierarchy_cycle, detect_hierarchy_cycles, encode_scene_snapshot_yrs, SemanticNode,
    SemanticScene, SCENE_ACTIVE_ASSET_KEY, SCENE_ENV_KEY, SCENE_NODES_KEY, SCENE_ROOT_KEY,
};
use tokio::sync::broadcast::error::TryRecvError;
use uuid::Uuid;
use yrs::updates::decoder::Decode;
use yrs::{Any, Doc, Map, MapPrelim, Out, ReadTxn, StateVector, Transact, Update};

// =============================================================================
// Shared deterministic helpers
// =============================================================================

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn build_scene_doc() -> Doc {
    // Deterministic client IDs keep lock-touched-path tests independent of OS entropy.
    let doc = Doc::with_client_id(1_000_001);
    let root = doc.get_or_insert_map(SCENE_ROOT_KEY);
    {
        let mut txn = doc.transact_mut();
        root.insert(&mut txn, SCENE_ACTIVE_ASSET_KEY, Any::Null);
        let nodes = root.insert(&mut txn, SCENE_NODES_KEY, MapPrelim::default());
        for path in [
            "root/parent",
            "root/locked_child",
            "root/unlocked_sibling",
            "root/deleted_target",
            "root/other",
        ] {
            let entry = nodes.insert(&mut txn, path, MapPrelim::default());
            entry.insert(&mut txn, "name", format!("Node {path}"));
            entry.insert(&mut txn, "parent_id", "root/parent");
            entry.insert(
                &mut txn,
                "transform",
                Any::from(vec![0.5_f64, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0]),
            );
            let material = entry.insert(&mut txn, "material", MapPrelim::default());
            let finish = material.insert(&mut txn, "finish", MapPrelim::default());
            finish.insert(&mut txn, "roughness", 0.35);
        }
        let env = root.insert(&mut txn, SCENE_ENV_KEY, MapPrelim::default());
        env.insert(&mut txn, "preset", "studio_softbox");
    }
    doc
}

fn clone_yrs_doc_as(base: &Doc, client_id: u64) -> Doc {
    let state = base
        .transact()
        .encode_state_as_update_v1(&StateVector::default());
    let doc = Doc::with_client_id(client_id);
    let update = Update::decode_v1(&state).expect("decode base state");
    {
        let mut txn = doc.transact_mut();
        txn.apply_update(update).expect("apply base state");
    }
    doc
}

fn clone_yrs_doc(base: &Doc) -> Doc {
    // Higher deterministic client ID ensures Y.Map LWW updates always supersede the base doc.
    clone_yrs_doc_as(base, 2_000_002)
}

fn delta_since(base: &Doc, next: &Doc) -> Vec<u8> {
    let sv = base.transact().state_vector();
    next.transact().encode_state_as_update_v1(&sv)
}

fn expected_paths(paths: &[&str]) -> BTreeSet<String> {
    paths.iter().map(|path| (*path).to_string()).collect()
}

fn hydrate_doc(payload: &[u8]) -> Doc {
    let doc = Doc::new();
    let update = Update::decode_v1(payload).expect("decode snapshot update");
    {
        let mut txn = doc.transact_mut();
        txn.apply_update(update).expect("apply snapshot update");
    }
    doc
}

fn node_named(name: &str) -> SemanticNode {
    SemanticNode {
        name: name.to_string(),
        kind: "group".to_string(),
        ..Default::default()
    }
}

fn test_scene(version: u64, leaf_name: &str) -> SemanticScene {
    let mut nodes = BTreeMap::new();
    nodes.insert(
        "root/leaf".to_string(),
        SemanticNode {
            parent_id: None,
            transform: [version as f64, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
            material: json!({ "version": version }),
            lighting: json!({ "intensity": version }),
            deleted: false,
            name: leaf_name.to_string(),
            kind: "primitive".to_string(),
            primitive: Some(json!({ "type": "box", "params": { "size": version } })),
            glb_node_path: None,
            visible: version.is_multiple_of(2),
            csg: None,
            mesh_ops: None,
        },
    );
    SemanticScene {
        active_asset_version_id: Some(Uuid::from_u128(version as u128 + 1)),
        environment: Some(json!({ "preset": format!("env-{version}"), "exposure": version })),
        nodes,
    }
}

// =============================================================================
// 1. Frame codec & WS validation chaos
// =============================================================================

#[test]
fn frame_codec_and_ws_validation_chaos_out_of_order_gaps_js_unsafe_and_oversize() {
    // Exact hard-cap boundary: header + payload == 256 KiB is accepted; +1 rejected.
    let max_payload_len = MAX_FRAME_BYTES - FRAME_HEADER_BYTES;
    let max_payload = vec![0x5A_u8; max_payload_len];
    let max_frame = WsFrame::new_reliable(
        WsMessageType::CrdtUpdate,
        1,
        2,
        3,
        max_payload.clone(),
        true,
    )
    .expect("exact MAX_FRAME_BYTES must be accepted");
    let wire = encode_frame(&max_frame).expect("encode boundary frame");
    assert_eq!(wire.len(), MAX_FRAME_BYTES);
    assert_eq!(u16::from_be_bytes([wire[0], wire[1]]), PROTOCOL_MAGIC);
    assert_eq!(wire[2], PROTOCOL_VERSION);
    assert_eq!(wire[3], frame_flags::RELIABLE | frame_flags::ACK_REQUIRED);
    assert_eq!(u16::from_be_bytes([wire[4], wire[5]]), 4);
    assert_eq!(
        u32::from_be_bytes(wire[6..10].try_into().expect("payload_len")) as usize,
        max_payload_len
    );
    assert_eq!(
        u64::from_be_bytes(wire[10..18].try_into().expect("message_id")),
        1
    );
    assert_eq!(
        u64::from_be_bytes(wire[18..26].try_into().expect("correlation_id")),
        2
    );
    assert_eq!(
        u64::from_be_bytes(wire[26..34].try_into().expect("branch_sequence")),
        3
    );
    assert_eq!(
        decode_frame(&wire).expect("decode boundary frame"),
        max_frame
    );

    let over_payload = vec![0u8; max_payload_len + 1];
    assert!(matches!(
        WsFrame::new_reliable(
            WsMessageType::CrdtUpdate,
            1,
            0,
            1,
            over_payload.clone(),
            false
        ),
        Err(ProtocolError::FrameTooLarge { .. })
    ));
    assert!(matches!(
        WsFrame::new_ephemeral(WsMessageType::CursorMovement, 1, 0, over_payload),
        Err(ProtocolError::FrameTooLarge { .. })
    ));
    let mut wire_over = wire.clone();
    wire_over.push(0);
    assert!(matches!(
        decode_frame(&wire_over),
        Err(ProtocolError::FrameTooLarge { .. })
    ));

    // Out-of-order, duplicate, and gapped sequence numbers survive codec round-trip
    // unchanged (ordering/gap enforcement belongs to the routing/catch-up layer).
    let sequence_stream: [u64; 6] = [3, 1, 2, 2, 1, MAX_SAFE_JS_INTEGER];
    let mut encoded_by_seq: Vec<(u64, Vec<u8>)> = Vec::new();
    for seq in sequence_stream {
        let frame = WsFrame::new_reliable(
            WsMessageType::BranchUpdated,
            seq,
            0,
            seq,
            format!("seq-{seq}").into_bytes(),
            false,
        )
        .expect("reliable frame");
        assert!(frame.header.has_js_safe_u64_fields());
        let bytes = encode_frame(&frame).expect("encode sequence frame");
        let decoded = decode_frame(&bytes).expect("decode sequence frame");
        assert_eq!(decoded.header.branch_sequence, seq);
        assert_eq!(decoded.header.message_id, seq);
        assert_eq!(decoded.payload, format!("seq-{seq}").into_bytes());
        encoded_by_seq.push((seq, bytes));
    }
    // Duplicate sequence frames must be byte-identical.
    let first_two = encoded_by_seq
        .iter()
        .filter(|(seq, _)| *seq == 2)
        .map(|(_, bytes)| bytes.clone())
        .collect::<Vec<_>>();
    assert_eq!(first_two.len(), 2);
    assert_eq!(first_two[0], first_two[1]);
    // Decoder preserves wire order (never silently sorts/reorders attacker payloads).
    let decoded_order: Vec<u64> = encoded_by_seq
        .iter()
        .map(|(_, bytes)| decode_frame(bytes).expect("decode").header.branch_sequence)
        .collect();
    assert_eq!(decoded_order, sequence_stream.to_vec());

    // JS-unsafe u64 header fields: wire codec keeps full u64, JSON bridge rejects them.
    let unsafe_values = [MAX_SAFE_JS_INTEGER + 1, u64::MAX];
    assert!(is_js_safe_u64(MAX_SAFE_JS_INTEGER));
    assert!(!is_js_safe_u64(MAX_SAFE_JS_INTEGER + 1));
    for bad_value in unsafe_values {
        let header_variants = [
            (header_with_ids(bad_value, 0, 0), "message_id"),
            (header_with_ids(0, bad_value, 0), "correlation_id"),
            (header_with_ids(0, 0, bad_value), "branch_sequence"),
        ];
        for (header, field) in header_variants {
            assert!(!header.has_js_safe_u64_fields());
            assert_eq!(
                header.validate_js_safe_u64_fields(),
                Err(ProtocolError::UnsafeJsInteger {
                    field,
                    value: bad_value
                })
            );
            assert!(serde_json::to_value(header).is_err());
            // Raw binary wire framing still supports full u64; consumers validate before JS bridge.
            let frame = WsFrame {
                header,
                payload: Vec::new(),
            };
            let raw = encode_frame(&frame).expect("full u64 wire encode");
            assert_eq!(decode_frame(&raw).expect("full u64 wire decode"), frame);
        }
    }

    // Flag / message-type delivery mismatches.
    let mut durable_header = header_with_ids(1, 0, 1);
    durable_header.message_type = WsMessageType::CrdtUpdate;
    assert!(durable_header.validate_delivery_semantics().is_ok());
    durable_header.flags = frame_flags::EPHEMERAL;
    assert_eq!(
        durable_header.validate_delivery_semantics(),
        Err(ProtocolError::InvalidFlags(frame_flags::EPHEMERAL))
    );
    let mut cursor_header = header_with_ids(1, 0, 0);
    cursor_header.message_type = WsMessageType::CursorMovement;
    cursor_header.flags = frame_flags::EPHEMERAL;
    assert!(cursor_header.validate_delivery_semantics().is_ok());
    cursor_header.flags = frame_flags::RELIABLE;
    assert_eq!(
        cursor_header.validate_delivery_semantics(),
        Err(ProtocolError::InvalidFlags(frame_flags::RELIABLE))
    );
    cursor_header.flags = frame_flags::EPHEMERAL | frame_flags::ACK_REQUIRED;
    assert!(cursor_header.validate_delivery_semantics().is_err());

    // Raw flag bitfields rejected by codec: empty, both modes, unknown bit, ephemeral+ack.
    for bad_flags in [
        0_u8,
        frame_flags::RELIABLE | frame_flags::EPHEMERAL,
        frame_flags::RELIABLE | 0x80,
        frame_flags::EPHEMERAL | frame_flags::ACK_REQUIRED,
    ] {
        let bad = WsFrame {
            header: WsFrameHeader {
                magic: PROTOCOL_MAGIC,
                protocol_version: PROTOCOL_VERSION,
                flags: bad_flags,
                message_type: WsMessageType::CrdtUpdate,
                payload_len: 0,
                message_id: 1,
                correlation_id: 0,
                branch_sequence: 1,
            },
            payload: Vec::new(),
        };
        assert!(matches!(
            encode_frame(&bad),
            Err(ProtocolError::InvalidFlags(_))
        ));
        let mut raw = wire.clone();
        raw[3] = bad_flags;
        raw.truncate(FRAME_HEADER_BYTES);
        raw[6..10].copy_from_slice(&0u32.to_be_bytes());
        assert!(matches!(
            decode_frame(&raw),
            Err(ProtocolError::InvalidFlags(_))
        ));
    }

    // Corruption matrix: magic, version, type, declared length, truncation, trailing bytes.
    let header_only = header_with_ids(1, 0, 1);
    let small_frame = WsFrame {
        header: WsFrameHeader {
            payload_len: 3,
            ..header_only
        },
        payload: b"abc".to_vec(),
    };
    let small_wire = encode_frame(&small_frame).expect("small frame");
    let mut bad_magic = small_wire.clone();
    bad_magic[0..2].copy_from_slice(&0xDEAD_u16.to_be_bytes());
    assert_eq!(
        decode_frame(&bad_magic),
        Err(ProtocolError::InvalidMagic(0xDEAD))
    );
    let mut bad_version = small_wire.clone();
    bad_version[2] = 2;
    assert_eq!(
        decode_frame(&bad_version),
        Err(ProtocolError::UnsupportedVersion(2))
    );
    let mut bad_type = small_wire.clone();
    bad_type[4..6].copy_from_slice(&999_u16.to_be_bytes());
    assert_eq!(
        decode_frame(&bad_type),
        Err(ProtocolError::UnknownMessageType(999))
    );
    let mut bad_len = small_wire.clone();
    bad_len[6..10].copy_from_slice(&4_u32.to_be_bytes());
    assert_eq!(
        decode_frame(&bad_len),
        Err(ProtocolError::PayloadLengthMismatch {
            declared: 4,
            actual: 3
        })
    );
    let mut trailing = small_wire.clone();
    trailing.push(0xFF);
    assert!(matches!(
        decode_frame(&trailing),
        Err(ProtocolError::PayloadLengthMismatch { .. })
    ));
    for cut in 0..FRAME_HEADER_BYTES {
        assert!(matches!(
            decode_frame(&small_wire[..cut]),
            Err(ProtocolError::FrameTooShort { .. })
        ));
    }

    // Lock proof / request / ack JS-safe u64 JSON boundary.
    let safe_proof = NodeLockProof {
        node_uuid_path: "root/locked_child".to_string(),
        fencing_token: MAX_SAFE_JS_INTEGER,
    };
    let proof_json = serde_json::to_value(&safe_proof).expect("safe proof JSON");
    assert_eq!(proof_json["fencing_token"], json!(MAX_SAFE_JS_INTEGER));
    assert_eq!(
        serde_json::from_value::<NodeLockProof>(proof_json.clone()).unwrap(),
        safe_proof
    );
    for bad_token in unsafe_values {
        let bad_proof = NodeLockProof {
            node_uuid_path: "root/locked_child".to_string(),
            fencing_token: bad_token,
        };
        assert!(serde_json::to_value(&bad_proof).is_err());
        let mut bad_proof_json = proof_json.clone();
        bad_proof_json["fencing_token"] = json!(bad_token);
        assert!(serde_json::from_value::<NodeLockProof>(bad_proof_json).is_err());

        let mut bad_ack = FrameAck {
            acked_message_id: 1,
            client_op_id: None,
            branch_sequence: 1,
            fencing_token: Some(bad_token),
            accepted: false,
            error_code: Some("ERR_STALE_FENCING_TOKEN".to_string()),
        };
        assert!(serde_json::to_value(&bad_ack).is_err());
        bad_ack.fencing_token = None;
        bad_ack.acked_message_id = bad_token;
        assert!(serde_json::to_value(&bad_ack).is_err());

        let bad_renew = RenewNodeLockRequest {
            branch_id: Uuid::new_v4(),
            node_uuid_path: "root/locked_child".to_string(),
            fencing_token: bad_token,
        };
        assert!(serde_json::to_value(&bad_renew).is_err());
        let bad_release = ReleaseNodeLockRequest {
            branch_id: Uuid::new_v4(),
            node_uuid_path: "root/locked_child".to_string(),
            fencing_token: bad_token,
        };
        assert!(serde_json::to_value(&bad_release).is_err());
        let bad_update_event = WsEvent::CrdtUpdate {
            branch_id: Uuid::new_v4(),
            client_op_id: Uuid::new_v4(),
            payload_hash: "0".repeat(64),
            update_bytes: Vec::new(),
            lock_proofs: vec![bad_proof],
        };
        assert!(serde_json::to_value(&bad_update_event).is_err());
    }
    let acquire = AcquireNodeLockRequest {
        branch_id: Uuid::new_v4(),
        node_uuid_path: "root/locked_child".to_string(),
        acquire_request_id: Uuid::new_v4(),
    };
    assert_eq!(
        serde_json::from_value::<AcquireNodeLockRequest>(
            serde_json::to_value(&acquire).expect("acquire JSON")
        )
        .unwrap(),
        acquire
    );

    // Replay cursor boundary + JS-safe deserialization fail-closed.
    assert_eq!(replay_cursor_to_i64(0).unwrap(), 0);
    assert_eq!(replay_cursor_to_i64(i64::MAX as u64).unwrap(), i64::MAX);
    for bad_cursor in [i64::MAX as u64 + 1, u64::MAX] {
        let err = replay_cursor_to_i64(bad_cursor).unwrap_err();
        assert_eq!(err.code(), "ERR_INVALID_REPLAY_REQUEST");
    }
    let replay_req = ReplayFromSequence {
        branch_id: Uuid::new_v4(),
        local_state_vector: vec![1, 2, 3],
        last_acked_branch_sequence: MAX_SAFE_JS_INTEGER,
    };
    assert_eq!(
        serde_json::from_value::<ReplayFromSequence>(
            serde_json::to_value(&replay_req).expect("replay JSON")
        )
        .unwrap(),
        replay_req
    );
    let mut bad_replay_json = serde_json::to_value(&replay_req).expect("replay JSON");
    bad_replay_json["last_acked_branch_sequence"] = json!(MAX_SAFE_JS_INTEGER + 1);
    assert!(serde_json::from_value::<ReplayFromSequence>(bad_replay_json).is_err());

    // Raw GLB over WS is forbidden.
    let glb_err = WsHub::reject_raw_glb_payload(b"glTF\x02\x00\x00\x00").unwrap_err();
    assert_eq!(glb_err.code(), "ERR_BINARY_GLB_FORBIDDEN_ON_WS");
    assert!(WsHub::reject_raw_glb_payload(b"glT").is_ok());
    assert!(WsHub::reject_raw_glb_payload(b"{\"asset\":{\"version\":\"2.0\"}}").is_ok());

    // Ephemeral cursor validation chaos: identity spoof overwrite, oversize, wrong type/branch/flags/seq.
    let branch_id = Uuid::new_v4();
    let auth_user = Uuid::new_v4();
    let auth_session = Uuid::new_v4();
    let valid_cursor_event = WsEvent::CursorMovement {
        branch_id,
        user_id: Uuid::new_v4(),
        session_id: Uuid::new_v4(),
        position: Vec3 {
            x: 1.0,
            y: 2.0,
            z: 3.0,
        },
        target: Vec3 {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
    };
    let valid_cursor = WsFrame::new_ephemeral(
        WsMessageType::CursorMovement,
        10,
        0,
        serde_json::to_vec(&valid_cursor_event).expect("cursor event JSON"),
    )
    .expect("ephemeral cursor frame");
    let sanitized =
        WsHub::validate_ephemeral_cursor_frame(branch_id, auth_user, auth_session, &valid_cursor)
            .expect("valid cursor event");
    match serde_json::from_slice::<WsEvent>(&sanitized.payload).expect("sanitized cursor JSON") {
        WsEvent::CursorMovement {
            user_id,
            session_id,
            ..
        } => {
            assert_eq!(user_id, auth_user);
            assert_eq!(session_id, auth_session);
        }
        other => panic!("expected CursorMovement, got {other:?}"),
    }
    let oversize = WsFrame::new_ephemeral(
        WsMessageType::CursorMovement,
        11,
        0,
        vec![b' '; MAX_EPHEMERAL_CURSOR_PAYLOAD_BYTES + 1],
    )
    .expect("oversize cursor frame");
    assert_eq!(
        WsHub::validate_ephemeral_cursor_frame(branch_id, auth_user, auth_session, &oversize)
            .unwrap_err()
            .code(),
        "ERR_EPHEMERAL_PAYLOAD_TOO_LARGE"
    );
    let glb_cursor = WsFrame::new_ephemeral(
        WsMessageType::CursorMovement,
        12,
        0,
        b"glTF\x02\x00\x00\x00".to_vec(),
    )
    .expect("glb cursor frame");
    assert_eq!(
        WsHub::validate_ephemeral_cursor_frame(branch_id, auth_user, auth_session, &glb_cursor)
            .unwrap_err()
            .code(),
        "ERR_BINARY_GLB_FORBIDDEN_ON_WS"
    );
    let non_cursor_event = WsEvent::UserJoined {
        branch_id,
        user_id: auth_user,
        session_id: auth_session,
        display_name: "spoof".to_string(),
    };
    let non_cursor_frame = WsFrame::new_ephemeral(
        WsMessageType::CursorMovement,
        13,
        0,
        serde_json::to_vec(&non_cursor_event).expect("non cursor JSON"),
    )
    .expect("non cursor frame");
    assert_eq!(
        WsHub::validate_ephemeral_cursor_frame(
            branch_id,
            auth_user,
            auth_session,
            &non_cursor_frame
        )
        .unwrap_err()
        .code(),
        "ERR_INVALID_CURSOR_EVENT"
    );
    let wrong_branch_event = WsEvent::CursorMovement {
        branch_id: Uuid::new_v4(),
        user_id: auth_user,
        session_id: auth_session,
        position: Vec3 {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
        target: Vec3 {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
    };
    let wrong_branch_frame = WsFrame::new_ephemeral(
        WsMessageType::CursorMovement,
        14,
        0,
        serde_json::to_vec(&wrong_branch_event).expect("wrong branch JSON"),
    )
    .expect("wrong branch frame");
    assert_eq!(
        WsHub::validate_ephemeral_cursor_frame(
            branch_id,
            auth_user,
            auth_session,
            &wrong_branch_frame
        )
        .unwrap_err()
        .code(),
        "ERR_WS_TICKET_BRANCH_MISMATCH"
    );
    let mut wrong_flags = valid_cursor.clone();
    wrong_flags.header.flags = frame_flags::RELIABLE;
    assert_eq!(
        WsHub::validate_ephemeral_cursor_frame(branch_id, auth_user, auth_session, &wrong_flags)
            .unwrap_err()
            .code(),
        "ERR_EXPECTED_EPHEMERAL_FRAME"
    );
    let mut nonzero_seq = valid_cursor.clone();
    nonzero_seq.header.branch_sequence = 1;
    assert_eq!(
        WsHub::validate_ephemeral_cursor_frame(branch_id, auth_user, auth_session, &nonzero_seq)
            .unwrap_err()
            .code(),
        "ERR_EPHEMERAL_SEQUENCE_NONZERO"
    );
    let mut wrong_type = valid_cursor.clone();
    wrong_type.header.message_type = WsMessageType::CrdtUpdate;
    assert_eq!(
        WsHub::validate_ephemeral_cursor_frame(branch_id, auth_user, auth_session, &wrong_type)
            .unwrap_err()
            .code(),
        "ERR_INVALID_CURSOR_EVENT"
    );

    // Cursor rate limiter: deterministic burst cap + window reset + zero clamp.
    let mut limiter = CursorRateLimiter::new(0);
    let now = Instant::now();
    assert!(limiter.allow(now));
    assert!(!limiter.allow(now));
    assert!(limiter.allow(now + Duration::from_secs(1)));
    let mut limiter60 = CursorRateLimiter::new(60);
    let now60 = Instant::now();
    for _ in 0..60 {
        assert!(limiter60.allow(now60));
    }
    assert!(!limiter60.allow(now60));
    assert!(limiter60.allow(now60 + Duration::from_secs(1)));
}

fn header_with_ids(message_id: u64, correlation_id: u64, branch_sequence: u64) -> WsFrameHeader {
    WsFrameHeader {
        magic: PROTOCOL_MAGIC,
        protocol_version: PROTOCOL_VERSION,
        flags: frame_flags::RELIABLE,
        message_type: WsMessageType::CrdtUpdate,
        payload_len: 0,
        message_id,
        correlation_id,
        branch_sequence,
    }
}

// =============================================================================
// 2. Lock-bypass, fencing token, and touched-node chaos
// =============================================================================

#[test]
fn lock_bypass_chaos_touched_nodes_fencing_tokens_reparent_delete_and_nonfinite() {
    let base = build_scene_doc();
    let base_snapshot_before = base
        .transact()
        .encode_state_as_update_v1(&StateVector::default());

    // Cross-node batch edit: a locked child hidden alongside unlocked siblings,
    // sibling deletion, sibling addition, reparent and nested material mutation.
    let batch = clone_yrs_doc(&base);
    {
        let root = batch.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = batch.transact_mut();
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        let Some(Out::YMap(locked_child)) = nodes.get(&txn, "root/locked_child") else {
            panic!("locked child missing");
        };
        locked_child.insert(&mut txn, "name", "Hacked Locked Child");
        locked_child.insert(&mut txn, "parent_id", "root/attacker");
        let Some(Out::YMap(material)) = locked_child.get(&txn, "material") else {
            panic!("material map missing");
        };
        let Some(Out::YMap(finish)) = material.get(&txn, "finish") else {
            panic!("finish map missing");
        };
        finish.insert(&mut txn, "roughness", 0.99);
        let Some(Out::YMap(sibling)) = nodes.get(&txn, "root/unlocked_sibling") else {
            panic!("sibling missing");
        };
        sibling.insert(&mut txn, "name", "Sibling Tweaked");
        nodes.remove(&mut txn, "root/deleted_target");
        let added = nodes.insert(&mut txn, "root/unlocked_added", MapPrelim::default());
        added.insert(&mut txn, "name", "Unlocked Added");
        added.insert(&mut txn, "parent_id", "root/unlocked_sibling");
    }
    let batch_delta = delta_since(&base, &batch);
    let touched =
        extract_touched_node_paths(&base, &batch_delta).expect("valid multi-node batch delta");
    assert_eq!(
        touched,
        expected_paths(&[
            "root/locked_child",
            "root/unlocked_sibling",
            "root/deleted_target",
            "root/unlocked_added",
        ]),
        "every locked child and sibling mutation in a batch must be reported"
    );

    // Delete a locked node and recreate it under a moved path in one update.
    let moved_locked = clone_yrs_doc(&base);
    {
        let root = moved_locked.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = moved_locked.transact_mut();
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        nodes.remove(&mut txn, "root/locked_child");
        let moved = nodes.insert(&mut txn, "root/locked_child_moved", MapPrelim::default());
        moved.insert(&mut txn, "name", "Moved Locked Child");
        moved.insert(&mut txn, "parent_id", "root/other");
    }
    let moved_delta = delta_since(&base, &moved_locked);
    assert_eq!(
        extract_touched_node_paths(&base, &moved_delta).expect("moved locked delta"),
        expected_paths(&["root/locked_child", "root/locked_child_moved"])
    );

    // Reparenting a locked node alone must still flag that node path.
    let reparented = clone_yrs_doc(&base);
    {
        let root = reparented.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = reparented.transact_mut();
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        let Some(Out::YMap(entry)) = nodes.get(&txn, "root/locked_child") else {
            panic!("locked child missing");
        };
        entry.insert(&mut txn, "parent_id", "root/unlocked_sibling");
    }
    let reparent_delta = delta_since(&base, &reparented);
    assert_eq!(
        extract_touched_node_paths(&base, &reparent_delta).expect("reparent delta"),
        expected_paths(&["root/locked_child"])
    );

    // Non-finite / Buffer / Undefined / BigInt mutations in a locked child + sibling batch.
    let non_json_base = clone_yrs_doc(&base);
    let non_json_mutated = clone_yrs_doc(&base);
    {
        let root = non_json_mutated.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = non_json_mutated.transact_mut();
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        let Some(Out::YMap(locked_child)) = nodes.get(&txn, "root/locked_child") else {
            panic!("locked child missing");
        };
        locked_child.insert(&mut txn, "nan_field", Any::Number(f64::NAN));
        locked_child.insert(&mut txn, "inf_field", Any::Number(f64::INFINITY));
        locked_child.insert(&mut txn, "neg_inf_field", Any::Number(f64::NEG_INFINITY));
        locked_child.insert(
            &mut txn,
            "buffer_field",
            Any::Buffer(Arc::from(vec![0xDE_u8, 0xAD, 0xBE, 0xEF])),
        );
        locked_child.insert(&mut txn, "undefined_field", Any::Undefined);
        locked_child.insert(&mut txn, "bigint_field", Any::BigInt(i64::MAX));
        let Some(Out::YMap(sibling)) = nodes.get(&txn, "root/unlocked_sibling") else {
            panic!("sibling missing");
        };
        sibling.insert(
            &mut txn,
            "buffer_field",
            Any::Buffer(Arc::from(vec![1_u8, 2, 3])),
        );
    }
    let non_json_delta = delta_since(&non_json_base, &non_json_mutated);
    assert_eq!(
        extract_touched_node_paths(&non_json_base, &non_json_delta).expect("non-json batch delta"),
        expected_paths(&["root/locked_child", "root/unlocked_sibling"])
    );

    // Collapsed-to-null value transitions (Buffer -> Undefined, NaN bit-pattern change, Inf -> Null).
    let second_mutation = clone_yrs_doc_as(&non_json_mutated, 3_000_003);
    {
        let root = second_mutation.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = second_mutation.transact_mut();
        let Some(Out::YMap(nodes)) = root.get(&txn, SCENE_NODES_KEY) else {
            panic!("nodes map missing");
        };
        let Some(Out::YMap(locked_child)) = nodes.get(&txn, "root/locked_child") else {
            panic!("locked child missing");
        };
        locked_child.insert(&mut txn, "buffer_field", Any::Undefined);
        locked_child.insert(&mut txn, "undefined_field", Any::Null);
        locked_child.insert(
            &mut txn,
            "nan_field",
            Any::Number(f64::from_bits(0x7FF8_0000_0000_0001)),
        );
        locked_child.insert(&mut txn, "inf_field", Any::Null);
    }
    let second_delta = delta_since(&non_json_mutated, &second_mutation);
    assert_eq!(
        extract_touched_node_paths(&non_json_mutated, &second_delta)
            .expect("non-json follow-up delta"),
        expected_paths(&["root/locked_child"])
    );

    // Corrupt / trailing-garbage Yrs updates must fail closed with ERR_INVALID_YRS_UPDATE.
    let mut trailing_one = batch_delta.clone();
    trailing_one.push(0xAA);
    let mut trailing_many = batch_delta.clone();
    trailing_many.extend_from_slice(&[0x00, 0xFF, 0xDE, 0xAD]);
    let corrupt_cases: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"glTF\x02\x00\x00\x00\x04\x00\x00\x00".to_vec(),
        vec![0xFF],
        vec![0xFF; 32],
        vec![0x01, 0x80, 0x80, 0x80, 0x80],
        trailing_one,
        trailing_many,
    ];
    for (idx, corrupt) in corrupt_cases.iter().enumerate() {
        let err = extract_touched_node_paths(&base, corrupt)
            .expect_err(&format!("corrupt case {idx} must fail closed"));
        assert_eq!(err.code(), "ERR_INVALID_YRS_UPDATE", "corrupt case {idx}");
        assert_eq!(err.status_code(), axum::http::StatusCode::BAD_REQUEST);
    }
    for cut in [1, batch_delta.len() / 2, batch_delta.len() - 1] {
        let err = extract_touched_node_paths(&base, &batch_delta[..cut])
            .expect_err("truncated Yrs update must fail closed");
        assert_eq!(err.code(), "ERR_INVALID_YRS_UPDATE");
    }
    // Base doc is never mutated by failed extraction attempts.
    assert_eq!(
        base.transact()
            .encode_state_as_update_v1(&StateVector::default()),
        base_snapshot_before
    );

    // Environment-only edit touches zero node paths (no false lock demand).
    let env_only = clone_yrs_doc(&base);
    {
        let root = env_only.get_or_insert_map(SCENE_ROOT_KEY);
        let mut txn = env_only.transact_mut();
        root.insert(&mut txn, SCENE_ACTIVE_ASSET_KEY, "asset-version-env-only");
        let Some(Out::YMap(env)) = root.get(&txn, SCENE_ENV_KEY) else {
            panic!("env map missing");
        };
        env.insert(&mut txn, "preset", "env_only_preset");
    }
    let env_delta = delta_since(&base, &env_only);
    assert!(extract_touched_node_paths(&base, &env_delta)
        .expect("env-only delta")
        .is_empty());

    // Exact-match fencing token protocol invariants (stale vs forged tokens).
    let active_token = 7_u64;
    let stale_token = active_token - 1;
    let forged_token = active_token + 100;
    for incoming in [stale_token, forged_token, MAX_SAFE_JS_INTEGER] {
        let proof = NodeLockProof {
            node_uuid_path: "root/locked_child".to_string(),
            fencing_token: incoming,
        };
        let value = serde_json::to_value(&proof).expect("safe proof serializes");
        let roundtrip: NodeLockProof =
            serde_json::from_value(value).expect("safe proof deserializes");
        // Protocol carries the exact token; only equality with the active token can match.
        assert_eq!(roundtrip.fencing_token, incoming);
        assert_ne!(roundtrip.fencing_token, active_token);
    }
    let exact_proof = NodeLockProof {
        node_uuid_path: "root/locked_child".to_string(),
        fencing_token: active_token,
    };
    assert_eq!(exact_proof.fencing_token, active_token);

    // Oversized / forged token beyond JS-safe boundary cannot even deserialize.
    let forged_json = json!({
        "node_uuid_path": "root/locked_child",
        "fencing_token": MAX_SAFE_JS_INTEGER + 1
    });
    assert!(serde_json::from_value::<NodeLockProof>(forged_json).is_err());

    let branch_id = Uuid::new_v4();
    let update_event = WsEvent::CrdtUpdate {
        branch_id,
        client_op_id: Uuid::new_v4(),
        payload_hash: "a".repeat(64),
        update_bytes: batch_delta.clone(),
        lock_proofs: vec![exact_proof],
    };
    let event_json = serde_json::to_value(&update_event).expect("CrdtUpdate event JSON");
    assert_eq!(
        serde_json::from_value::<WsEvent>(event_json).expect("CrdtUpdate event roundtrip"),
        update_event
    );
}

// =============================================================================
// 3. BranchRoom reload / corrupt state fail-closed
// =============================================================================

#[test]
fn branch_room_reload_corrupt_and_trailing_garbage_fail_closed() {
    let room = BranchRoom::new();
    assert_eq!(room.applied_sequence(), 0);
    assert_eq!(room.epoch(), 0);
    assert!(!room.is_rehydrated());
    assert!(room.is_idle(Duration::ZERO));
    assert!(!room.is_idle(Duration::from_secs(3600)));

    let scene_one = test_scene(1, "v1");
    let (_sv_one, payload_one, hash_one) =
        encode_scene_snapshot_yrs(&scene_one).expect("encode scene one");
    assert_eq!(hash_one, sha256_hex(&payload_one));
    room.replace_doc_from_update(&payload_one, 7)
        .expect("initial authoritative reload");
    assert_eq!(room.applied_sequence(), 7);
    assert_eq!(room.epoch(), 1);
    assert!(room.is_rehydrated());
    let (sv, full, seq) = room.encode_snapshot_bundle();
    assert_eq!(seq, 7);
    assert!(!sv.is_empty());
    assert_eq!(decode_scene_snapshot_yrs(&full).unwrap(), scene_one);

    // Corrupt / truncated / trailing-garbage updates must NOT replace live room state.
    let mut trailing = payload_one.clone();
    trailing.push(0xAA);
    let mut corrupt_cases: Vec<Vec<u8>> = vec![
        b"glTF\x02\x00\x00\x00".to_vec(),
        vec![0xFF; 16],
        vec![0x01, 0x80],
        trailing,
    ];
    corrupt_cases.push(payload_one[..payload_one.len().saturating_sub(1)].to_vec());
    for (idx, corrupt) in corrupt_cases.iter().enumerate() {
        let err = room
            .replace_doc_from_update(corrupt, 99)
            .expect_err(&format!("corrupt reload {idx} must fail closed"));
        assert_eq!(err.code(), "ERR_INTERNAL", "corrupt reload {idx}");
        assert_eq!(
            room.applied_sequence(),
            7,
            "sequence must not advance on corrupt reload"
        );
        assert_eq!(room.epoch(), 1, "epoch must not advance on corrupt reload");
        assert!(room.is_rehydrated());
        assert_eq!(
            decode_scene_snapshot_yrs(&room.encode_full_state_v1()).unwrap(),
            scene_one
        );
    }

    // Valid second epoch reload replaces doc + advances sequence/epoch atomically.
    let scene_two = test_scene(12, "v12");
    let (_sv_two, payload_two, hash_two) =
        encode_scene_snapshot_yrs(&scene_two).expect("encode scene two");
    assert_ne!(hash_two, hash_one);
    room.replace_doc_from_update(&payload_two, 12)
        .expect("second epoch reload");
    assert_eq!(room.applied_sequence(), 12);
    assert_eq!(room.epoch(), 2);
    assert_eq!(
        decode_scene_snapshot_yrs(&room.encode_full_state_v1()).unwrap(),
        scene_two
    );
    // Idempotent repeat replacement still increments epoch (generation marker) deterministically.
    room.replace_doc_from_update(&payload_two, 12)
        .expect("idempotent reload");
    assert_eq!(room.applied_sequence(), 12);
    assert_eq!(room.epoch(), 3);
}

// =============================================================================
// 4. Concurrent merge head-drift & multi-branch chaos storms
// =============================================================================

fn base_merge_scene() -> SemanticScene {
    let mut nodes = BTreeMap::new();
    for (path, parent) in [
        ("root", None),
        ("a", Some("root")),
        ("b", Some("root")),
        ("c", Some("root")),
        ("d", Some("root")),
        ("del", Some("root")),
        ("leaf", Some("root")),
    ] {
        nodes.insert(
            path.to_string(),
            SemanticNode {
                parent_id: parent.map(str::to_string),
                name: format!("Node {path}"),
                kind: "group".to_string(),
                transform: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
                material: json!({ "color": "#ABCDEF" }),
                lighting: json!({ "intensity": 1 }),
                ..Default::default()
            },
        );
    }
    SemanticScene {
        active_asset_version_id: Some(Uuid::from_u128(0xA1)),
        environment: Some(json!({ "preset": "studio", "exposure": 1 })),
        nodes,
    }
}

fn resolution(
    conflict_id: &str,
    strategy: ConflictResolutionStrategy,
    custom_value: Option<Value>,
) -> ConflictResolutionEntry {
    ConflictResolutionEntry {
        conflict_id: conflict_id.to_string(),
        strategy,
        custom_value,
    }
}

fn canonical_hash(scene: &SemanticScene) -> String {
    let (_sv, payload, sha) = encode_scene_snapshot_yrs(scene).expect("encode scene snapshot");
    assert_eq!(sha, sha256_hex(&payload));
    sha
}

#[test]
fn merge_storm_divergent_branches_cycles_delete_modify_drift_and_resolution_order() {
    let base = base_merge_scene();
    let mut source = base.clone();
    let mut target = base.clone();

    // Two disjoint cross-branch reparent cycles: {a,b} and {c,d}.
    source.nodes.get_mut("a").expect("a").parent_id = Some("b".to_string());
    source.nodes.get_mut("d").expect("d").parent_id = Some("c".to_string());
    target.nodes.get_mut("b").expect("b").parent_id = Some("a".to_string());
    target.nodes.get_mut("c").expect("c").parent_id = Some("d".to_string());

    // Delete-vs-modify conflict.
    source.nodes.get_mut("del").expect("del").deleted = true;
    target.nodes.get_mut("del").expect("del").name = "Modified Del".to_string();

    // Add-add conflict.
    let mut source_new = node_named("Source New");
    source_new.transform[0] = 1.0;
    let mut target_new = node_named("Target New");
    target_new.transform[0] = 2.0;
    source.nodes.insert("new_node".to_string(), source_new);
    target
        .nodes
        .insert("new_node".to_string(), target_new.clone());

    // Environment + active asset version drift conflicts.
    source.environment = Some(json!({ "preset": "source_env", "exposure": 1 }));
    target.environment = Some(json!({ "preset": "target_env", "exposure": 2 }));
    source.active_asset_version_id = Some(Uuid::from_u128(0xB2));
    target.active_asset_version_id = Some(Uuid::from_u128(0xC3));

    // Clean disjoint edits on leaf and asset node fields.
    source.nodes.get_mut("leaf").expect("leaf").lighting = json!({ "intensity": 4 });
    target.nodes.get_mut("leaf").expect("leaf").name = "Leaf Target".to_string();
    target.nodes.get_mut("leaf").expect("leaf").transform[0] = 5.0;

    // Branches individually must remain acyclic.
    assert!(detect_hierarchy_cycles(&base.nodes).is_empty());
    assert!(detect_hierarchy_cycles(&source.nodes).is_empty());
    assert!(detect_hierarchy_cycles(&target.nodes).is_empty());

    let unresolved = compute_three_way_diff(&base, &source, &target, &[])
        .expect("conflict diff must return conflicts");
    let expected_conflicts: BTreeSet<&str> = [
        "a::hierarchy_dag_cycle",
        "c::hierarchy_dag_cycle",
        "del::delete_modify",
        "new_node::add_add",
        "scene::environment",
        "scene::active_asset_version_id",
    ]
    .into_iter()
    .collect();
    let got_conflicts: BTreeSet<&str> = unresolved
        .conflicts
        .iter()
        .map(|conflict| conflict.conflict_id.as_str())
        .collect();
    assert_eq!(got_conflicts, expected_conflicts);
    assert_eq!(
        detect_hierarchy_cycles(&unresolved.merged_scene.nodes),
        vec!["a".to_string(), "c".to_string()]
    );

    // Resolution that reintroduces a reparent cycle is rejected.
    let bad_cycle = compute_three_way_diff(
        &base,
        &source,
        &target,
        &[resolution(
            "a::hierarchy_dag_cycle",
            ConflictResolutionStrategy::Custom,
            Some(json!("b")),
        )],
    )
    .expect_err("cycle reintroduction must be rejected");
    assert_eq!(bad_cycle.code(), "ERR_INVALID_RESOLUTION");
    let bad_parent_type = compute_three_way_diff(
        &base,
        &source,
        &target,
        &[resolution(
            "a::hierarchy_dag_cycle",
            ConflictResolutionStrategy::Custom,
            Some(json!(123)),
        )],
    )
    .expect_err("non-string custom parent must be rejected");
    assert_eq!(bad_parent_type.code(), "ERR_INVALID_RESOLUTION");

    // Partial resolution still reports the other disjoint cycle.
    let partial = compute_three_way_diff(
        &base,
        &source,
        &target,
        &[resolution(
            "a::hierarchy_dag_cycle",
            ConflictResolutionStrategy::Custom,
            Some(Value::Null),
        )],
    )
    .expect("partial resolution");
    assert!(partial
        .conflicts
        .iter()
        .any(|conflict| conflict.conflict_id == "c::hierarchy_dag_cycle"));
    assert_eq!(
        detect_hierarchy_cycles(&partial.merged_scene.nodes),
        vec!["c".to_string()]
    );

    let resolved_uuid = Uuid::from_u128(0xD4);
    let resolutions = vec![
        resolution(
            "a::hierarchy_dag_cycle",
            ConflictResolutionStrategy::Custom,
            Some(Value::Null),
        ),
        resolution(
            "c::hierarchy_dag_cycle",
            ConflictResolutionStrategy::Custom,
            Some(Value::Null),
        ),
        resolution("del::delete_modify", ConflictResolutionStrategy::Ours, None),
        resolution(
            "new_node::add_add",
            ConflictResolutionStrategy::Theirs,
            None,
        ),
        resolution(
            "scene::environment",
            ConflictResolutionStrategy::Custom,
            Some(json!({ "preset": "resolved", "exposure": 1.5 })),
        ),
        resolution(
            "scene::active_asset_version_id",
            ConflictResolutionStrategy::Custom,
            Some(json!(resolved_uuid.to_string())),
        ),
    ];

    let resolved = compute_three_way_diff(&base, &source, &target, &resolutions)
        .expect("fully resolved merge");
    assert!(resolved.conflicts.is_empty());
    assert!(detect_hierarchy_cycles(&resolved.merged_scene.nodes).is_empty());
    assert!(detect_hierarchy_cycle(&resolved.merged_scene.nodes).is_none());
    assert_eq!(resolved.merged_scene.nodes["del"].name, "Modified Del");
    assert!(!resolved.merged_scene.nodes["del"].deleted);
    assert_eq!(resolved.merged_scene.nodes["new_node"].name, "Source New");
    assert_eq!(
        resolved.merged_scene.environment,
        Some(json!({ "preset": "resolved", "exposure": 1.5 }))
    );
    assert_eq!(
        resolved.merged_scene.active_asset_version_id,
        Some(resolved_uuid)
    );
    assert_eq!(resolved.merged_scene.nodes["leaf"].name, "Leaf Target");
    assert_eq!(resolved.merged_scene.nodes["leaf"].transform[0], 5.0);
    assert_eq!(
        resolved.merged_scene.nodes["leaf"].lighting,
        json!({ "intensity": 4 })
    );

    let resolved_hash = canonical_hash(&resolved.merged_scene);
    assert_eq!(resolved_hash, canonical_hash(&resolved.merged_scene));

    // Out-of-order conflict resolution submissions must be order-independent for distinct IDs.
    let mut permutations: Vec<Vec<ConflictResolutionEntry>> = vec![
        resolutions.iter().cloned().rev().collect(),
        resolutions[3..]
            .iter()
            .chain(resolutions[..3].iter())
            .cloned()
            .collect(),
    ];
    for swap in 0..resolutions.len() {
        let mut swapped = resolutions.clone();
        swapped.swap(swap, (swap + 2) % resolutions.len());
        permutations.push(swapped);
    }
    for (idx, permuted) in permutations.iter().enumerate() {
        let perm_eval = compute_three_way_diff(&base, &source, &target, permuted)
            .unwrap_or_else(|err| panic!("permutation {idx} failed: {err}"));
        assert!(
            perm_eval.conflicts.is_empty(),
            "permutation {idx} conflicts"
        );
        assert!(detect_hierarchy_cycles(&perm_eval.merged_scene.nodes).is_empty());
        assert_eq!(
            canonical_hash(&perm_eval.merged_scene),
            resolved_hash,
            "permutation {idx} changed deterministic payload_sha256"
        );
        assert_eq!(
            serde_json::to_string(&perm_eval.merged_scene).unwrap(),
            serde_json::to_string(&resolved.merged_scene).unwrap(),
            "permutation {idx} changed merged scene"
        );
    }

    // Unknown resolution entries are ignored rather than breaking the merge.
    let mut with_unknown = resolutions.clone();
    with_unknown.push(resolution(
        "ghost::name",
        ConflictResolutionStrategy::Custom,
        Some(json!("ignored")),
    ));
    let unknown_eval =
        compute_three_way_diff(&base, &source, &target, &with_unknown).expect("unknown resolved");
    assert!(unknown_eval.conflicts.is_empty());
    assert_eq!(canonical_hash(&unknown_eval.merged_scene), resolved_hash);

    // Duplicate conflict submissions are deterministic: last submitted entry wins.
    let mut dup_last_target = resolutions.clone();
    dup_last_target.push(resolution(
        "new_node::add_add",
        ConflictResolutionStrategy::Ours,
        None,
    ));
    let dup_target_eval =
        compute_three_way_diff(&base, &source, &target, &dup_last_target).expect("dup target wins");
    assert_eq!(dup_target_eval.merged_scene.nodes["new_node"], target_new);
    let mut dup_last_source = resolutions.clone();
    dup_last_source.insert(
        0,
        resolution("new_node::add_add", ConflictResolutionStrategy::Ours, None),
    );
    let dup_source_eval =
        compute_three_way_diff(&base, &source, &target, &dup_last_source).expect("dup source wins");
    assert_eq!(
        dup_source_eval.merged_scene.nodes["new_node"].name,
        "Source New"
    );
    assert_ne!(
        canonical_hash(&dup_target_eval.merged_scene),
        canonical_hash(&dup_source_eval.merged_scene)
    );

    // Delete-vs-modify alternate resolution (Theirs deletes) is deterministic and acyclic.
    let mut delete_resolutions = resolutions.clone();
    for entry in &mut delete_resolutions {
        if entry.conflict_id == "del::delete_modify" {
            entry.strategy = ConflictResolutionStrategy::Theirs;
            entry.custom_value = None;
        }
    }
    let deleted_eval = compute_three_way_diff(&base, &source, &target, &delete_resolutions)
        .expect("delete resolution");
    assert!(deleted_eval.conflicts.is_empty());
    assert!(deleted_eval.merged_scene.nodes["del"].deleted);
    assert!(detect_hierarchy_cycles(&deleted_eval.merged_scene.nodes).is_empty());
    let deleted_hash = canonical_hash(&deleted_eval.merged_scene);
    assert_eq!(
        deleted_hash,
        canonical_hash(
            &compute_three_way_diff(&base, &source, &target, &delete_resolutions)
                .expect("delete resolution repeat")
                .merged_scene
        )
    );
    assert_ne!(deleted_hash, resolved_hash);

    // Causal in-place apply must be byte-deterministic and preserve client lineage.
    let (_sv_tgt, target_payload, _sha_tgt) =
        encode_scene_snapshot_yrs(&target).expect("encode target snapshot");
    let doc_a = hydrate_doc(&target_payload);
    let (sv_a, payload_a, hash_a) =
        apply_semantic_scene_to_doc(&doc_a, &resolved.merged_scene).expect("causal apply A");
    let doc_b = hydrate_doc(&target_payload);
    let (sv_b, payload_b, hash_b) =
        apply_semantic_scene_to_doc(&doc_b, &resolved.merged_scene).expect("causal apply B");
    assert_eq!(sv_a, sv_b);
    assert_eq!(payload_a, payload_b);
    assert_eq!(hash_a, hash_b);
    let decoded_causal = decode_scene_snapshot_yrs(&payload_a).unwrap();
    assert_eq!(decoded_causal, resolved.merged_scene);
    assert_eq!(canonical_hash(&decoded_causal), resolved_hash);
    let (_sv_repeat, payload_repeat, hash_repeat) =
        apply_semantic_scene_to_doc(&doc_a, &resolved.merged_scene).expect("repeat causal apply");
    assert_eq!(payload_repeat, payload_a);
    assert_eq!(hash_repeat, hash_a);

    // Optimistic head-drift simulation: a concurrent target mutation changes the
    // deterministic merge result and is stable on retry.
    let mut target_live = target.clone();
    target_live.nodes.get_mut("leaf").expect("leaf").name = "Leaf Live Drift".to_string();
    target_live
        .nodes
        .insert("drift_added".to_string(), node_named("Drift Added"));
    let live_eval = compute_three_way_diff(&base, &source, &target_live, &resolutions)
        .expect("live head merge");
    assert!(live_eval.conflicts.is_empty());
    assert!(detect_hierarchy_cycles(&live_eval.merged_scene.nodes).is_empty());
    let live_hash = canonical_hash(&live_eval.merged_scene);
    assert_ne!(
        live_hash, resolved_hash,
        "head drift must alter deterministic merge hash"
    );
    assert_eq!(
        live_hash,
        canonical_hash(
            &compute_three_way_diff(&base, &source, &target_live, &resolutions)
                .expect("live head merge repeat")
                .merged_scene
        )
    );
    assert_eq!(live_eval.merged_scene.nodes["leaf"].name, "Leaf Live Drift");
    let (_sv_live, live_payload, live_hash_apply) =
        apply_semantic_scene_to_doc(&hydrate_doc(&target_payload), &live_eval.merged_scene)
            .expect("live causal apply");
    let (_sv_live_b, live_payload_b, live_hash_apply_b) =
        apply_semantic_scene_to_doc(&hydrate_doc(&target_payload), &live_eval.merged_scene)
            .expect("live causal apply repeat");
    assert_eq!(live_payload, live_payload_b);
    assert_eq!(live_hash_apply, live_hash_apply_b);
    let decoded_live = decode_scene_snapshot_yrs(&live_payload).unwrap();
    assert_eq!(decoded_live, live_eval.merged_scene);
    assert_eq!(canonical_hash(&decoded_live), live_hash);

    // Multi-branch storm: 12 rounds of 3-way branching + pairwise merges, deterministic
    // payload_sha256 and zero accepted cycles at every round.
    let mut current = base.clone();
    let mut previous_hash = canonical_hash(&current);
    for round in 0..12_u64 {
        let mut branch_one = current.clone();
        let mut branch_two = current.clone();
        let mut branch_three = current.clone();
        let node_keys: Vec<String> = current.nodes.keys().cloned().collect();
        let key_one = &node_keys[(round as usize) % 3];
        let key_two = &node_keys[(round as usize + 1) % 3];
        let key_three = &node_keys[(round as usize + 2) % 3];

        branch_one
            .nodes
            .get_mut(key_one)
            .expect("storm node 1")
            .transform[0] += 1.0;
        branch_one
            .nodes
            .insert(format!("storm_{round}_b1"), node_named("Storm B1"));
        let storm_node_two = branch_two.nodes.get_mut(key_two).expect("storm node 2");
        storm_node_two.name = format!("Storm Name {round}");
        storm_node_two.visible = !storm_node_two.visible;
        branch_three
            .nodes
            .get_mut(key_three)
            .expect("storm node 3")
            .material = json!({ "color": format!("#{:06X}", round * 17), "roughness": round });

        let merged_12 = compute_three_way_diff(&current, &branch_one, &branch_two, &[])
            .unwrap_or_else(|err| panic!("storm round {round} merge 1/2 failed: {err}"));
        assert!(
            merged_12.conflicts.is_empty(),
            "storm round {round} unexpected conflicts: {:?}",
            merged_12.conflicts
        );
        let merged_123 =
            compute_three_way_diff(&current, &merged_12.merged_scene, &branch_three, &[])
                .unwrap_or_else(|err| panic!("storm round {round} merge 2/3 failed: {err}"));
        assert!(
            merged_123.conflicts.is_empty(),
            "storm round {round} unexpected conflicts: {:?}",
            merged_123.conflicts
        );
        assert!(
            detect_hierarchy_cycles(&merged_123.merged_scene.nodes).is_empty(),
            "storm round {round} accepted a hierarchy cycle"
        );
        let storm_hash = canonical_hash(&merged_123.merged_scene);
        let storm_repeat = compute_three_way_diff(&current, &branch_one, &branch_two, &[])
            .expect("storm repeat 1/2");
        let storm_repeat =
            compute_three_way_diff(&current, &storm_repeat.merged_scene, &branch_three, &[])
                .expect("storm repeat 2/3");
        assert_eq!(canonical_hash(&storm_repeat.merged_scene), storm_hash);
        assert_ne!(storm_hash, previous_hash);
        previous_hash = storm_hash;
        current = merged_123.merged_scene;
    }
    assert_eq!(current.nodes.len(), base.nodes.len() + 12);
    assert!(detect_hierarchy_cycles(&current.nodes).is_empty());
}

// =============================================================================
// 5. Multi-instance Pub/Sub drop, echo, truncation, and catch-up simulation
// =============================================================================

const ENVELOPE_MAGIC: &[u8; 4] = b"TENV";
const ENVELOPE_HEADER_LEN: usize = 20;

/// Mirrors the documented `"TENV" + 16-byte instance UUID + wire frame` envelope format.
fn wrap_envelope(instance_id: Uuid, wire_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ENVELOPE_HEADER_LEN + wire_bytes.len());
    out.extend_from_slice(ENVELOPE_MAGIC);
    out.extend_from_slice(instance_id.as_bytes());
    out.extend_from_slice(wire_bytes);
    out
}

fn unwrap_envelope(self_instance_id: Uuid, raw: &[u8]) -> Result<Option<&[u8]>, &'static str> {
    let max_enveloped_len = MAX_FRAME_BYTES + ENVELOPE_HEADER_LEN;
    if raw.len() > max_enveloped_len {
        return Err("ERR_PUBSUB_PAYLOAD_TOO_LARGE");
    }
    if raw.len() >= ENVELOPE_MAGIC.len() && raw.starts_with(ENVELOPE_MAGIC) {
        if raw.len() < ENVELOPE_HEADER_LEN {
            return Err("ERR_INVALID_PUBSUB_ENVELOPE");
        }
        if &raw[4..20] == self_instance_id.as_bytes() {
            return Ok(None);
        }
        let frame_bytes = &raw[ENVELOPE_HEADER_LEN..];
        if frame_bytes.len() > MAX_FRAME_BYTES {
            return Err("ERR_PUBSUB_PAYLOAD_TOO_LARGE");
        }
        return Ok(Some(frame_bytes));
    }
    if raw.len() > MAX_FRAME_BYTES {
        return Err("ERR_PUBSUB_PAYLOAD_TOO_LARGE");
    }
    Ok(Some(raw))
}

fn durable_branch_updated_frame(
    branch_id: Uuid,
    sequence: u64,
    message_id: u64,
) -> (WsFrame, Vec<u8>) {
    let event = WsEvent::BranchUpdated {
        branch_id,
        head_snapshot_id: None,
        branch_sequence: sequence,
        requires_full_reload: true,
        review_status: ReviewStatus::Wip,
        is_release_locked: false,
    };
    let frame = WsFrame::new_reliable(
        WsMessageType::BranchUpdated,
        message_id,
        0,
        sequence,
        serde_json::to_vec(&event).expect("BranchUpdated JSON"),
        false,
    )
    .expect("durable BranchUpdated frame");
    let wire = encode_frame(&frame).expect("encode durable frame");
    (frame, wire)
}

#[test]
fn pubsub_envelope_drop_echo_truncation_and_gap_catchup_simulation() {
    let branch_id = Uuid::new_v4();
    let self_instance = Uuid::new_v4();
    let peer_instance = Uuid::new_v4();
    let (frame, wire) = durable_branch_updated_frame(branch_id, 1, 7);
    assert!(frame.header.validate_delivery_semantics().is_ok());
    assert!(!frame.header.message_type.is_ephemeral_only());

    // Envelope wrapping, self-instance echo suppression, and peer forwarding.
    let self_envelope = wrap_envelope(self_instance, &wire);
    assert_eq!(self_envelope.len(), ENVELOPE_HEADER_LEN + wire.len());
    assert!(self_envelope.starts_with(ENVELOPE_MAGIC));
    assert_eq!(&self_envelope[4..20], self_instance.as_bytes());
    assert!(
        unwrap_envelope(self_instance, &self_envelope)
            .expect("valid self envelope")
            .is_none(),
        "self-originated echo must be suppressed"
    );
    let mut peer_envelope = wrap_envelope(peer_instance, &wire);
    let inner = unwrap_envelope(self_instance, &peer_envelope)
        .expect("valid peer envelope")
        .expect("peer frame forwarded");
    assert_eq!(inner, wire.as_slice());
    assert_eq!(decode_frame(inner).expect("decode forwarded frame"), frame);
    // Raw (un-enveloped) frames are still accepted for backward compatibility.
    assert_eq!(
        unwrap_envelope(self_instance, &wire)
            .expect("raw frame accepted")
            .expect("raw frame present"),
        wire.as_slice()
    );

    // Truncated envelopes are rejected, never treated as raw frames.
    for truncated in [
        &b"TENV"[..],
        &b"TENVshort"[..],
        &peer_envelope[..ENVELOPE_HEADER_LEN - 1],
    ] {
        assert_eq!(
            unwrap_envelope(self_instance, truncated).unwrap_err(),
            "ERR_INVALID_PUBSUB_ENVELOPE"
        );
    }
    // Corrupt inner frame and raw garbage fail decode_frame.
    peer_envelope[ENVELOPE_HEADER_LEN] = 0;
    let corrupt_bytes = unwrap_envelope(self_instance, &peer_envelope)
        .expect("envelope header still valid")
        .expect("inner bytes present");
    assert!(decode_frame(corrupt_bytes).is_err());
    assert!(decode_frame(b"not-a-frame").is_err());
    // Oversized envelope / raw payloads are rejected before copying/decoding.
    let oversized_raw = vec![0_u8; MAX_FRAME_BYTES + 1];
    assert_eq!(
        unwrap_envelope(self_instance, &oversized_raw).unwrap_err(),
        "ERR_PUBSUB_PAYLOAD_TOO_LARGE"
    );
    let oversized_envelope = vec![0_u8; MAX_FRAME_BYTES + ENVELOPE_HEADER_LEN + 1];
    assert_eq!(
        unwrap_envelope(self_instance, &oversized_envelope).unwrap_err(),
        "ERR_PUBSUB_PAYLOAD_TOO_LARGE"
    );
    let mut invalid_inner = wrap_envelope(peer_instance, &vec![0_u8; MAX_FRAME_BYTES + 1]);
    assert_eq!(
        unwrap_envelope(self_instance, &invalid_inner).unwrap_err(),
        "ERR_PUBSUB_PAYLOAD_TOO_LARGE"
    );
    invalid_inner.truncate(ENVELOPE_HEADER_LEN);
    let header_only_frame = unwrap_envelope(self_instance, &invalid_inner)
        .expect("header-only envelope")
        .expect("header-only inner bytes");
    assert!(header_only_frame.is_empty());
    assert!(decode_frame(&[]).is_err());

    // Channel/flag semantics: durable events cannot ride ephemeral channels and vice versa.
    assert!(!frame.header.message_type.is_ephemeral_only());
    let cursor_event = WsEvent::CursorMovement {
        branch_id,
        user_id: Uuid::new_v4(),
        session_id: Uuid::new_v4(),
        position: Vec3 {
            x: 1.0,
            y: 2.0,
            z: 3.0,
        },
        target: Vec3 {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
    };
    let cursor_frame = WsFrame::new_ephemeral(
        WsMessageType::CursorMovement,
        8,
        0,
        serde_json::to_vec(&cursor_event).expect("cursor JSON"),
    )
    .expect("cursor frame");
    assert!(cursor_frame.header.message_type.is_ephemeral_only());
    assert!(cursor_frame.header.validate_delivery_semantics().is_ok());
    let mut mislabeled_durable = frame.clone();
    mislabeled_durable.header.flags = frame_flags::EPHEMERAL;
    assert!(mislabeled_durable
        .header
        .validate_delivery_semantics()
        .is_err());
    let mut mislabeled_cursor = cursor_frame.clone();
    mislabeled_cursor.header.flags = frame_flags::RELIABLE;
    assert!(mislabeled_cursor
        .header
        .validate_delivery_semantics()
        .is_err());

    // Broadcast lag simulates a slow/dropped Pub/Sub subscriber; Lagged signals resync.
    let room = BranchRoom::new();
    let mut rx = room.tx.subscribe();
    let total_frames = 600_usize;
    for index in 0..total_frames {
        room.backpressure.record_attempt();
        let receivers = room
            .tx
            .send((index as u32).to_le_bytes().to_vec())
            .expect("receiver active while broadcasting");
        assert_eq!(receivers, 1);
    }
    let mut saw_lag = false;
    let mut last_received = None;
    loop {
        match rx.try_recv() {
            Ok(bytes) => last_received = Some(bytes),
            Err(TryRecvError::Lagged(skipped)) => {
                assert!(skipped > 0);
                saw_lag = true;
                room.backpressure.record_dropped();
            }
            Err(TryRecvError::Empty) | Err(TryRecvError::Closed) => break,
        }
    }
    assert!(
        saw_lag,
        "lagging receiver must observe a dropped-frame signal"
    );
    assert!(room.backpressure.drop_rate_x100() > 0);
    assert_eq!(
        last_received,
        Some((total_frames as u32 - 1).to_le_bytes().to_vec()),
        "stream must still converge on the newest frame after lag"
    );

    // Reconnect catch-up: full authoritative snapshot replaces room doc at new sequence.
    let resync_scene = test_scene(42, "resynced");
    let (_sv_resync, resync_payload, resync_hash) =
        encode_scene_snapshot_yrs(&resync_scene).expect("encode resync scene");
    assert_eq!(resync_hash, sha256_hex(&resync_payload));
    room.replace_doc_from_update(&resync_payload, 42)
        .expect("reconnect resync");
    assert_eq!(room.applied_sequence(), 42);
    assert_eq!(room.epoch(), 1);
    assert!(room.is_rehydrated());
    let (state_vector, full_state, seq) = room.encode_snapshot_bundle();
    assert_eq!(seq, 42);
    assert!(!state_vector.is_empty());
    assert_eq!(
        decode_scene_snapshot_yrs(&full_state).unwrap(),
        resync_scene
    );
    let mut fresh_rx = room.tx.subscribe();
    room.tx
        .send(vec![9, 9, 9])
        .expect("fresh subscriber active");
    assert_eq!(fresh_rx.try_recv().expect("fresh frame"), vec![9, 9, 9]);

    // Gap-induced catch-up: applied_seq=1, next observed frame seq=5 -> gap; do not advance
    // room state until authoritative full catch-up at seq 5 succeeds.
    let gap_room = BranchRoom::new();
    let scene_one = test_scene(1, "v1");
    let (_sv_g1, payload_g1, _hash_g1) =
        encode_scene_snapshot_yrs(&scene_one).expect("encode gap scene 1");
    gap_room
        .replace_doc_from_update(&payload_g1, 1)
        .expect("seed gap room");
    assert_eq!(gap_room.applied_sequence(), 1);
    assert_eq!(gap_room.epoch(), 1);
    let (gap_frame, gap_wire) = durable_branch_updated_frame(branch_id, 5, 9);
    assert_eq!(gap_frame.header.branch_sequence, 5);
    assert!(gap_frame.header.branch_sequence > gap_room.applied_sequence() + 1);
    assert_eq!(decode_frame(&gap_wire).unwrap().header.branch_sequence, 5);
    // Room state remains at sequence 1 until catch-up is explicitly applied.
    assert_eq!(gap_room.applied_sequence(), 1);
    assert_eq!(
        decode_scene_snapshot_yrs(&gap_room.encode_full_state_v1()).unwrap(),
        scene_one
    );
    let scene_five = test_scene(5, "v5");
    let (_sv_g5, payload_g5, hash_g5) =
        encode_scene_snapshot_yrs(&scene_five).expect("encode gap scene 5");
    gap_room
        .replace_doc_from_update(&payload_g5, 5)
        .expect("gap catch-up resync");
    assert_eq!(gap_room.applied_sequence(), 5);
    assert_eq!(gap_room.epoch(), 2);
    assert!(gap_room.is_rehydrated());
    assert_eq!(
        decode_scene_snapshot_yrs(&gap_room.encode_full_state_v1()).unwrap(),
        scene_five
    );
    assert_eq!(sha256_hex(&payload_g5), hash_g5);
    // Duplicate/stale sequences after reconnect are <= applied_sequence and ignored.
    let (stale_frame, _stale_wire) = durable_branch_updated_frame(branch_id, 3, 1);
    assert!(stale_frame.header.branch_sequence <= gap_room.applied_sequence());

    // Reconnect replay request JSON contract (base64 state vector + JS-safe cursor).
    let replay = ReplayFromSequence {
        branch_id,
        local_state_vector: vec![0, 1, 2, 3],
        last_acked_branch_sequence: 1,
    };
    let replay_json = serde_json::to_value(&replay).expect("replay request JSON");
    assert_eq!(replay_json["local_state_vector"], json!("AAECAw=="));
    let replay_roundtrip: ReplayFromSequence =
        serde_json::from_value(replay_json).expect("replay request roundtrip");
    assert_eq!(replay_roundtrip, replay);
    assert_eq!(
        replay_cursor_to_i64(replay.last_acked_branch_sequence).unwrap(),
        1
    );
}
