//! TESSERA v3.1 Binary WebSocket Wire Protocol & 12 Spatial Collaboration Events.
//!
//! ## Wire Layout (Big-Endian, Fixed Header + Variable Payload, Hard Cap = 256 KiB)
//!
//! | Offset | Size | Field              | Notes                                        |
//! |--------|------|--------------------|----------------------------------------------|
//! | `0..2` | 2 B  | `magic`            | `0x5453` (`"TS"`)                            |
//! | `2`    | 1 B  | `protocol_version` | `1`                                          |
//! | `3`    | 1 B  | `flags`            | `RELIABLE=1<<0`, `EPHEMERAL=1<<1`, `ACK=1<<2`|
//! | `4..6` | 2 B  | `message_type`     | `WsMessageType` discriminant (`u16`)         |
//! | `6..10`| 4 B  | `payload_len`      | Byte length of `payload` (`u32`)             |
//! |`10..18`| 8 B  | `message_id`       | Sender-monotonic frame ID (`u64`)            |
//! |`18..26`| 8 B  | `correlation_id`   | Correlates ACKs / replies (`u64`)            |
//! |`26..34`| 8 B  | `branch_sequence`  | Authoritative branch seq (`0` for ephemeral) |
//!
//! Total exact Big-Endian wire header size = `2 + 1 + 1 + 2 + 4 + 8 + 8 + 8 = 34` bytes.
//! Total frame size (`FRAME_HEADER_BYTES + payload.len()`) is strictly capped at
//! `MAX_FRAME_BYTES = 262_144` bytes (256 KiB).

use crate::rest::{AnnotationSeverity, ArtifactType, MergeStatus, ReviewStatus, Vec3};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tsify::Tsify;
use uuid::Uuid;

/// Base64 wire encoding for binary blobs inside JSON event payloads
/// (~33% inflation instead of ~300% for JSON number arrays).
pub mod serde_b64 {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let encoded = String::deserialize(d)?;
        STANDARD.decode(encoded).map_err(serde::de::Error::custom)
    }
}

/// Fixed magic bytes at the start of every binary WebSocket frame (`"TS"` = `0x5453`).
pub const PROTOCOL_MAGIC: u16 = 0x5453;

/// Current binary WebSocket protocol version.
pub const PROTOCOL_VERSION: u8 = 1;

/// Exact Big-Endian wire header size in bytes (`2 + 1 + 1 + 2 + 4 + 8 + 8 + 8 = 34`).
pub const FRAME_HEADER_BYTES: usize = 34;

/// Hard maximum total frame size (header + payload) = 256 KiB.
pub const MAX_FRAME_BYTES: usize = 256 * 1024;

/// Largest integer that can be represented exactly by a JavaScript `number`
/// (`2^53 - 1 = 9_007_199_254_740_991`).
///
/// JSON payload fields typed as `u64` are decoded by JavaScript engines as IEEE-754
/// doubles, so values above this bound silently lose precision. Wire header fields
/// remain full `u64` Big-Endian integers; callers should validate any JSON-encoded
/// sequence/token fields with [`is_js_safe_u64`] before crossing into JS.
pub const MAX_SAFE_JS_INTEGER: u64 = (1u64 << 53) - 1;

/// Returns `true` if `v` is within JavaScript's safe integer range
/// (`0..=MAX_SAFE_JS_INTEGER`).
pub const fn is_js_safe_u64(v: u64) -> bool {
    v <= MAX_SAFE_JS_INTEGER
}

fn ensure_js_safe_u64(v: u64) -> Result<u64, ProtocolError> {
    if is_js_safe_u64(v) {
        Ok(v)
    } else {
        Err(ProtocolError::UnsafeJsInteger {
            field: "json_u64",
            value: v,
        })
    }
}

/// Serde helper enforcing JavaScript's `Number.MAX_SAFE_INTEGER` boundary on every
/// `u64` field that crosses the JSON/REST/WS contract into TypeScript (`SA3-19`).
pub mod js_safe_u64 {
    use super::ensure_js_safe_u64;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        let safe = ensure_js_safe_u64(*value).map_err(serde::ser::Error::custom)?;
        serializer.serialize_u64(safe)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        let value = u64::deserialize(deserializer)?;
        ensure_js_safe_u64(value).map_err(serde::de::Error::custom)
    }
}

/// Optional counterpart of [`js_safe_u64`] for nullable `u64` protocol fields.
pub mod js_safe_u64_opt {
    use super::ensure_js_safe_u64;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        value: &Option<u64>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(v) => {
                let safe = ensure_js_safe_u64(*v).map_err(serde::ser::Error::custom)?;
                serializer.serialize_some(&safe)
            }
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<u64>, D::Error> {
        match Option::<u64>::deserialize(deserializer)? {
            Some(value) => ensure_js_safe_u64(value)
                .map(Some)
                .map_err(serde::de::Error::custom),
            None => Ok(None),
        }
    }
}

/// Bit flags controlling delivery semantics for each WebSocket frame.
pub mod frame_flags {
    pub const RELIABLE: u8 = 1 << 0;
    pub const EPHEMERAL: u8 = 1 << 1;
    pub const ACK_REQUIRED: u8 = 1 << 2;
    pub const KNOWN_MASK: u8 = RELIABLE | EPHEMERAL | ACK_REQUIRED;
}

/// Binary WebSocket framing and validation errors.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    #[error("frame too short: expected at least {expected} header bytes, got {actual}")]
    FrameTooShort { expected: usize, actual: usize },

    #[error("frame exceeds 256 KiB hard cap: {size} bytes > {max} bytes")]
    FrameTooLarge { size: usize, max: usize },

    #[error("invalid protocol magic: 0x{0:04X} (expected 0x5453)")]
    InvalidMagic(u16),

    #[error("unsupported protocol version: {0} (expected 1)")]
    UnsupportedVersion(u8),

    #[error("invalid frame flags: 0x{0:02X}")]
    InvalidFlags(u8),

    #[error("unknown WebSocket message_type discriminant: {0}")]
    UnknownMessageType(u16),

    #[error("payload length mismatch: header declared {declared} bytes, actual buffer has {actual}")]
    PayloadLengthMismatch { declared: usize, actual: usize },

    #[error("header field {field}={value} exceeds JavaScript safe integer boundary")]
    UnsafeJsInteger { field: &'static str, value: u64 },
}

/// Discriminant table for binary WebSocket messages (`u16` Big-Endian).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Tsify)]
#[repr(u16)]
pub enum WsMessageType {
    // 12 Domain Broadcast & Collaboration Events
    UserJoined = 1,
    UserLeft = 2,
    CursorMovement = 3,
    CrdtUpdate = 4,
    NodeLockAcquired = 5,
    NodeLockRenewed = 6,
    NodeLockReleased = 7,
    NodeLockExpired = 8,
    AssetProcessingCompleted = 9,
    BranchUpdated = 10,
    MergeStatusChanged = 11,
    ReviewNotification = 12,

    // Client Control, Sync Catch-Up & Ack Frames
    ReplayFromSequence = 100,
    AcquireNodeLock = 101,
    RenewNodeLock = 102,
    ReleaseNodeLock = 103,
    FrameAck = 104,
    ProtocolErrorNotice = 105,
}

impl TryFrom<u16> for WsMessageType {
    type Error = ProtocolError;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::UserJoined),
            2 => Ok(Self::UserLeft),
            3 => Ok(Self::CursorMovement),
            4 => Ok(Self::CrdtUpdate),
            5 => Ok(Self::NodeLockAcquired),
            6 => Ok(Self::NodeLockRenewed),
            7 => Ok(Self::NodeLockReleased),
            8 => Ok(Self::NodeLockExpired),
            9 => Ok(Self::AssetProcessingCompleted),
            10 => Ok(Self::BranchUpdated),
            11 => Ok(Self::MergeStatusChanged),
            12 => Ok(Self::ReviewNotification),
            100 => Ok(Self::ReplayFromSequence),
            101 => Ok(Self::AcquireNodeLock),
            102 => Ok(Self::RenewNodeLock),
            103 => Ok(Self::ReleaseNodeLock),
            104 => Ok(Self::FrameAck),
            105 => Ok(Self::ProtocolErrorNotice),
            other => Err(ProtocolError::UnknownMessageType(other)),
        }
    }
}

/// Delivery semantics of a message type (`SA3-20`):
/// `CursorMovement` is best-effort ephemeral, every other protocol event is durable
/// and must travel on a `RELIABLE` frame.
impl WsMessageType {
    /// Returns `true` for best-effort ephemeral-only events (`CursorMovement`).
    pub const fn is_ephemeral_only(self) -> bool {
        matches!(self, Self::CursorMovement)
    }

    /// Returns `true` when the event is durable and requires `RELIABLE` delivery.
    pub const fn is_durable(self) -> bool {
        !self.is_ephemeral_only()
    }
}

/// Fixed Big-Endian header prefixing every binary WebSocket frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Tsify)]
pub struct WsFrameHeader {
    pub magic: u16,
    pub protocol_version: u8,
    pub flags: u8,
    pub message_type: WsMessageType,
    pub payload_len: u32,
    pub message_id: u64,
    pub correlation_id: u64,
    pub branch_sequence: u64,
}

#[derive(Serialize, Deserialize)]
struct WsFrameHeaderSerde {
    magic: u16,
    protocol_version: u8,
    flags: u8,
    message_type: WsMessageType,
    payload_len: u32,
    message_id: u64,
    correlation_id: u64,
    branch_sequence: u64,
}

impl Serialize for WsFrameHeader {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.validate_js_safe_u64_fields()
            .map_err(serde::ser::Error::custom)?;
        WsFrameHeaderSerde {
            magic: self.magic,
            protocol_version: self.protocol_version,
            flags: self.flags,
            message_type: self.message_type,
            payload_len: self.payload_len,
            message_id: self.message_id,
            correlation_id: self.correlation_id,
            branch_sequence: self.branch_sequence,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for WsFrameHeader {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let helper = WsFrameHeaderSerde::deserialize(deserializer)?;
        let header = Self {
            magic: helper.magic,
            protocol_version: helper.protocol_version,
            flags: helper.flags,
            message_type: helper.message_type,
            payload_len: helper.payload_len,
            message_id: helper.message_id,
            correlation_id: helper.correlation_id,
            branch_sequence: helper.branch_sequence,
        };
        header
            .validate_js_safe_u64_fields()
            .map_err(serde::de::Error::custom)?;
        Ok(header)
    }
}

// On the wire `message_type` is encoded as its numeric `u16` discriminant and the
// three `u64` fields are full Big-Endian integers. The Tsify contract exposes the
// discriminant as the string literal union [`WsMessageType`] and the `u64` fields as
// JS `number`s, so the serde JSON boundary validates them with
// [`WsFrameHeader::validate_js_safe_u64_fields`] (wire framing itself keeps full u64).
impl WsFrameHeader {
    /// Returns the numeric Big-Endian `u16` wire discriminant for `message_type`.
    pub const fn message_type_u16(&self) -> u16 {
        self.message_type as u16
    }

    /// Returns `true` when all JSON-bridged `u64` header fields fit in JavaScript's
    /// safe integer range (`0..=MAX_SAFE_JS_INTEGER`).
    pub const fn has_js_safe_u64_fields(&self) -> bool {
        is_js_safe_u64(self.message_id)
            && is_js_safe_u64(self.correlation_id)
            && is_js_safe_u64(self.branch_sequence)
    }

    /// Rejects any `u64` header field that would lose precision when represented
    /// as a JavaScript `number` across a JSON bridge.
    pub fn validate_js_safe_u64_fields(&self) -> Result<(), ProtocolError> {
        for (field, value) in [
            ("message_id", self.message_id),
            ("correlation_id", self.correlation_id),
            ("branch_sequence", self.branch_sequence),
        ] {
            if !is_js_safe_u64(value) {
                return Err(ProtocolError::UnsafeJsInteger { field, value });
            }
        }
        Ok(())
    }

    /// Enforces delivery semantics between the frame flags and the message type:
    /// durable events (everything except `CursorMovement`) MUST carry `RELIABLE`
    /// while `CursorMovement` MUST carry `EPHEMERAL` (`SA3-20`).
    pub fn validate_delivery_semantics(&self) -> Result<(), ProtocolError> {
        let is_reliable = (self.flags & frame_flags::RELIABLE) != 0;
        let is_ephemeral = (self.flags & frame_flags::EPHEMERAL) != 0;
        if self.message_type.is_ephemeral_only() {
            if !is_ephemeral || is_reliable || (self.flags & frame_flags::ACK_REQUIRED) != 0 {
                return Err(ProtocolError::InvalidFlags(self.flags));
            }
        } else if !is_reliable || is_ephemeral {
            return Err(ProtocolError::InvalidFlags(self.flags));
        }
        Ok(())
    }
}

/// Complete binary WebSocket frame (`header` + `payload`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsFrame {
    pub header: WsFrameHeader,
    pub payload: Vec<u8>,
}

impl WsFrame {
    /// Constructs a durable (`RELIABLE`) frame with strict size validation.
    pub fn new_reliable(
        message_type: WsMessageType,
        message_id: u64,
        correlation_id: u64,
        branch_sequence: u64,
        payload: Vec<u8>,
        ack_required: bool,
    ) -> Result<Self, ProtocolError> {
        let total = FRAME_HEADER_BYTES.saturating_add(payload.len());
        if total > MAX_FRAME_BYTES {
            return Err(ProtocolError::FrameTooLarge {
                size: total,
                max: MAX_FRAME_BYTES,
            });
        }
        let mut flags = frame_flags::RELIABLE;
        if ack_required {
            flags |= frame_flags::ACK_REQUIRED;
        }
        Ok(Self {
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
        })
    }

    /// Constructs a best-effort (`EPHEMERAL`) frame (e.g. 30–60 Hz `CursorMovement`).
    pub fn new_ephemeral(
        message_type: WsMessageType,
        message_id: u64,
        correlation_id: u64,
        payload: Vec<u8>,
    ) -> Result<Self, ProtocolError> {
        let total = FRAME_HEADER_BYTES.saturating_add(payload.len());
        if total > MAX_FRAME_BYTES {
            return Err(ProtocolError::FrameTooLarge {
                size: total,
                max: MAX_FRAME_BYTES,
            });
        }
        Ok(Self {
            header: WsFrameHeader {
                magic: PROTOCOL_MAGIC,
                protocol_version: PROTOCOL_VERSION,
                flags: frame_flags::EPHEMERAL,
                message_type,
                payload_len: payload.len() as u32,
                message_id,
                correlation_id,
                branch_sequence: 0,
            },
            payload,
        })
    }
}

fn validate_flags(flags: u8) -> Result<(), ProtocolError> {
    // Reject any unknown flag bits.
    if (flags & !frame_flags::KNOWN_MASK) != 0 {
        return Err(ProtocolError::InvalidFlags(flags));
    }
    // Reject empty flags: every frame must declare a delivery mode.
    if flags == 0 {
        return Err(ProtocolError::InvalidFlags(flags));
    }
    let is_reliable = (flags & frame_flags::RELIABLE) != 0;
    let is_ephemeral = (flags & frame_flags::EPHEMERAL) != 0;
    let ack_required = (flags & frame_flags::ACK_REQUIRED) != 0;
    // Must set exactly one of RELIABLE or EPHEMERAL (rejects both-set and neither-set).
    if is_reliable == is_ephemeral {
        return Err(ProtocolError::InvalidFlags(flags));
    }
    // Ephemeral frames are best-effort and cannot demand durable ACK tracking.
    if is_ephemeral && ack_required {
        return Err(ProtocolError::InvalidFlags(flags));
    }
    Ok(())
}

/// Encodes a `WsFrame` into Big-Endian wire bytes while enforcing protocol invariants
/// and the hard `256 KiB` maximum frame cap.
pub fn encode_frame(frame: &WsFrame) -> Result<Vec<u8>, ProtocolError> {
    let h = &frame.header;
    if h.magic != PROTOCOL_MAGIC {
        return Err(ProtocolError::InvalidMagic(h.magic));
    }
    if h.protocol_version != PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion(h.protocol_version));
    }
    validate_flags(h.flags)?;

    let declared = h.payload_len as usize;
    if declared != frame.payload.len() {
        return Err(ProtocolError::PayloadLengthMismatch {
            declared,
            actual: frame.payload.len(),
        });
    }

    let total_len = FRAME_HEADER_BYTES.saturating_add(frame.payload.len());
    if total_len > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            size: total_len,
            max: MAX_FRAME_BYTES,
        });
    }

    let mut buf = Vec::with_capacity(total_len);
    buf.extend_from_slice(&h.magic.to_be_bytes());
    buf.push(h.protocol_version);
    buf.push(h.flags);
    buf.extend_from_slice(&h.message_type_u16().to_be_bytes());
    buf.extend_from_slice(&h.payload_len.to_be_bytes());
    buf.extend_from_slice(&h.message_id.to_be_bytes());
    buf.extend_from_slice(&h.correlation_id.to_be_bytes());
    buf.extend_from_slice(&h.branch_sequence.to_be_bytes());
    buf.extend_from_slice(&frame.payload);
    Ok(buf)
}

/// Decodes Big-Endian wire bytes into a validated `WsFrame`.
pub fn decode_frame(bytes: &[u8]) -> Result<WsFrame, ProtocolError> {
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            size: bytes.len(),
            max: MAX_FRAME_BYTES,
        });
    }
    if bytes.len() < FRAME_HEADER_BYTES {
        return Err(ProtocolError::FrameTooShort {
            expected: FRAME_HEADER_BYTES,
            actual: bytes.len(),
        });
    }

    let magic = u16::from_be_bytes([bytes[0], bytes[1]]);
    if magic != PROTOCOL_MAGIC {
        return Err(ProtocolError::InvalidMagic(magic));
    }

    let protocol_version = bytes[2];
    if protocol_version != PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion(protocol_version));
    }

    let flags = bytes[3];
    validate_flags(flags)?;

    let raw_type = u16::from_be_bytes([bytes[4], bytes[5]]);
    let message_type = WsMessageType::try_from(raw_type)?;

    let payload_len = u32::from_be_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]);
    let message_id = u64::from_be_bytes(bytes[10..18].try_into().map_err(|_| {
        ProtocolError::FrameTooShort {
            expected: FRAME_HEADER_BYTES,
            actual: bytes.len(),
        }
    })?);
    let correlation_id = u64::from_be_bytes(bytes[18..26].try_into().map_err(|_| {
        ProtocolError::FrameTooShort {
            expected: FRAME_HEADER_BYTES,
            actual: bytes.len(),
        }
    })?);
    let branch_sequence = u64::from_be_bytes(bytes[26..34].try_into().map_err(|_| {
        ProtocolError::FrameTooShort {
            expected: FRAME_HEADER_BYTES,
            actual: bytes.len(),
        }
    })?);

    let actual_payload = &bytes[FRAME_HEADER_BYTES..];
    if actual_payload.len() != payload_len as usize {
        return Err(ProtocolError::PayloadLengthMismatch {
            declared: payload_len as usize,
            actual: actual_payload.len(),
        });
    }

    Ok(WsFrame {
        header: WsFrameHeader {
            magic,
            protocol_version,
            flags,
            message_type,
            payload_len,
            message_id,
            correlation_id,
            branch_sequence,
        },
        payload: actual_payload.to_vec(),
    })
}

// =============================================================================
// Exact-Match Lock Proof, Offline Replay & 12 WebSocket Event Contracts
// =============================================================================

/// Exact-match proof attached to durable CRDT mutations on locked scene nodes (`AC-01`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct NodeLockProof {
    pub node_uuid_path: String,
    #[serde(with = "js_safe_u64")]
    pub fencing_token: u64,
}

/// Handshake catch-up request sent upon WebSocket reconnection (`FR-05` / `AC-08`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct ReplayFromSequence {
    #[tsify(type = "string")]
    pub branch_id: Uuid,
    #[serde(with = "serde_b64")]
    #[tsify(type = "string")]
    pub local_state_vector: Vec<u8>,
    #[serde(with = "js_safe_u64")]
    pub last_acked_branch_sequence: u64,
}

/// Client lock acquisition request with idempotency key `acquire_request_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct AcquireNodeLockRequest {
    #[tsify(type = "string")]
    pub branch_id: Uuid,
    pub node_uuid_path: String,
    #[tsify(type = "string")]
    pub acquire_request_id: Uuid,
}

/// Client lock lease renewal request (sent every 5s while holding a gizmo).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct RenewNodeLockRequest {
    #[tsify(type = "string")]
    pub branch_id: Uuid,
    pub node_uuid_path: String,
    #[serde(with = "js_safe_u64")]
    pub fencing_token: u64,
}

/// Explicit client lock release request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct ReleaseNodeLockRequest {
    #[tsify(type = "string")]
    pub branch_id: Uuid,
    pub node_uuid_path: String,
    #[serde(with = "js_safe_u64")]
    pub fencing_token: u64,
}

/// Server acknowledgement for durable `RELIABLE | ACK_REQUIRED` frames.
/// For lock operations, `branch_sequence` MUST be `0` and `fencing_token` holds the assigned/renewed/released token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct FrameAck {
    #[serde(with = "js_safe_u64")]
    pub acked_message_id: u64,
    #[tsify(type = "string | null")]
    pub client_op_id: Option<Uuid>,
    #[serde(with = "js_safe_u64")]
    pub branch_sequence: u64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "js_safe_u64_opt"
    )]
    pub fencing_token: Option<u64>,
    pub accepted: bool,
    pub error_code: Option<String>,
}

/// All 12 canonical TESSERA v3.1 WebSocket events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Tsify)]
#[serde(tag = "event", content = "data")]
pub enum WsEvent {
    UserJoined {
        #[tsify(type = "string")]
        branch_id: Uuid,
        #[tsify(type = "string")]
        user_id: Uuid,
        #[tsify(type = "string")]
        session_id: Uuid,
        display_name: String,
    },
    UserLeft {
        #[tsify(type = "string")]
        branch_id: Uuid,
        #[tsify(type = "string")]
        user_id: Uuid,
        #[tsify(type = "string")]
        session_id: Uuid,
    },
    CursorMovement {
        #[tsify(type = "string")]
        branch_id: Uuid,
        #[tsify(type = "string")]
        user_id: Uuid,
        #[tsify(type = "string")]
        session_id: Uuid,
        position: Vec3,
        target: Vec3,
    },
    CrdtUpdate {
        #[tsify(type = "string")]
        branch_id: Uuid,
        #[tsify(type = "string")]
        client_op_id: Uuid,
        payload_hash: String,
        #[serde(with = "serde_b64")]
        #[tsify(type = "string")]
        update_bytes: Vec<u8>,
        lock_proofs: Vec<NodeLockProof>,
    },
    NodeLockAcquired {
        #[tsify(type = "string")]
        branch_id: Uuid,
        node_uuid_path: String,
        #[tsify(type = "string")]
        holder_user_id: Uuid,
        #[tsify(type = "string")]
        holder_session_id: Uuid,
        #[tsify(type = "string")]
        acquire_request_id: Uuid,
        #[serde(with = "js_safe_u64")]
        fencing_token: u64,
        #[serde(with = "js_safe_u64")]
        expires_at_epoch_ms: u64,
    },
    NodeLockRenewed {
        #[tsify(type = "string")]
        branch_id: Uuid,
        node_uuid_path: String,
        #[serde(with = "js_safe_u64")]
        fencing_token: u64,
        #[serde(with = "js_safe_u64")]
        expires_at_epoch_ms: u64,
    },
    NodeLockReleased {
        #[tsify(type = "string")]
        branch_id: Uuid,
        node_uuid_path: String,
        #[serde(with = "js_safe_u64")]
        fencing_token: u64,
    },
    NodeLockExpired {
        #[tsify(type = "string")]
        branch_id: Uuid,
        node_uuid_path: String,
        #[serde(with = "js_safe_u64")]
        fencing_token: u64,
    },
    AssetProcessingCompleted {
        #[tsify(type = "string")]
        org_id: Uuid,
        #[tsify(type = "string")]
        branch_id: Uuid,
        #[tsify(type = "string")]
        asset_version_id: Uuid,
        artifact_type: ArtifactType,
        storage_key: String,
        sha256_hash: String,
    },
    BranchUpdated {
        #[tsify(type = "string")]
        branch_id: Uuid,
        #[tsify(type = "string | null")]
        head_snapshot_id: Option<Uuid>,
        #[serde(default, with = "js_safe_u64")]
        branch_sequence: u64,
        #[serde(default)]
        requires_full_reload: bool,
        review_status: ReviewStatus,
        is_release_locked: bool,
    },
    MergeStatusChanged {
        #[tsify(type = "string")]
        branch_id: Uuid,
        #[tsify(type = "string")]
        merge_request_id: Uuid,
        status: MergeStatus,
        conflict_count: u32,
    },
    ReviewNotification {
        #[tsify(type = "string")]
        branch_id: Uuid,
        #[tsify(type = "string")]
        annotation_id: Uuid,
        severity: AnnotationSeverity,
        summary: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn frame_header_exposes_numeric_wire_u16_and_js_safe_boundary_validation() {
        let safe = header_with_ids(1, MAX_SAFE_JS_INTEGER, MAX_SAFE_JS_INTEGER);
        assert_eq!(safe.message_type_u16(), 4);
        assert_eq!(safe.message_type_u16(), WsMessageType::CrdtUpdate as u16);
        assert!(safe.has_js_safe_u64_fields());
        assert_eq!(safe.validate_js_safe_u64_fields(), Ok(()));
        let json = serde_json::to_value(safe).expect("safe header serializes");
        assert_eq!(json["message_type"], serde_json::json!("CrdtUpdate"));
        assert_eq!(json["message_id"], serde_json::json!(1));
        let decoded: WsFrameHeader =
            serde_json::from_value(json).expect("safe header deserializes");
        assert_eq!(decoded, safe);

        let unsafe_boundary = MAX_SAFE_JS_INTEGER + 1;
        for bad in [
            (header_with_ids(unsafe_boundary, 0, 0), "message_id", unsafe_boundary),
            (header_with_ids(0, unsafe_boundary, 0), "correlation_id", unsafe_boundary),
            (header_with_ids(0, 0, u64::MAX), "branch_sequence", u64::MAX),
        ] {
            assert!(!bad.0.has_js_safe_u64_fields());
            assert_eq!(
                bad.0.validate_js_safe_u64_fields(),
                Err(ProtocolError::UnsafeJsInteger {
                    field: bad.1,
                    value: bad.2
                })
            );
            assert!(serde_json::to_value(bad.0).is_err());
        }
    }

    #[test]
    fn payload_u64_fields_reject_values_above_js_safe_boundary() {
        let unsafe_value = MAX_SAFE_JS_INTEGER + 1;
        let safe_ack = FrameAck {
            acked_message_id: MAX_SAFE_JS_INTEGER,
            client_op_id: None,
            branch_sequence: 0,
            fencing_token: Some(MAX_SAFE_JS_INTEGER),
            accepted: true,
            error_code: None,
        };
        let json = serde_json::to_value(&safe_ack).expect("safe ack serializes");
        assert_eq!(json["fencing_token"], serde_json::json!(MAX_SAFE_JS_INTEGER));
        assert!(serde_json::from_value::<FrameAck>(json).is_ok());

        let mut bad_ack = safe_ack;
        bad_ack.fencing_token = Some(unsafe_value);
        assert!(serde_json::to_value(&bad_ack).is_err());
        bad_ack.fencing_token = None;
        bad_ack.acked_message_id = unsafe_value;
        assert!(serde_json::to_value(&bad_ack).is_err());

        let bad_proof = NodeLockProof {
            node_uuid_path: "root/node".into(),
            fencing_token: unsafe_value,
        };
        assert!(serde_json::to_value(&bad_proof).is_err());
        assert!(serde_json::from_value::<NodeLockProof>(serde_json::json!({
            "node_uuid_path": "root/node",
            "fencing_token": unsafe_value
        }))
        .is_err());

        let bad_replay = ReplayFromSequence {
            branch_id: Uuid::new_v4(),
            local_state_vector: vec![],
            last_acked_branch_sequence: unsafe_value,
        };
        assert!(serde_json::to_value(&bad_replay).is_err());

        let bad_dto = crate::rest::BranchSnapshotResponse {
            branch_id: Uuid::new_v4(),
            head_snapshot_id: None,
            branch_sequence: unsafe_value,
            state_update_b64: String::new(),
            active_locks: vec![],
        };
        assert!(serde_json::to_value(&bad_dto).is_err());
    }

    #[test]
    fn delivery_semantics_require_reliable_for_durable_and_ephemeral_for_cursor() {
        let durable = header_with_ids(1, 0, 1);
        assert!(durable.validate_delivery_semantics().is_ok());

        let mut ephemeral_durable = durable;
        ephemeral_durable.flags = frame_flags::EPHEMERAL;
        assert_eq!(
            ephemeral_durable.validate_delivery_semantics(),
            Err(ProtocolError::InvalidFlags(frame_flags::EPHEMERAL))
        );

        let mut cursor = durable;
        cursor.message_type = WsMessageType::CursorMovement;
        cursor.branch_sequence = 0;
        cursor.flags = frame_flags::EPHEMERAL;
        assert!(cursor.validate_delivery_semantics().is_ok());

        cursor.flags = frame_flags::RELIABLE;
        assert_eq!(
            cursor.validate_delivery_semantics(),
            Err(ProtocolError::InvalidFlags(frame_flags::RELIABLE))
        );
        cursor.flags = frame_flags::EPHEMERAL | frame_flags::ACK_REQUIRED;
        assert!(cursor.validate_delivery_semantics().is_err());
    }
}
