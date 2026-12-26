/* tslint:disable */
/* eslint-disable */
/**
 * All 12 canonical TESSERA v3.1 WebSocket events.
 */
export type WsEvent = { event: "UserJoined"; data: { branch_id: string; user_id: string; session_id: string; display_name: string } } | { event: "UserLeft"; data: { branch_id: string; user_id: string; session_id: string } } | { event: "CursorMovement"; data: { branch_id: string; user_id: string; session_id: string; position: Vec3; target: Vec3 } } | { event: "CrdtUpdate"; data: { branch_id: string; client_op_id: string; payload_hash: string; update_bytes: string; lock_proofs: NodeLockProof[] } } | { event: "NodeLockAcquired"; data: { branch_id: string; node_uuid_path: string; holder_user_id: string; holder_session_id: string; acquire_request_id: string; fencing_token: number; expires_at_epoch_ms: number } } | { event: "NodeLockRenewed"; data: { branch_id: string; node_uuid_path: string; fencing_token: number; expires_at_epoch_ms: number } } | { event: "NodeLockReleased"; data: { branch_id: string; node_uuid_path: string; fencing_token: number } } | { event: "NodeLockExpired"; data: { branch_id: string; node_uuid_path: string; fencing_token: number } } | { event: "AssetProcessingCompleted"; data: { org_id: string; branch_id: string; asset_version_id: string; artifact_type: ArtifactType; storage_key: string; sha256_hash: string } } | { event: "BranchUpdated"; data: { branch_id: string; head_snapshot_id: string | null; branch_sequence?: number; requires_full_reload?: boolean; review_status: ReviewStatus; is_release_locked: boolean } } | { event: "MergeStatusChanged"; data: { branch_id: string; merge_request_id: string; status: MergeStatus; conflict_count: number } } | { event: "ReviewNotification"; data: { branch_id: string; annotation_id: string; severity: AnnotationSeverity; summary: string } };

/**
 * Client lock acquisition request with idempotency key `acquire_request_id`.
 */
export interface AcquireNodeLockRequest {
    branch_id: string;
    node_uuid_path: string;
    acquire_request_id: string;
}

/**
 * Client lock lease renewal request (sent every 5s while holding a gizmo).
 */
export interface RenewNodeLockRequest {
    branch_id: string;
    node_uuid_path: string;
    fencing_token: number;
}

/**
 * Completes a multipart upload session (all part etags submitted).
 */
export interface CompleteUploadRequest {
    parts: CompletedPartEtag[];
}

/**
 * Discriminant table for binary WebSocket messages (`u16` Big-Endian).
 */
export type WsMessageType = "UserJoined" | "UserLeft" | "CursorMovement" | "CrdtUpdate" | "NodeLockAcquired" | "NodeLockRenewed" | "NodeLockReleased" | "NodeLockExpired" | "AssetProcessingCompleted" | "BranchUpdated" | "MergeStatusChanged" | "ReviewNotification" | "ReplayFromSequence" | "AcquireNodeLock" | "RenewNodeLock" | "ReleaseNodeLock" | "FrameAck" | "ProtocolErrorNotice";

/**
 * Exact-match proof attached to durable CRDT mutations on locked scene nodes (`AC-01`).
 */
export interface NodeLockProof {
    node_uuid_path: string;
    fencing_token: number;
}

/**
 * Explicit client lock release request.
 */
export interface ReleaseNodeLockRequest {
    branch_id: string;
    node_uuid_path: string;
    fencing_token: number;
}

/**
 * Fixed Big-Endian header prefixing every binary WebSocket frame.
 */
export interface WsFrameHeader {
    magic: number;
    protocol_version: number;
    flags: number;
    message_type: WsMessageType;
    payload_len: number;
    message_id: number;
    correlation_id: number;
    branch_sequence: number;
}

/**
 * Handshake catch-up request sent upon WebSocket reconnection (`FR-05` / `AC-08`).
 */
export interface ReplayFromSequence {
    branch_id: string;
    local_state_vector: string;
    last_acked_branch_sequence: number;
}

/**
 * Server acknowledgement for durable `RELIABLE | ACK_REQUIRED` frames.
 * For lock operations, `branch_sequence` MUST be `0` and `fencing_token` holds the assigned/renewed/released token.
 */
export interface FrameAck {
    acked_message_id: number;
    client_op_id: string | null;
    branch_sequence: number;
    fencing_token?: number;
    accepted: boolean;
    error_code: string | null;
}

export interface ActiveNodeLockDto {
    node_uuid_path: string;
    holder_user_id: string;
    holder_session_id: string;
    fencing_token: number;
    expires_at: string;
}

export interface AnnotationCommentDto {
    id: string;
    annotation_id: string;
    body: string;
    author_user_id: string | null;
    author_guest_link_id: string | null;
    guest_display_name: string | null;
    created_at: string;
}

export interface ApiErrorResponse {
    code: string;
    message: string;
    request_id: string | null;
}

export interface ApproveReleaseRequest {
    decision: ApprovalDecision;
    totp_code: string;
    expected_head_snapshot_id: string;
    notes: string | null;
}

export interface AssetArtifactDto {
    id: string;
    asset_version_id: string;
    artifact_type: ArtifactType;
    storage_key: string;
    size_bytes: number;
    sha256_hash: string;
    compression_codec: string | null;
    lod_level: number | null;
    created_at: string;
}

export interface AssetVersionDto {
    id: string;
    org_id: string;
    scene_id: string;
    branch_id: string;
    version_number: number;
    raw_storage_key: string;
    actual_size_bytes: number;
    sha256_hash: string;
    triangle_count: number;
    vertex_count: number;
    draw_calls: number;
    max_texture_dimension: number;
    estimated_vram_mb: number;
    has_skinning: boolean;
    has_morph_targets: boolean;
    validation_status: ValidationStatus;
    budget_status: BudgetStatus;
    processing_status: ProcessingStatus;
    budget_override_pct: number | null;
    budget_override_reason: string | null;
    created_at: string;
}

export interface AuditChainVerificationDto {
    org_id: string;
    verified_events: number;
    head_chain_sequence: number;
    head_event_hash: string;
    contiguous: boolean;
    hash_chain_valid: boolean;
    worm_anchor_verified: boolean;
}

export interface AuditHashCheckpointDto {
    id: string;
    org_id: string;
    start_chain_sequence: number;
    end_chain_sequence: number;
    event_count: number;
    merkle_root: string;
    kms_key_id: string;
    worm_bucket: string;
    worm_object_key: string;
    created_at: string;
}

export interface AuditLogDto {
    id: string;
    org_id: string;
    chain_sequence: number;
    actor_type: AuditActorType;
    actor_user_id: string | null;
    actor_guest_link_id: string | null;
    action: string;
    resource_type: string;
    resource_id: string | null;
    branch_id: string | null;
    before_state: Record<string, unknown> | null;
    after_state: Record<string, unknown> | null;
    prev_hash: string;
    event_hash: string;
    created_at: string;
}

export interface BoundedBudgetOverrideRequest {
    override_pct: number;
    reason: string;
}

export interface BranchDto {
    id: string;
    org_id: string;
    scene_id: string;
    name: string;
    is_main: boolean;
    parent_branch_id: string | null;
    base_snapshot_id: string | null;
    head_snapshot_id: string | null;
    active_asset_version_id: string | null;
    status: BranchStatus;
    review_status: ReviewStatus;
    is_release_locked: boolean;
    release_locked_at: string | null;
}

export interface BranchSnapshotResponse {
    branch_id: string;
    head_snapshot_id: string | null;
    branch_sequence: number;
    state_update_b64: string;
    active_locks: ActiveNodeLockDto[];
}

export interface CompletedPartEtag {
    part_number: number;
    etag: string;
}

export interface ConflictResolutionEntry {
    conflict_id: string;
    strategy: ConflictResolutionStrategy;
    custom_value: unknown;
}

export interface CreateAnnotationRequest {
    asset_version_id: string;
    position: Vec3;
    normal: Vec3;
    camera_position: Vec3;
    camera_target: Vec3;
    title: string;
    body: string;
    severity: AnnotationSeverity;
}

export interface CreateBranchRequest {
    name: string;
    parent_branch_id: string;
}

export interface CreateCommentRequest {
    body: string;
}

export interface CreateGuestShareLinkRequest {
    label: string;
    watermark_text: string;
    allow_commenting: boolean;
    max_views: number;
    ttl_hours: number;
}

export interface CreateMergeRequest {
    source_branch_id: string;
    target_branch_id: string;
}

export interface CreateOrganizationRequest {
    name: string;
    slug: string;
    tier: OrgTier;
}

export interface CreateSceneRequest {
    workspace_id: string;
    name: string;
    slug: string;
    description: string | null;
    budget: TechnicalBudgetSpec;
}

export interface CreateWorkspaceRequest {
    name: string;
    slug: string;
    default_budget: TechnicalBudgetSpec;
}

export interface GuestReviewBootstrapDto {
    scene_name: string;
    branch_name: string;
    watermark_text: string;
    allow_commenting: boolean;
    asset_download_url: string;
    remaining_views: number;
}

export interface GuestShareLinkDto {
    id: string;
    branch_id: string;
    label: string;
    watermark_text: string;
    allow_commenting: boolean;
    max_views: number;
    view_count: number;
    expires_at: string;
    revoked_at: string | null;
}

export interface InitiateUploadRequest {
    original_filename: string;
    expected_size_bytes: number;
    expected_sha256: string;
    part_size_bytes: number;
}

export interface InitiateUploadResponse {
    session_id: string;
    s3_multipart_upload_id: string;
    raw_storage_key: string;
    part_size_bytes: number;
    parts: PresignedPartUrl[];
    expires_at: string;
}

export interface InviteMemberRequest {
    email: string;
    org_role: OrgRole;
    workspace_role: WorkspaceRole | null;
    can_approve_release: boolean;
}

export interface IssueWsTicketRequest {
    branch_id: string;
}

export interface IssueWsTicketResponse {
    ticket: string;
    expires_in_seconds: number;
}

export interface LoginRequest {
    email: string;
    password: string;
    totp_code: string | null;
}

export interface LoginResponse {
    access_token: string;
    expires_in_seconds: number;
    mfa_required: boolean;
    mfa_verified: boolean;
    user: UserProfileDto;
}

export interface MergeConflictDto {
    conflict_id: string;
    node_uuid_path: string;
    property_kind: string;
    base_value: unknown;
    source_value: unknown;
    target_value: unknown;
}

export interface MergeRequestDto {
    id: string;
    scene_id: string;
    source_branch_id: string;
    target_branch_id: string;
    common_ancestor_snapshot_id: string;
    source_snapshot_id: string;
    target_snapshot_id: string;
    result_snapshot_id: string | null;
    status: MergeStatus;
    conflicts: MergeConflictDto[];
}

export interface MfaEnrollResponse {
    otpauth_uri: string;
    recovery_codes: string[];
}

export interface MfaVerifyRequest {
    totp_code: string;
}

export interface OrgMemberDto {
    id: string;
    org_id: string;
    user_id: string;
    email: string;
    display_name: string;
    role: OrgRole;
    status: MemberStatus;
}

export interface OrganizationDto {
    id: string;
    name: string;
    slug: string;
    tier: OrgTier;
    status: OrgStatus;
    storage_quota_bytes: number;
    storage_used_bytes: number;
    created_at: string;
}

export interface PasswordResetCompleteRequest {
    /**
     * The single-use token from reset request
     */
    token: string;
    /**
     * New plaintext password (min 8 chars, complexity enforced)
     */
    new_password: string;
}

export interface PasswordResetCompleteResponse {
    success: boolean;
}

export interface PasswordResetRequest {
    email: string;
}

export interface PasswordResetResponse {
    /**
     * Always returns success to prevent email enumeration
     */
    message: string;
}

export interface PasswordResetTokenValidatedResponse {
    /**
     * Valid until the token TTL expires
     */
    valid_for_seconds: number;
}

export interface PasswordResetVerifyRequest {
    /**
     * The single-use token returned by the reset request endpoint
     */
    token: string;
}

export interface PreFlightAuditReport {
    byte_length: number;
    triangle_count: number;
    vertex_count: number;
    draw_calls: number;
    material_count: number;
    texture_count: number;
    max_texture_dimension: number;
    has_skinning: boolean;
    has_morph_targets: boolean;
    estimated_vram_bytes: number;
    estimated_vram_mb: number;
    sha256_hash: string;
    recommended_compression: CompressionRecommendation;
    budget_status: BudgetStatus;
    warnings: string[];
}

export interface PresignedPartUrl {
    part_number: number;
    put_url: string;
}

export interface ProcessingJobDto {
    id: string;
    asset_version_id: string;
    job_type: JobType;
    status: JobStatus;
    attempt_count: number;
    max_attempts: number;
    worker_id: string | null;
    worker_attempt_id: string | null;
    lease_expires_at: string | null;
    error_message: string | null;
}

export interface RefreshTokenResponse {
    access_token: string;
    expires_in_seconds: number;
}

export interface RegisterRequest {
    display_name: string;
    email: string;
    password: string;
    org_name: string;
    enable_mfa: boolean;
}

export interface ReleaseApprovalDto {
    id: string;
    branch_id: string;
    asset_version_id: string;
    release_snapshot_id: string;
    approver_user_id: string;
    decision: ApprovalDecision;
    mfa_verified_at: string;
    gate_snapshot: Record<string, unknown>;
    notes: string | null;
    created_at: string;
}

export interface ReleaseGateCheckDto {
    gate_number: number;
    gate_key: string;
    passed: boolean;
    detail: string;
}

export interface ReleaseGateEvaluationDto {
    branch_id: string;
    all_passed: boolean;
    passed_count: number;
    total_gates: number;
    checks: ReleaseGateCheckDto[];
}

export interface ResolveMergeRequest {
    resolutions: ConflictResolutionEntry[];
}

export interface SceneDto {
    id: string;
    org_id: string;
    workspace_id: string;
    name: string;
    slug: string;
    description: string | null;
    budget: TechnicalBudgetSpec;
    created_at: string;
}

export interface SessionDto {
    session_id: string;
    user_id: string;
    org_id: string;
    org_role: OrgRole;
    issued_at: string;
    expires_at: string;
    mfa_verified: boolean;
}

export interface SessionListResponse {
    sessions: SessionDto[];
    count: number;
}

export interface SessionRevokeRequest {
    /**
     * SHA-256 hex hash of the refresh token to revoke (or "all" to revoke all).
     */
    token_hash: string;
}

export interface SessionRevokeResponse {
    revoked: boolean;
    message: string;
}

export interface SetActiveAssetVersionRequest {
    asset_version_id: string;
}

export interface SpatialAnnotationDto {
    id: string;
    branch_id: string;
    asset_version_id: string;
    pin_number: number;
    position: Vec3;
    normal: Vec3;
    camera_position: Vec3;
    camera_target: Vec3;
    title: string;
    body: string;
    severity: AnnotationSeverity;
    status: AnnotationStatus;
    author_user_id: string | null;
    author_guest_link_id: string | null;
    guest_display_name: string | null;
    created_at: string;
}

export interface TechnicalBudgetSpec {
    max_poly_budget: number;
    max_vram_mb: number;
    max_draw_calls: number;
    max_texture_res: number;
}

export interface UpdateAnnotationRequest {
    title: string | null;
    body: string | null;
    severity: AnnotationSeverity | null;
    status: AnnotationStatus | null;
}

export interface UpdateSceneRequest {
    name: string | null;
    description: string | null;
    budget: TechnicalBudgetSpec | null;
}

export interface UpdateWorkspaceRoleRequest {
    role: WorkspaceRole;
    can_approve_release: boolean;
}

export interface UserProfileDto {
    id: string;
    email: string;
    display_name: string;
    totp_enabled: boolean;
    status: UserStatus;
    created_at: string;
}

export interface Vec3 {
    x: number;
    y: number;
    z: number;
}

export interface WorkspaceDto {
    id: string;
    org_id: string;
    name: string;
    slug: string;
    default_budget: TechnicalBudgetSpec;
    created_at: string;
}

export interface WorkspaceMemberDto {
    id: string;
    org_id: string;
    workspace_id: string;
    user_id: string;
    role: WorkspaceRole;
    can_approve_release: boolean;
    status: MemberStatus;
}

export type AnnotationSeverity = "INFO" | "MINOR" | "BLOCKER";

export type AnnotationStatus = "OPEN" | "IN_PROGRESS" | "RESOLVED" | "WONT_FIX";

export type ApprovalDecision = "APPROVED" | "REJECTED" | "CHANGES_REQUESTED";

export type ArtifactType = "MESHOPT_GLB" | "DRACO_GLB" | "KTX2_TEXTURES" | "LOD0" | "LOD1" | "LOD2" | "THUMBNAIL";

export type AuditActorType = "USER" | "GUEST" | "WORKER" | "SYSTEM";

export type BranchStatus = "OPEN" | "MERGED" | "ARCHIVED";

export type BudgetStatus = "PENDING" | "PASSED" | "WARNING" | "EXCEEDED" | "OVERRIDDEN";

export type CompressionRecommendation = "NONE" | "MESHOPT_GLB" | "DRACO_GLB";

export type ConflictResolutionStrategy = "OURS" | "THEIRS" | "CUSTOM";

export type JobStatus = "QUEUED" | "RUNNING" | "COMPLETED" | "FAILED" | "DEAD_LETTER";

export type JobType = "SERVER_VALIDATE" | "GEOMETRY_COMPRESS" | "KTX2_TRANSCODE" | "LOD_GENERATE" | "THUMBNAIL_RENDER";

export type MemberStatus = "INVITED" | "ACTIVE" | "SUSPENDED" | "REMOVED";

export type MergeStatus = "OPEN" | "CONFLICT_DETECTED" | "READY_TO_MERGE" | "MERGED" | "CLOSED";

export type OrgRole = "ORG_OWNER" | "ORG_ADMIN" | "MEMBER";

export type OrgStatus = "ACTIVE" | "SUSPENDED" | "ARCHIVED";

export type OrgTier = "FREE" | "PRO" | "ENTERPRISE";

export type ProcessingStatus = "PENDING" | "PROCESSING" | "COMPLETED" | "FAILED";

export type ReviewStatus = "WIP" | "QA_GATE" | "CLIENT_REVIEW" | "APPROVED" | "REJECTED";

export type UploadStatus = "INITIATED" | "UPLOADING" | "COMPLETING" | "COMPLETED" | "EXPIRED" | "ABORTED" | "FAILED";

export type UserStatus = "ACTIVE" | "SUSPENDED" | "DEACTIVATED";

export type ValidationStatus = "PENDING" | "VALIDATED" | "FAILED";

export type WorkspaceRole = "ADMIN" | "TECH_ARTIST" | "REVIEWER" | "VIEWER";


/**
 * WebAssembly entrypoint invoked from the browser Web Worker.
 *
 * Accepts raw `.glb`/`.gltf` bytes (`Uint8Array`) and an optional JSON-encoded
 * `TechnicalBudgetSpec`, returning a JS object matching `PreFlightAuditReport`.
 */
export function inspect_glb_wasm(bytes: Uint8Array | number[], budget_json?: string | null): any;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly inspect_glb_wasm: (a: number, b: number, c: number, d: number) => [number, number, number];
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __wbindgen_realloc: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_free: (a: number, b: number, c: number) => void;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __externref_table_dealloc: (a: number) => void;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
