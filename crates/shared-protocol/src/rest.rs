//! TESSERA v3.1 REST API (`/api/v1`) Data Transfer Objects across all 15 domains.
//!
//! All types derive `Serialize`, `Deserialize`, and `Tsify` so TypeScript
//! definitions in `apps/web/src/types/protocol.ts` stay strictly in sync with Rust.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tsify::Tsify;
use uuid::Uuid;

// =============================================================================
// Shared Primitives & Envelopes
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Tsify)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct ApiErrorResponse {
    pub code: String,
    pub message: String,
    #[tsify(type = "string | null")]
    pub request_id: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct TechnicalBudgetSpec {
    pub max_poly_budget: u32,
    pub max_vram_mb: u32,
    pub max_draw_calls: u32,
    pub max_texture_res: u32,
}

// =============================================================================
// Domain 1: Auth & Hardware-Backed TOTP MFA (`/api/v1/auth`)
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UserStatus {
    Active,
    Suspended,
    Deactivated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct UserProfileDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    pub email: String,
    pub display_name: String,
    pub totp_enabled: bool,
    pub status: UserStatus,
    #[tsify(type = "string")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct RegisterRequest {
    pub display_name: String,
    pub email: String,
    pub password: String,
    pub org_name: String,
    pub enable_mfa: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
    pub totp_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct IssueWsTicketRequest {
    #[tsify(type = "string")]
    pub branch_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct IssueWsTicketResponse {
    pub ticket: String,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub expires_in_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct LoginResponse {
    pub access_token: String,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub expires_in_seconds: u64,
    pub mfa_required: bool,
    pub mfa_verified: bool,
    pub user: UserProfileDto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct MfaEnrollResponse {
    pub otpauth_uri: String,
    pub recovery_codes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct MfaVerifyRequest {
    pub totp_code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct RefreshTokenResponse {
    pub access_token: String,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub expires_in_seconds: u64,
}

// =============================================================================
// Domain 1a: Session Management (`/api/v1/auth/sessions`)
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct SessionDto {
    #[tsify(type = "string")]
    pub session_id: Uuid,
    #[tsify(type = "string")]
    pub user_id: Uuid,
    #[tsify(type = "string")]
    pub org_id: Uuid,
    pub org_role: OrgRole,
    #[tsify(type = "string")]
    pub issued_at: DateTime<Utc>,
    #[tsify(type = "string")]
    pub expires_at: DateTime<Utc>,
    pub mfa_verified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct SessionListResponse {
    pub sessions: Vec<SessionDto>,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct SessionRevokeRequest {
    /// SHA-256 hex hash of the refresh token to revoke (or "all" to revoke all).
    #[tsify(type = "string")]
    pub token_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct SessionRevokeResponse {
    pub revoked: bool,
    pub message: String,
}

// =============================================================================
// Domain 2: Organizations (`/api/v1/orgs`)
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OrgTier {
    Free,
    Pro,
    Enterprise,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OrgStatus {
    Active,
    Suspended,
    Archived,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct OrganizationDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub tier: OrgTier,
    pub status: OrgStatus,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub storage_quota_bytes: u64,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub storage_used_bytes: u64,
    #[tsify(type = "string")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct CreateOrganizationRequest {
    pub name: String,
    pub slug: String,
    pub tier: OrgTier,
}

// =============================================================================
// Domain 3: Workspaces (`/api/v1/workspaces`)
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct WorkspaceDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    #[tsify(type = "string")]
    pub org_id: Uuid,
    pub name: String,
    pub slug: String,
    pub default_budget: TechnicalBudgetSpec,
    #[tsify(type = "string")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct CreateWorkspaceRequest {
    pub name: String,
    pub slug: String,
    pub default_budget: TechnicalBudgetSpec,
}

// =============================================================================
// Domain 4: Members & RBAC (`/api/v1/members`)
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OrgRole {
    OrgOwner,
    OrgAdmin,
    Member,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MemberStatus {
    Invited,
    Active,
    Suspended,
    Removed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WorkspaceRole {
    Admin,
    TechArtist,
    Reviewer,
    Viewer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct OrgMemberDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    #[tsify(type = "string")]
    pub org_id: Uuid,
    #[tsify(type = "string")]
    pub user_id: Uuid,
    pub email: String,
    pub display_name: String,
    pub role: OrgRole,
    pub status: MemberStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct WorkspaceMemberDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    #[tsify(type = "string")]
    pub org_id: Uuid,
    #[tsify(type = "string")]
    pub workspace_id: Uuid,
    #[tsify(type = "string")]
    pub user_id: Uuid,
    pub role: WorkspaceRole,
    pub can_approve_release: bool,
    pub status: MemberStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct InviteMemberRequest {
    pub email: String,
    pub org_role: OrgRole,
    pub workspace_role: Option<WorkspaceRole>,
    pub can_approve_release: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct UpdateWorkspaceRoleRequest {
    pub role: WorkspaceRole,
    pub can_approve_release: bool,
}

// =============================================================================
// Domain 5: Scenes (`/api/v1/scenes`)
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct SceneDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    #[tsify(type = "string")]
    pub org_id: Uuid,
    #[tsify(type = "string")]
    pub workspace_id: Uuid,
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    pub budget: TechnicalBudgetSpec,
    #[tsify(type = "string")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct CreateSceneRequest {
    #[tsify(type = "string")]
    pub workspace_id: Uuid,
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    pub budget: TechnicalBudgetSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct UpdateSceneRequest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub budget: Option<TechnicalBudgetSpec>,
}

// =============================================================================
// Domain 6: Branches (`/api/v1/branches`)
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BranchStatus {
    Open,
    Merged,
    Archived,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReviewStatus {
    Wip,
    QaGate,
    ClientReview,
    Approved,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct BranchDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    #[tsify(type = "string")]
    pub org_id: Uuid,
    #[tsify(type = "string")]
    pub scene_id: Uuid,
    pub name: String,
    pub is_main: bool,
    #[tsify(type = "string | null")]
    pub parent_branch_id: Option<Uuid>,
    #[tsify(type = "string | null")]
    pub base_snapshot_id: Option<Uuid>,
    #[tsify(type = "string | null")]
    pub head_snapshot_id: Option<Uuid>,
    #[tsify(type = "string | null")]
    pub active_asset_version_id: Option<Uuid>,
    pub status: BranchStatus,
    pub review_status: ReviewStatus,
    pub is_release_locked: bool,
    #[tsify(type = "string | null")]
    pub release_locked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct CreateBranchRequest {
    pub name: String,
    #[tsify(type = "string")]
    pub parent_branch_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct SetActiveAssetVersionRequest {
    #[tsify(type = "string")]
    pub asset_version_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct ActiveNodeLockDto {
    pub node_uuid_path: String,
    #[tsify(type = "string")]
    pub holder_user_id: Uuid,
    #[tsify(type = "string")]
    pub holder_session_id: Uuid,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub fencing_token: u64,
    #[tsify(type = "string")]
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct BranchSnapshotResponse {
    #[tsify(type = "string")]
    pub branch_id: Uuid,
    #[tsify(type = "string | null")]
    pub head_snapshot_id: Option<Uuid>,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub branch_sequence: u64,
    pub state_update_b64: String,
    pub active_locks: Vec<ActiveNodeLockDto>,
}

// =============================================================================
// Domain 7: Asset Upload Sessions (`/api/v1/uploads`)
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UploadStatus {
    Initiated,
    Uploading,
    Completing,
    Completed,
    Expired,
    Aborted,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct InitiateUploadRequest {
    pub original_filename: String,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub expected_size_bytes: u64,
    pub expected_sha256: String,
    pub part_size_bytes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct PresignedPartUrl {
    pub part_number: u32,
    pub put_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct InitiateUploadResponse {
    #[tsify(type = "string")]
    pub session_id: Uuid,
    pub s3_multipart_upload_id: String,
    pub raw_storage_key: String,
    pub part_size_bytes: u32,
    pub parts: Vec<PresignedPartUrl>,
    #[tsify(type = "string")]
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct CompletedPartEtag {
    pub part_number: u32,
    pub etag: String,
}

/// Completes a multipart upload session (all part etags submitted).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct CompleteUploadRequest {
    pub parts: Vec<CompletedPartEtag>,
}

// =============================================================================
// Domain 1b: Password Reset (`/api/v1/auth/password-reset`)
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct PasswordResetRequest {
    pub email: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct PasswordResetResponse {
    /// Always returns success to prevent email enumeration
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct PasswordResetVerifyRequest {
    /// The single-use token returned by the reset request endpoint
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct PasswordResetTokenValidatedResponse {
    /// Valid until the token TTL expires
    #[serde(with = "crate::ws::js_safe_u64")]
    pub valid_for_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct PasswordResetCompleteRequest {
    /// The single-use token from reset request
    pub token: String,
    /// New plaintext password (min 8 chars, complexity enforced)
    pub new_password: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct PasswordResetCompleteResponse {
    pub success: bool,
}

// =============================================================================
// Domain 8: Asset Versions, Derived Artifacts & WASM Pre-Flight Report
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ArtifactType {
    MeshoptGlb,
    DracoGlb,
    Ktx2Textures,
    Lod0,
    Lod1,
    Lod2,
    Thumbnail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ValidationStatus {
    Pending,
    Validated,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BudgetStatus {
    Pending,
    Passed,
    Warning,
    Exceeded,
    Overridden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProcessingStatus {
    Pending,
    Processing,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CompressionRecommendation {
    None,
    MeshoptGlb,
    DracoGlb,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Tsify)]
pub struct PreFlightAuditReport {
    #[serde(with = "crate::ws::js_safe_u64")]
    pub byte_length: u64,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub triangle_count: u64,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub vertex_count: u64,
    pub draw_calls: u32,
    pub material_count: u32,
    pub texture_count: u32,
    pub max_texture_dimension: u32,
    pub has_skinning: bool,
    pub has_morph_targets: bool,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub estimated_vram_bytes: u64,
    pub estimated_vram_mb: f64,
    pub sha256_hash: String,
    pub recommended_compression: CompressionRecommendation,
    pub budget_status: BudgetStatus,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Tsify)]
pub struct AssetVersionDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    #[tsify(type = "string")]
    pub org_id: Uuid,
    #[tsify(type = "string")]
    pub scene_id: Uuid,
    #[tsify(type = "string")]
    pub branch_id: Uuid,
    pub version_number: u32,
    pub raw_storage_key: String,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub actual_size_bytes: u64,
    pub sha256_hash: String,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub triangle_count: u64,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub vertex_count: u64,
    pub draw_calls: u32,
    pub max_texture_dimension: u32,
    pub estimated_vram_mb: f64,
    pub has_skinning: bool,
    pub has_morph_targets: bool,
    pub validation_status: ValidationStatus,
    pub budget_status: BudgetStatus,
    pub processing_status: ProcessingStatus,
    pub budget_override_pct: Option<f64>,
    pub budget_override_reason: Option<String>,
    #[tsify(type = "string")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct AssetArtifactDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    #[tsify(type = "string")]
    pub asset_version_id: Uuid,
    pub artifact_type: ArtifactType,
    pub storage_key: String,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub size_bytes: u64,
    pub sha256_hash: String,
    pub compression_codec: Option<String>,
    pub lod_level: Option<u8>,
    #[tsify(type = "string")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Tsify)]
pub struct BoundedBudgetOverrideRequest {
    pub override_pct: f64,
    pub reason: String,
}

// =============================================================================
// Domain 9: Processing Jobs (`/api/v1/jobs`)
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum JobType {
    ServerValidate,
    GeometryCompress,
    Ktx2Transcode,
    LodGenerate,
    ThumbnailRender,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum JobStatus {
    Queued,
    Running,
    Completed,
    Failed,
    DeadLetter,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct ProcessingJobDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    #[tsify(type = "string")]
    pub asset_version_id: Uuid,
    pub job_type: JobType,
    pub status: JobStatus,
    pub attempt_count: u16,
    pub max_attempts: u16,
    pub worker_id: Option<String>,
    #[tsify(type = "string | null")]
    pub worker_attempt_id: Option<Uuid>,
    #[tsify(type = "string | null")]
    pub lease_expires_at: Option<DateTime<Utc>>,
    pub error_message: Option<String>,
}

// =============================================================================
// Domain 10: Merge Requests (`/api/v1/merge-requests`)
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MergeStatus {
    Open,
    ConflictDetected,
    ReadyToMerge,
    Merged,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ConflictResolutionStrategy {
    Ours,
    Theirs,
    Custom,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Tsify)]
pub struct MergeConflictDto {
    pub conflict_id: String,
    pub node_uuid_path: String,
    pub property_kind: String,
    #[tsify(type = "unknown")]
    pub base_value: serde_json::Value,
    #[tsify(type = "unknown")]
    pub source_value: serde_json::Value,
    #[tsify(type = "unknown")]
    pub target_value: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Tsify)]
pub struct MergeRequestDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    #[tsify(type = "string")]
    pub scene_id: Uuid,
    #[tsify(type = "string")]
    pub source_branch_id: Uuid,
    #[tsify(type = "string")]
    pub target_branch_id: Uuid,
    #[tsify(type = "string")]
    pub common_ancestor_snapshot_id: Uuid,
    #[tsify(type = "string")]
    pub source_snapshot_id: Uuid,
    #[tsify(type = "string")]
    pub target_snapshot_id: Uuid,
    #[tsify(type = "string | null")]
    pub result_snapshot_id: Option<Uuid>,
    pub status: MergeStatus,
    pub conflicts: Vec<MergeConflictDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct CreateMergeRequest {
    #[tsify(type = "string")]
    pub source_branch_id: Uuid,
    #[tsify(type = "string")]
    pub target_branch_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Tsify)]
pub struct ConflictResolutionEntry {
    pub conflict_id: String,
    pub strategy: ConflictResolutionStrategy,
    #[tsify(type = "unknown")]
    pub custom_value: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Tsify)]
pub struct ResolveMergeRequest {
    pub resolutions: Vec<ConflictResolutionEntry>,
}

// =============================================================================
// Domain 11: Spatial Annotations (`/api/v1/annotations`)
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AnnotationSeverity {
    Info,
    Minor,
    Blocker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AnnotationStatus {
    Open,
    InProgress,
    Resolved,
    WontFix,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Tsify)]
pub struct SpatialAnnotationDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    #[tsify(type = "string")]
    pub branch_id: Uuid,
    #[tsify(type = "string")]
    pub asset_version_id: Uuid,
    pub pin_number: u32,
    pub position: Vec3,
    pub normal: Vec3,
    pub camera_position: Vec3,
    pub camera_target: Vec3,
    pub title: String,
    pub body: String,
    pub severity: AnnotationSeverity,
    pub status: AnnotationStatus,
    #[tsify(type = "string | null")]
    pub author_user_id: Option<Uuid>,
    #[tsify(type = "string | null")]
    pub author_guest_link_id: Option<Uuid>,
    pub guest_display_name: Option<String>,
    #[tsify(type = "string")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Tsify)]
pub struct CreateAnnotationRequest {
    #[tsify(type = "string")]
    pub asset_version_id: Uuid,
    pub position: Vec3,
    pub normal: Vec3,
    pub camera_position: Vec3,
    pub camera_target: Vec3,
    pub title: String,
    pub body: String,
    pub severity: AnnotationSeverity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct UpdateAnnotationRequest {
    pub title: Option<String>,
    pub body: Option<String>,
    pub severity: Option<AnnotationSeverity>,
    pub status: Option<AnnotationStatus>,
}

// =============================================================================
// Domain 12: Annotation Comments (`/api/v1/annotations/{id}/comments`)
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct AnnotationCommentDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    #[tsify(type = "string")]
    pub annotation_id: Uuid,
    pub body: String,
    #[tsify(type = "string | null")]
    pub author_user_id: Option<Uuid>,
    #[tsify(type = "string | null")]
    pub author_guest_link_id: Option<Uuid>,
    pub guest_display_name: Option<String>,
    #[tsify(type = "string")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct CreateCommentRequest {
    pub body: String,
}

// =============================================================================
// Domain 13: Guest Reviews (`/api/v1/guest-links` & `/api/v1/guest-reviews`)
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct GuestShareLinkDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    #[tsify(type = "string")]
    pub branch_id: Uuid,
    pub label: String,
    pub watermark_text: String,
    pub allow_commenting: bool,
    pub max_views: u32,
    pub view_count: u32,
    #[tsify(type = "string")]
    pub expires_at: DateTime<Utc>,
    #[tsify(type = "string | null")]
    pub revoked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct CreateGuestShareLinkRequest {
    pub label: String,
    pub watermark_text: String,
    pub allow_commenting: bool,
    pub max_views: u32,
    pub ttl_hours: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct GuestReviewBootstrapDto {
    pub scene_name: String,
    pub branch_name: String,
    pub watermark_text: String,
    pub allow_commenting: bool,
    pub asset_download_url: String,
    pub remaining_views: u32,
}

// =============================================================================
// Domain 14: Release Approvals & 6 Pre-Release Gates (`/api/v1/releases`)
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ApprovalDecision {
    Approved,
    Rejected,
    ChangesRequested,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct ReleaseGateCheckDto {
    pub gate_number: u8,
    pub gate_key: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct ReleaseGateEvaluationDto {
    #[tsify(type = "string")]
    pub branch_id: Uuid,
    pub all_passed: bool,
    pub passed_count: u8,
    pub total_gates: u8,
    pub checks: Vec<ReleaseGateCheckDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct ApproveReleaseRequest {
    pub decision: ApprovalDecision,
    pub totp_code: String,
    #[tsify(type = "string")]
    pub expected_head_snapshot_id: Uuid,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Tsify)]
pub struct ReleaseApprovalDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    #[tsify(type = "string")]
    pub branch_id: Uuid,
    #[tsify(type = "string")]
    pub asset_version_id: Uuid,
    #[tsify(type = "string")]
    pub release_snapshot_id: Uuid,
    #[tsify(type = "string")]
    pub approver_user_id: Uuid,
    pub decision: ApprovalDecision,
    #[tsify(type = "string")]
    pub mfa_verified_at: DateTime<Utc>,
    #[tsify(type = "Record<string, unknown>")]
    pub gate_snapshot: serde_json::Value,
    pub notes: Option<String>,
    #[tsify(type = "string")]
    pub created_at: DateTime<Utc>,
}

// =============================================================================
// Domain 15: Immutable Audit Logs & WORM Verifier (`/api/v1/audit-logs`)
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AuditActorType {
    User,
    Guest,
    Worker,
    System,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Tsify)]
pub struct AuditLogDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    #[tsify(type = "string")]
    pub org_id: Uuid,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub chain_sequence: u64,
    pub actor_type: AuditActorType,
    #[tsify(type = "string | null")]
    pub actor_user_id: Option<Uuid>,
    #[tsify(type = "string | null")]
    pub actor_guest_link_id: Option<Uuid>,
    pub action: String,
    pub resource_type: String,
    #[tsify(type = "string | null")]
    pub resource_id: Option<Uuid>,
    #[tsify(type = "string | null")]
    pub branch_id: Option<Uuid>,
    #[tsify(type = "Record<string, unknown> | null")]
    pub before_state: Option<serde_json::Value>,
    #[tsify(type = "Record<string, unknown> | null")]
    pub after_state: Option<serde_json::Value>,
    pub prev_hash: String,
    pub event_hash: String,
    #[tsify(type = "string")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct AuditHashCheckpointDto {
    #[tsify(type = "string")]
    pub id: Uuid,
    #[tsify(type = "string")]
    pub org_id: Uuid,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub start_chain_sequence: u64,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub end_chain_sequence: u64,
    pub event_count: u32,
    pub merkle_root: String,
    pub kms_key_id: String,
    pub worm_bucket: String,
    pub worm_object_key: String,
    #[tsify(type = "string")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct AuditChainVerificationDto {
    #[tsify(type = "string")]
    pub org_id: Uuid,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub verified_events: u64,
    #[serde(with = "crate::ws::js_safe_u64")]
    pub head_chain_sequence: u64,
    pub head_event_hash: String,
    pub contiguous: bool,
    pub hash_chain_valid: bool,
    pub worm_anchor_verified: bool,
}
