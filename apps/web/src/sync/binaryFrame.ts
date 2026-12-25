import {
  FRAME_FLAGS,
  FRAME_HEADER_BYTES,
  MAX_FRAME_BYTES,
  PROTOCOL_MAGIC,
  PROTOCOL_VERSION,
  type WsMessageType,
} from "../types/protocol";

export const WS_MESSAGE_CODE: Record<WsMessageType, number> = {
  UserJoined: 1,
  UserLeft: 2,
  CursorMovement: 3,
  CrdtUpdate: 4,
  NodeLockAcquired: 5,
  NodeLockRenewed: 6,
  NodeLockReleased: 7,
  NodeLockExpired: 8,
  AssetProcessingCompleted: 9,
  BranchUpdated: 10,
  MergeStatusChanged: 11,
  ReviewNotification: 12,
  ReplayFromSequence: 100,
  AcquireNodeLock: 101,
  RenewNodeLock: 102,
  ReleaseNodeLock: 103,
  FrameAck: 104,
  ProtocolErrorNotice: 105,
};

const CODE_TO_WS_MESSAGE: Record<number, WsMessageType> = Object.fromEntries(
  Object.entries(WS_MESSAGE_CODE).map(([k, v]) => [v, k as WsMessageType])
);

export interface BinaryWsFrame {
  flags: number;
  messageType: WsMessageType;
  messageId: bigint;
  correlationId: bigint;
  branchSequence: bigint;
  payload: Uint8Array;
}

export class BinaryFrameError extends Error {
  readonly code: string;
  constructor(code: string, message: string) {
    super(message);
    this.code = code;
    this.name = "BinaryFrameError";
  }
}

const KNOWN_FLAGS_MASK =
  FRAME_FLAGS.RELIABLE | FRAME_FLAGS.EPHEMERAL | FRAME_FLAGS.ACK_REQUIRED;

export function validateFlags(flags: number): void {
  if ((flags & ~KNOWN_FLAGS_MASK) !== 0) {
    throw new BinaryFrameError("ERR_INVALID_FLAGS", `Unknown flags: 0x${flags.toString(16)}`);
  }
  // Reject empty flags: every frame must declare a delivery mode.
  if (flags === 0) {
    throw new BinaryFrameError(
      "ERR_INVALID_FLAGS",
      "Flags must declare a delivery mode (RELIABLE or EPHEMERAL)"
    );
  }
  const reliable = (flags & FRAME_FLAGS.RELIABLE) !== 0;
  const ephemeral = (flags & FRAME_FLAGS.EPHEMERAL) !== 0;
  const ackRequired = (flags & FRAME_FLAGS.ACK_REQUIRED) !== 0;
  // Must set exactly one of RELIABLE or EPHEMERAL (rejects both-set and neither-set).
  if (reliable === ephemeral) {
    throw new BinaryFrameError(
      "ERR_INVALID_FLAGS",
      "RELIABLE and EPHEMERAL flags are mutually exclusive and one must be set"
    );
  }
  // Ephemeral frames are best-effort and cannot demand durable ACK tracking.
  if (ephemeral && ackRequired) {
    throw new BinaryFrameError(
      "ERR_INVALID_FLAGS",
      "EPHEMERAL frames cannot set ACK_REQUIRED"
    );
  }
}

export function rejectRawGlbOnWs(bytes: Uint8Array): void {
  if (
    bytes.byteLength >= 4 &&
    bytes[0] === 0x67 &&
    bytes[1] === 0x6c &&
    bytes[2] === 0x54 &&
    bytes[3] === 0x46
  ) {
    throw new BinaryFrameError(
      "ERR_BINARY_GLB_FORBIDDEN_ON_WS",
      "Raw GLB binaries cannot be transmitted over WebSocket; use S3 multipart upload"
    );
  }
}

/**
 * Encodes a TESSERA Big-Endian binary WebSocket frame matching `crates/shared-protocol/src/ws.rs`.
 * Wire layout (`FRAME_HEADER_BYTES = 34`):
 * `[0..2] magic (0x5453) | [2] ver (1) | [3] flags | [4..6] msg_type | [6..10] payload_len |
 *  [10..18] message_id | [18..26] correlation_id | [26..34] branch_sequence | [34..] payload`
 */
export function encodeBinaryFrame(frame: BinaryWsFrame): Uint8Array {
  validateFlags(frame.flags);
  rejectRawGlbOnWs(frame.payload);

  const totalBytes = FRAME_HEADER_BYTES + frame.payload.byteLength;
  if (totalBytes > MAX_FRAME_BYTES) {
    throw new BinaryFrameError(
      "ERR_FRAME_TOO_LARGE",
      `Frame size ${totalBytes} exceeds 256 KiB cap (${MAX_FRAME_BYTES})`
    );
  }

  const msgCode = WS_MESSAGE_CODE[frame.messageType];
  const out = new Uint8Array(totalBytes);
  const view = new DataView(out.buffer, out.byteOffset, out.byteLength);

  view.setUint16(0, PROTOCOL_MAGIC, false);
  view.setUint8(2, PROTOCOL_VERSION);
  view.setUint8(3, frame.flags);
  view.setUint16(4, msgCode, false);
  view.setUint32(6, frame.payload.byteLength, false);
  view.setBigUint64(10, frame.messageId, false);
  view.setBigUint64(18, frame.correlationId, false);
  view.setBigUint64(26, frame.branchSequence, false);
  out.set(frame.payload, FRAME_HEADER_BYTES);
  return out;
}

/**
 * Decodes a Big-Endian binary WebSocket frame while enforcing protocol magic,
 * version, flags, payload length, and the 256 KiB hard maximum cap.
 */
export function decodeBinaryFrame(bytes: Uint8Array): BinaryWsFrame {
  if (bytes.byteLength > MAX_FRAME_BYTES) {
    throw new BinaryFrameError(
      "ERR_FRAME_TOO_LARGE",
      `Frame size ${bytes.byteLength} exceeds 256 KiB cap (${MAX_FRAME_BYTES})`
    );
  }
  if (bytes.byteLength < FRAME_HEADER_BYTES) {
    throw new BinaryFrameError(
      "ERR_FRAME_TOO_SHORT",
      `Expected >= ${FRAME_HEADER_BYTES} bytes, got ${bytes.byteLength}`
    );
  }

  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const magic = view.getUint16(0, false);
  if (magic !== PROTOCOL_MAGIC) {
    throw new BinaryFrameError(
      "ERR_INVALID_MAGIC",
      `Invalid magic 0x${magic.toString(16).toUpperCase()} (expected 0x5453)`
    );
  }

  const version = view.getUint8(2);
  if (version !== PROTOCOL_VERSION) {
    throw new BinaryFrameError(
      "ERR_UNSUPPORTED_VERSION",
      `Unsupported protocol version ${version}`
    );
  }

  const flags = view.getUint8(3);
  validateFlags(flags);

  const rawMsgType = view.getUint16(4, false);
  const messageType = CODE_TO_WS_MESSAGE[rawMsgType];
  if (!messageType) {
    throw new BinaryFrameError(
      "ERR_UNKNOWN_MESSAGE_TYPE",
      `Unknown message_type discriminant ${rawMsgType}`
    );
  }

  const declaredLen = view.getUint32(6, false);
  const actualPayload = bytes.subarray(FRAME_HEADER_BYTES);
  if (actualPayload.byteLength !== declaredLen) {
    throw new BinaryFrameError(
      "ERR_PAYLOAD_LENGTH_MISMATCH",
      `Declared payload_len=${declaredLen}, actual=${actualPayload.byteLength}`
    );
  }

  return {
    flags,
    messageType,
    messageId: view.getBigUint64(10, false),
    correlationId: view.getBigUint64(18, false),
    branchSequence: view.getBigUint64(26, false),
    payload: actualPayload.slice(),
  };
}
