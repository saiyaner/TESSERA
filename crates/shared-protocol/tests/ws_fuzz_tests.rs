//! Seeded deterministic fuzz tests for the 34-byte binary WebSocket frame codec.

use shared_protocol::ws::{
    decode_frame, encode_frame, frame_flags, is_js_safe_u64, ProtocolError, WsFrame, WsFrameHeader,
    WsMessageType, FRAME_HEADER_BYTES, MAX_FRAME_BYTES, MAX_SAFE_JS_INTEGER, PROTOCOL_MAGIC,
    PROTOCOL_VERSION,
};
use std::collections::HashSet;
use std::time::{Duration, Instant};

const ALL_MESSAGE_TYPES: [WsMessageType; 18] = [
    WsMessageType::UserJoined,
    WsMessageType::UserLeft,
    WsMessageType::CursorMovement,
    WsMessageType::CrdtUpdate,
    WsMessageType::NodeLockAcquired,
    WsMessageType::NodeLockRenewed,
    WsMessageType::NodeLockReleased,
    WsMessageType::NodeLockExpired,
    WsMessageType::AssetProcessingCompleted,
    WsMessageType::BranchUpdated,
    WsMessageType::MergeStatusChanged,
    WsMessageType::ReviewNotification,
    WsMessageType::ReplayFromSequence,
    WsMessageType::AcquireNodeLock,
    WsMessageType::RenewNodeLock,
    WsMessageType::ReleaseNodeLock,
    WsMessageType::FrameAck,
    WsMessageType::ProtocolErrorNotice,
];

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

fn is_valid_flags(flags: u8) -> bool {
    flags == frame_flags::RELIABLE
        || flags == (frame_flags::RELIABLE | frame_flags::ACK_REQUIRED)
        || flags == frame_flags::EPHEMERAL
}

fn valid_flag_bytes() -> [u8; 3] {
    [
        frame_flags::RELIABLE,
        frame_flags::RELIABLE | frame_flags::ACK_REQUIRED,
        frame_flags::EPHEMERAL,
    ]
}

fn expected_valid_message_type(raw: u16) -> bool {
    matches!(raw, 1..=12 | 100..=105)
}

fn make_frame(
    flags: u8,
    message_type: WsMessageType,
    payload: Vec<u8>,
    message_id: u64,
    correlation_id: u64,
    branch_sequence: u64,
) -> WsFrame {
    WsFrame {
        header: WsFrameHeader {
            magic: PROTOCOL_MAGIC,
            protocol_version: PROTOCOL_VERSION,
            flags,
            message_type,
            payload_len: payload.len() as u32,
            message_id,
            correlation_id,
            branch_sequence,
        },
        payload,
    }
}

#[allow(clippy::too_many_arguments)]
fn raw_frame_bytes(
    magic: u16,
    version: u8,
    flags: u8,
    raw_type: u16,
    payload_len: u32,
    message_id: u64,
    correlation_id: u64,
    branch_sequence: u64,
    payload: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(FRAME_HEADER_BYTES + payload.len());
    out.extend_from_slice(&magic.to_be_bytes());
    out.push(version);
    out.push(flags);
    out.extend_from_slice(&raw_type.to_be_bytes());
    out.extend_from_slice(&payload_len.to_be_bytes());
    out.extend_from_slice(&message_id.to_be_bytes());
    out.extend_from_slice(&correlation_id.to_be_bytes());
    out.extend_from_slice(&branch_sequence.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// Asserts that decoding arbitrary bytes never panics and that any accepted frame
/// is canonical: re-encoding it produces byte-identical wire output.
fn assert_decode_never_panics_canonical(bytes: &[u8]) {
    if let Ok(frame) = decode_frame(bytes) {
        assert_eq!(frame.header.magic, PROTOCOL_MAGIC);
        assert_eq!(frame.header.protocol_version, PROTOCOL_VERSION);
        assert!(is_valid_flags(frame.header.flags));
        assert_eq!(frame.header.payload_len as usize, frame.payload.len());
        assert!(FRAME_HEADER_BYTES + frame.payload.len() <= MAX_FRAME_BYTES);
        let reencoded = encode_frame(&frame).expect("decoded frame must re-encode");
        assert_eq!(
            reencoded, bytes,
            "decoded valid frame must round-trip byte-identically"
        );
    }
}

#[test]
fn message_type_discriminants_exhaustively_validated() {
    assert_eq!(ALL_MESSAGE_TYPES.len(), 18);
    let mut valid = 0usize;
    for raw in 0..=u16::MAX {
        match WsMessageType::try_from(raw) {
            Ok(message_type) => {
                assert_eq!(
                    message_type as u16, raw,
                    "valid message type must preserve discriminant"
                );
                assert!(
                    expected_valid_message_type(raw),
                    "discriminant {raw} should not be accepted"
                );
                valid += 1;
            }
            Err(err) => {
                assert_eq!(err, ProtocolError::UnknownMessageType(raw));
                assert!(
                    !expected_valid_message_type(raw),
                    "discriminant {raw} should have been accepted"
                );
            }
        }
    }
    assert_eq!(valid, 18);
    let mut unique = HashSet::new();
    for message_type in ALL_MESSAGE_TYPES {
        assert!(
            unique.insert(message_type as u16),
            "duplicate message type variant"
        );
    }
    assert_eq!(unique.len(), 18);
}

#[test]
fn all_flag_and_message_type_bytes_validated_on_both_paths() {
    let mut cases = 0usize;

    // All 256 flags byte values through both encode and raw decode.
    for flags in 0u8..=u8::MAX {
        let frame = make_frame(flags, WsMessageType::CrdtUpdate, Vec::new(), 1, 2, 3);
        let encoded = encode_frame(&frame);
        if is_valid_flags(flags) {
            let wire = encoded.expect("valid flags must encode");
            assert_eq!(wire[3], flags);
            assert_eq!(
                decode_frame(&wire).expect("valid flags must decode"),
                frame
            );
        } else {
            assert_eq!(
                encoded.unwrap_err(),
                ProtocolError::InvalidFlags(flags),
                "encode flags 0x{flags:02X}"
            );
        }

        let raw = raw_frame_bytes(
            PROTOCOL_MAGIC,
            PROTOCOL_VERSION,
            flags,
            WsMessageType::CrdtUpdate as u16,
            0,
            1,
            2,
            3,
            &[],
        );
        let decoded = decode_frame(&raw);
        if is_valid_flags(flags) {
            let frame = decoded.expect("valid raw flags must decode");
            assert_eq!(frame.header.flags, flags);
            assert!(frame.payload.is_empty());
        } else {
            assert_eq!(
                decoded.unwrap_err(),
                ProtocolError::InvalidFlags(flags),
                "decode flags 0x{flags:02X}"
            );
        }
        cases += 2;
    }

    // All 65,536 message_type discriminants through raw decode.
    for raw_type in 0..=u16::MAX {
        let raw = raw_frame_bytes(
            PROTOCOL_MAGIC,
            PROTOCOL_VERSION,
            frame_flags::RELIABLE,
            raw_type,
            0,
            1,
            2,
            3,
            &[],
        );
        let decoded = decode_frame(&raw);
        if expected_valid_message_type(raw_type) {
            let frame = decoded.expect("known message type must decode");
            assert_eq!(frame.header.message_type as u16, raw_type);
        } else {
            assert_eq!(
                decoded.unwrap_err(),
                ProtocolError::UnknownMessageType(raw_type),
                "raw message type {raw_type}"
            );
        }
        cases += 1;
    }

    // All 256 low message_type bytes through encode->decode when type-safe.
    for low in 0u8..=u8::MAX {
        let raw_type = u16::from(low);
        match WsMessageType::try_from(raw_type) {
            Ok(message_type) => {
                let frame = make_frame(
                    frame_flags::RELIABLE,
                    message_type,
                    Vec::new(),
                    0,
                    0,
                    0,
                );
                let wire = encode_frame(&frame).expect("valid type encodes");
                assert_eq!(decode_frame(&wire).expect("valid type decodes"), frame);
            }
            Err(err) => assert_eq!(err, ProtocolError::UnknownMessageType(raw_type)),
        }
        cases += 1;
    }

    assert!(
        cases >= 256 * 3 + 65_536,
        "expected exhaustive flag/type coverage, ran {cases} cases"
    );
}

#[test]
fn boundary_header_values_and_deterministic_byte_layout() {
    assert!(is_js_safe_u64(0));
    assert!(is_js_safe_u64(1));
    assert!(is_js_safe_u64(MAX_SAFE_JS_INTEGER));
    assert!(!is_js_safe_u64(MAX_SAFE_JS_INTEGER + 1));
    assert!(!is_js_safe_u64(u64::MAX));

    let boundaries = [
        0u64,
        1,
        2,
        MAX_SAFE_JS_INTEGER,
        MAX_SAFE_JS_INTEGER + 1,
        u64::MAX - 1,
        u64::MAX,
        0x0102_0304_0506_0708,
        0xFFFF_FFFF_0000_0000,
    ];
    let mut cases = 0usize;
    for &message_id in &boundaries {
        for &correlation_id in &[0u64, 1, u64::MAX] {
            for &branch_sequence in &[0u64, 1, u64::MAX] {
                let ack_required = branch_sequence == u64::MAX;
                let frame = WsFrame::new_reliable(
                    WsMessageType::CrdtUpdate,
                    message_id,
                    correlation_id,
                    branch_sequence,
                    b"payload".to_vec(),
                    ack_required,
                )
                .expect("valid boundary reliable frame");
                let encoded = encode_frame(&frame).expect("encode boundary frame");
                assert_eq!(
                    encode_frame(&frame).expect("encode deterministic"),
                    encoded
                );
                assert_eq!(
                    decode_frame(&encoded).expect("decode boundary frame"),
                    frame
                );
                cases += 1;
            }
        }
    }
    assert!(cases >= boundaries.len() * 9);

    // Ephemeral constructor preserves zero branch_sequence & boundary IDs.
    for &ids in &[(0u64, 0u64), (1, 1), (u64::MAX, u64::MAX)] {
        let frame = WsFrame::new_ephemeral(
            WsMessageType::CursorMovement,
            ids.0,
            ids.1,
            b"cursor".to_vec(),
        )
        .expect("valid ephemeral frame");
        assert_eq!(frame.header.branch_sequence, 0);
        assert_eq!(frame.header.flags, frame_flags::EPHEMERAL);
        let encoded = encode_frame(&frame).expect("encode ephemeral frame");
        assert_eq!(decode_frame(&encoded).expect("decode ephemeral frame"), frame);
    }

    // Exact Big-Endian wire layout.
    let payload = b"tessera".to_vec();
    let frame = make_frame(
        frame_flags::RELIABLE | frame_flags::ACK_REQUIRED,
        WsMessageType::NodeLockAcquired,
        payload.clone(),
        0x0102_0304_0506_0708,
        0x1112_1314_1516_1718,
        0x2122_2324_2526_2728,
    );
    let encoded = encode_frame(&frame).expect("encode layout frame");
    assert_eq!(encoded.len(), FRAME_HEADER_BYTES + payload.len());
    assert_eq!(&encoded[0..2], &[0x54, 0x53]);
    assert_eq!(encoded[2], PROTOCOL_VERSION);
    assert_eq!(encoded[3], frame_flags::RELIABLE | frame_flags::ACK_REQUIRED);
    assert_eq!(
        u16::from_be_bytes([encoded[4], encoded[5]]),
        WsMessageType::NodeLockAcquired as u16
    );
    assert_eq!(
        u32::from_be_bytes([encoded[6], encoded[7], encoded[8], encoded[9]]) as usize,
        payload.len()
    );
    assert_eq!(
        u64::from_be_bytes(encoded[10..18].try_into().unwrap()),
        0x0102_0304_0506_0708
    );
    assert_eq!(
        u64::from_be_bytes(encoded[18..26].try_into().unwrap()),
        0x1112_1314_1516_1718
    );
    assert_eq!(
        u64::from_be_bytes(encoded[26..34].try_into().unwrap()),
        0x2122_2324_2526_2728
    );
    assert_eq!(&encoded[FRAME_HEADER_BYTES..], payload.as_slice());
    assert_eq!(decode_frame(&encoded).expect("decode layout"), frame);
    assert_eq!(encode_frame(&frame).expect("re-encode layout"), encoded);

    // Magic/version validation on encode and raw decode.
    let base = make_frame(
        frame_flags::RELIABLE,
        WsMessageType::UserJoined,
        Vec::new(),
        0,
        0,
        0,
    );
    for bad_magic in [0u16, 1, 0xFFFF] {
        let mut frame = base.clone();
        frame.header.magic = bad_magic;
        assert_eq!(
            encode_frame(&frame).unwrap_err(),
            ProtocolError::InvalidMagic(bad_magic)
        );
    }
    for bad_version in [0u8, 2, 255] {
        let mut frame = base.clone();
        frame.header.protocol_version = bad_version;
        assert_eq!(
            encode_frame(&frame).unwrap_err(),
            ProtocolError::UnsupportedVersion(bad_version)
        );
    }
    let valid_wire = encode_frame(&base).expect("encode base frame");
    let mut bad_magic_wire = valid_wire.clone();
    bad_magic_wire[0] = 0xDE;
    bad_magic_wire[1] = 0xAD;
    assert_eq!(
        decode_frame(&bad_magic_wire).unwrap_err(),
        ProtocolError::InvalidMagic(0xDEAD)
    );
    for bad_version in [0u8, 2, 255] {
        let mut wire = valid_wire.clone();
        wire[2] = bad_version;
        assert_eq!(
            decode_frame(&wire).unwrap_err(),
            ProtocolError::UnsupportedVersion(bad_version)
        );
    }
}

#[test]
fn zero_length_payload_and_oversize_frames_are_validated() {
    for message_type in ALL_MESSAGE_TYPES {
        for flags in valid_flag_bytes() {
            let branch_sequence = if flags == frame_flags::EPHEMERAL { 0 } else { 7 };
            let frame = make_frame(flags, message_type, Vec::new(), 0, 0, branch_sequence);
            let encoded = encode_frame(&frame).expect("zero-length frame encodes");
            assert_eq!(encoded.len(), FRAME_HEADER_BYTES);
            let decoded = decode_frame(&encoded).expect("zero-length frame decodes");
            assert_eq!(decoded, frame);
            assert!(decoded.payload.is_empty());

            if flags == frame_flags::EPHEMERAL {
                let constructed =
                    WsFrame::new_ephemeral(message_type, 1, 2, Vec::new()).expect("new_ephemeral");
                let wire = encode_frame(&constructed).expect("ephemeral zero payload encodes");
                assert_eq!(decode_frame(&wire).expect("ephemeral zero payload decodes"), constructed);
            } else {
                let ack_required = flags & frame_flags::ACK_REQUIRED != 0;
                let constructed = WsFrame::new_reliable(message_type, 1, 2, 3, Vec::new(), ack_required)
                    .expect("new_reliable");
                assert_eq!(constructed.header.flags, flags);
                let wire = encode_frame(&constructed).expect("reliable zero payload encodes");
                assert_eq!(decode_frame(&wire).expect("reliable zero payload decodes"), constructed);
            }
        }
    }

    let max_payload = MAX_FRAME_BYTES - FRAME_HEADER_BYTES;
    let at_cap = make_frame(
        frame_flags::RELIABLE,
        WsMessageType::CrdtUpdate,
        vec![0xAB; max_payload],
        1,
        0,
        1,
    );
    let encoded = encode_frame(&at_cap).expect("exact cap frame encodes");
    assert_eq!(encoded.len(), MAX_FRAME_BYTES);
    assert_eq!(decode_frame(&encoded).expect("exact cap frame decodes"), at_cap);

    let over_cap = make_frame(
        frame_flags::RELIABLE,
        WsMessageType::CrdtUpdate,
        vec![0xCD; max_payload + 1],
        2,
        0,
        2,
    );
    assert_eq!(
        encode_frame(&over_cap).unwrap_err(),
        ProtocolError::FrameTooLarge {
            size: MAX_FRAME_BYTES + 1,
            max: MAX_FRAME_BYTES,
        }
    );

    // Decode checks the hard cap before inspecting header bytes.
    let oversized_raw = vec![0xFFu8; MAX_FRAME_BYTES + 1];
    assert_eq!(
        decode_frame(&oversized_raw).unwrap_err(),
        ProtocolError::FrameTooLarge {
            size: MAX_FRAME_BYTES + 1,
            max: MAX_FRAME_BYTES,
        }
    );

    // Declared payload length boundary values.
    for declared in [u32::MAX, u32::MAX - 1, 1, 64, 0] {
        let raw = raw_frame_bytes(
            PROTOCOL_MAGIC,
            PROTOCOL_VERSION,
            frame_flags::RELIABLE,
            WsMessageType::CrdtUpdate as u16,
            declared,
            1,
            2,
            3,
            &[],
        );
        if declared == 0 {
            assert!(decode_frame(&raw).is_ok());
        } else {
            assert_eq!(
                decode_frame(&raw).unwrap_err(),
                ProtocolError::PayloadLengthMismatch {
                    declared: declared as usize,
                    actual: 0,
                }
            );
        }
    }

    let extra_payload = raw_frame_bytes(
        PROTOCOL_MAGIC,
        PROTOCOL_VERSION,
        frame_flags::RELIABLE,
        WsMessageType::CrdtUpdate as u16,
        0,
        1,
        2,
        3,
        b"x",
    );
    assert_eq!(
        decode_frame(&extra_payload).unwrap_err(),
        ProtocolError::PayloadLengthMismatch {
            declared: 0,
            actual: 1,
        }
    );

    let mut mismatched = make_frame(
        frame_flags::RELIABLE,
        WsMessageType::CrdtUpdate,
        b"x".to_vec(),
        1,
        2,
        3,
    );
    mismatched.header.payload_len = u32::MAX;
    assert_eq!(
        encode_frame(&mismatched).unwrap_err(),
        ProtocolError::PayloadLengthMismatch {
            declared: u32::MAX as usize,
            actual: 1,
        }
    );
}

#[test]
fn truncated_frames_from_zero_to_33_bytes_are_rejected() {
    let frames = [
        encode_frame(
            &WsFrame::new_reliable(
                WsMessageType::UserJoined,
                1,
                2,
                3,
                b"{\"x\":1}".to_vec(),
                true,
            )
            .expect("reliable frame"),
        )
        .expect("encode reliable frame"),
        encode_frame(
            &WsFrame::new_ephemeral(WsMessageType::CursorMovement, 1, 0, b"abc".to_vec())
                .expect("ephemeral frame"),
        )
        .expect("encode ephemeral frame"),
        encode_frame(&make_frame(
            frame_flags::RELIABLE,
            WsMessageType::ProtocolErrorNotice,
            Vec::new(),
            u64::MAX,
            u64::MAX,
            u64::MAX,
        ))
        .expect("encode boundary frame"),
    ];

    for encoded in &frames {
        for cut in 0..FRAME_HEADER_BYTES {
            assert_eq!(
                decode_frame(&encoded[..cut]).unwrap_err(),
                ProtocolError::FrameTooShort {
                    expected: FRAME_HEADER_BYTES,
                    actual: cut,
                },
                "prefix {cut} of {}-byte frame",
                encoded.len()
            );
        }
        if encoded.len() > FRAME_HEADER_BYTES {
            let declared =
                u32::from_be_bytes([encoded[6], encoded[7], encoded[8], encoded[9]]) as usize;
            for cut in FRAME_HEADER_BYTES..encoded.len() {
                assert_eq!(
                    decode_frame(&encoded[..cut]).unwrap_err(),
                    ProtocolError::PayloadLengthMismatch {
                        declared,
                        actual: cut - FRAME_HEADER_BYTES,
                    },
                    "payload truncation at {cut}"
                );
            }
        }
    }

    // Random byte arrays of every length 0..=33.
    let mut rng = SplitMix64::new(0x5453_0000_0000_0033);
    for len in 0..FRAME_HEADER_BYTES {
        let bytes = rng.fill_bytes(len);
        assert_eq!(
            decode_frame(&bytes).unwrap_err(),
            ProtocolError::FrameTooShort {
                expected: FRAME_HEADER_BYTES,
                actual: len,
            }
        );
    }
}

#[test]
fn round_trip_property_for_every_message_type_and_random_payloads() {
    let mut rng = SplitMix64::new(0xC0DE_5453_2026_0001);
    let payload_lengths = [0usize, 1, 2, 3, 7, 17, 64, 255, 256, 1024];
    let boundary_u64 = [
        0u64,
        1,
        MAX_SAFE_JS_INTEGER,
        MAX_SAFE_JS_INTEGER + 1,
        u64::MAX,
    ];
    let mut cases = 0usize;

    for message_type in ALL_MESSAGE_TYPES {
        for flags in valid_flag_bytes() {
            for &payload_len in &payload_lengths {
                let payload: Vec<u8> = if payload_len == 0 {
                    Vec::new()
                } else {
                    (0..payload_len)
                        .map(|idx| (idx as u8).wrapping_mul(31).wrapping_add(rng.next_byte()))
                        .collect()
                };
                let message_id = boundary_u64[rng.next_usize(boundary_u64.len())];
                let correlation_id = boundary_u64[rng.next_usize(boundary_u64.len())];
                let branch_sequence = if flags == frame_flags::EPHEMERAL {
                    0
                } else {
                    boundary_u64[rng.next_usize(boundary_u64.len())]
                };
                let frame = make_frame(
                    flags,
                    message_type,
                    payload.clone(),
                    message_id,
                    correlation_id,
                    branch_sequence,
                );

                let encoded = encode_frame(&frame).expect("random valid frame encodes");
                assert_eq!(
                    encode_frame(&frame).expect("deterministic encode"),
                    encoded
                );
                assert_eq!(encoded.len(), FRAME_HEADER_BYTES + payload_len);
                assert_eq!(&encoded[0..2], &[0x54, 0x53]);
                assert_eq!(encoded[2], PROTOCOL_VERSION);
                assert_eq!(encoded[3], flags);
                assert_eq!(
                    u16::from_be_bytes([encoded[4], encoded[5]]),
                    message_type as u16
                );
                assert_eq!(
                    u32::from_be_bytes([encoded[6], encoded[7], encoded[8], encoded[9]]) as usize,
                    payload_len
                );
                assert_eq!(
                    u64::from_be_bytes(encoded[10..18].try_into().unwrap()),
                    message_id
                );
                assert_eq!(
                    u64::from_be_bytes(encoded[18..26].try_into().unwrap()),
                    correlation_id
                );
                assert_eq!(
                    u64::from_be_bytes(encoded[26..34].try_into().unwrap()),
                    branch_sequence
                );
                assert_eq!(&encoded[FRAME_HEADER_BYTES..], payload.as_slice());

                let decoded = decode_frame(&encoded).expect("valid frame decodes");
                assert_eq!(decoded, frame, "round-trip must be lossless");
                assert_eq!(
                    encode_frame(&decoded).expect("re-encode decoded frame"),
                    encoded,
                    "re-encode must be byte-identical"
                );
                cases += 1;
            }
        }
    }

    assert_eq!(cases, 18 * 3 * payload_lengths.len());
    assert!(cases >= 500);
}

#[test]
fn seeded_fuzz_2000_random_and_mutated_cases_never_panic() {
    let mut rng = SplitMix64::new(0xF022_5453_0000_0001);
    let began = Instant::now();
    let mut cases = 0usize;

    // 1) Hard-cap oversize inputs are rejected regardless of their contents.
    for &len in &[
        MAX_FRAME_BYTES + 1,
        MAX_FRAME_BYTES + 2,
        MAX_FRAME_BYTES + 64,
        MAX_FRAME_BYTES * 2,
    ] {
        let bytes = rng.fill_bytes(len);
        assert_eq!(
            decode_frame(&bytes).unwrap_err(),
            ProtocolError::FrameTooLarge {
                size: len,
                max: MAX_FRAME_BYTES,
            }
        );
        cases += 1;
    }

    // 2) Completely arbitrary byte arrays across boundary and random lengths.
    for _ in 0..796 {
        let len = match rng.next_usize(5) {
            0 => [0usize, 1, 2, 3, 4, 8, 16, 33, 34, 35][rng.next_usize(10)],
            1 => 256 + rng.next_usize(1024),
            _ => rng.next_usize(512),
        };
        let bytes = rng.fill_bytes(len);
        assert_decode_never_panics_canonical(&bytes);
        cases += 1;
    }

    // 3) Structured random headers with randomized magic/version/flags/type/lengths.
    for _ in 0..800 {
        let magic = if rng.next_usize(4) == 0 {
            rng.next_u32() as u16
        } else {
            PROTOCOL_MAGIC
        };
        let version = if rng.next_usize(4) == 0 {
            rng.next_byte()
        } else {
            PROTOCOL_VERSION
        };
        let flags = rng.next_byte();
        let raw_type = match rng.next_usize(3) {
            0 => (1 + rng.next_usize(12)) as u16,
            1 => (100 + rng.next_usize(6)) as u16,
            _ => rng.next_u32() as u16,
        };
        let actual_payload_len = match rng.next_usize(5) {
            0 => 0,
            1 => 1 + rng.next_usize(12),
            2 => [32usize, 33, 34, 35, 64, 255, 256][rng.next_usize(7)],
            _ => rng.next_usize(128),
        };
        let declared_payload_len = if rng.next_usize(3) == 0 {
            match rng.next_usize(4) {
                0 => 0u32,
                1 => u32::MAX,
                2 => actual_payload_len as u32 + 1,
                _ => actual_payload_len as u32 + rng.next_u32() % 17,
            }
        } else {
            actual_payload_len as u32
        };
        let next_id = |rng: &mut SplitMix64| {
            if rng.next_byte() & 1 == 0 {
                [0u64, 1, u64::MAX][rng.next_usize(3)]
            } else {
                rng.next_u64()
            }
        };
        let message_id = next_id(&mut rng);
        let correlation_id = next_id(&mut rng);
        let branch_sequence = next_id(&mut rng);
        let payload = rng.fill_bytes(actual_payload_len);
        let raw = raw_frame_bytes(
            magic,
            version,
            flags,
            raw_type,
            declared_payload_len,
            message_id,
            correlation_id,
            branch_sequence,
            &payload,
        );

        let result = decode_frame(&raw);
        let expected_ok = magic == PROTOCOL_MAGIC
            && version == PROTOCOL_VERSION
            && is_valid_flags(flags)
            && expected_valid_message_type(raw_type)
            && declared_payload_len == actual_payload_len as u32;
        assert_eq!(
            result.is_ok(),
            expected_ok,
            "structured fuzz acceptance mismatch for type {raw_type}, flags 0x{flags:02X}"
        );
        if let Ok(frame) = result {
            assert_eq!(
                encode_frame(&frame).expect("decoded structured frame re-encodes"),
                raw
            );
        }
        cases += 1;
    }

    // 4) Mutations of a valid encoded frame: bit flips, truncation, extension, length edits.
    let base_frame = WsFrame::new_reliable(
        WsMessageType::CrdtUpdate,
        0x0102_0304_0506_0708,
        0x1112_1314_1516_1718,
        42,
        b"{\"delta\":[1,2,3]}".to_vec(),
        true,
    )
    .expect("base frame");
    let base_wire = encode_frame(&base_frame).expect("base wire");
    for _ in 0..400 {
        let mut mutated = base_wire.clone();
        match rng.next_usize(4) {
            0 => {
                let flips = 1 + rng.next_usize(4);
                for _ in 0..flips {
                    let idx = rng.next_usize(mutated.len());
                    mutated[idx] ^= 1u8 << rng.next_usize(8);
                }
            }
            1 => {
                let cut = rng.next_usize(mutated.len());
                mutated.truncate(cut);
            }
            2 => {
                let extra = 1 + rng.next_usize(32);
                mutated.extend(rng.fill_bytes(extra));
            }
            _ => {
                let bad_len = [0u32, 1, u32::MAX, u32::MAX - 1, mutated.len() as u32]
                    [rng.next_usize(5)];
                mutated[6..10].copy_from_slice(&bad_len.to_be_bytes());
                if rng.next_byte() & 1 == 0 {
                    let idx = rng.next_usize(mutated.len());
                    mutated[idx] ^= 0xA5;
                }
            }
        }
        if mutated.len() > MAX_FRAME_BYTES {
            assert!(matches!(
                decode_frame(&mutated),
                Err(ProtocolError::FrameTooLarge { .. })
            ));
        } else {
            assert_decode_never_panics_canonical(&mutated);
        }
        cases += 1;
    }

    assert!(
        cases >= 2_000,
        "expected 2,000+ fuzz cases, ran {cases} cases"
    );
    assert!(
        began.elapsed() < Duration::from_secs(15),
        "WS fuzz corpus exceeded time budget: {:?}",
        began.elapsed()
    );
}
