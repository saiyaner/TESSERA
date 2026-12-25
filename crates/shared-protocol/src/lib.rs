#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! TESSERA v3.1 Shared Protocol Crate.
//!
//! Provides:
//! - [`rest`]: All 15 `/api/v1` REST API domain DTOs.
//! - [`ws`]: Big-Endian binary WebSocket framing (`256 KiB` cap), 12 events,
//!   exact-match `NodeLockProof`, and `ReplayFromSequence`.
//! - [`export_typescript_declarations`]: Deterministic `tsify` TypeScript output
//!   synchronized with `apps/web/src/types/protocol.ts`.

pub mod rest;
pub mod ws;

pub use ws::{
    decode_frame, encode_frame, frame_flags, is_js_safe_u64, ProtocolError, WsFrame, WsFrameHeader,
    WsMessageType, FRAME_HEADER_BYTES, MAX_FRAME_BYTES, MAX_SAFE_JS_INTEGER, PROTOCOL_MAGIC,
    PROTOCOL_VERSION,
};

use tsify::Tsify;

/// Generates the complete, canonical TypeScript declaration file directly from
/// `tsify::Tsify::DECL` for every REST and WebSocket contract type.
pub fn export_typescript_declarations() -> String {
    let decls: &[&str] = &[
        // Primitives & envelopes
        rest::Vec3::DECL,
        rest::ApiErrorResponse::DECL,
        rest::TechnicalBudgetSpec::DECL,
        // 1. Auth & MFA
        rest::UserStatus::DECL,
        rest::UserProfileDto::DECL,
        rest::RegisterRequest::DECL,
        rest::LoginRequest::DECL,
        rest::LoginResponse::DECL,
        rest::MfaEnrollResponse::DECL,
        rest::MfaVerifyRequest::DECL,
        rest::RefreshTokenResponse::DECL,
        rest::IssueWsTicketRequest::DECL,
        rest::IssueWsTicketResponse::DECL,
        // 1a. Session Management
        rest::SessionDto::DECL,
        rest::SessionListResponse::DECL,
        rest::SessionRevokeRequest::DECL,
        rest::SessionRevokeResponse::DECL,
        // 1b. Password Reset
        rest::PasswordResetRequest::DECL,
        rest::PasswordResetResponse::DECL,
        rest::PasswordResetVerifyRequest::DECL,
        rest::PasswordResetTokenValidatedResponse::DECL,
        rest::PasswordResetCompleteRequest::DECL,
        rest::PasswordResetCompleteResponse::DECL,
        // 2. Organizations
        rest::OrgTier::DECL,
        rest::OrgStatus::DECL,
        rest::OrganizationDto::DECL,
        rest::CreateOrganizationRequest::DECL,
        // 3. Workspaces
        rest::WorkspaceDto::DECL,
        rest::CreateWorkspaceRequest::DECL,
        // 4. Members & RBAC
        rest::OrgRole::DECL,
        rest::MemberStatus::DECL,
        rest::WorkspaceRole::DECL,
        rest::OrgMemberDto::DECL,
        rest::WorkspaceMemberDto::DECL,
        rest::InviteMemberRequest::DECL,
        rest::UpdateWorkspaceRoleRequest::DECL,
        // 5. Scenes
        rest::SceneDto::DECL,
        rest::CreateSceneRequest::DECL,
        rest::UpdateSceneRequest::DECL,
        // 6. Branches
        rest::BranchStatus::DECL,
        rest::ReviewStatus::DECL,
        rest::BranchDto::DECL,
        rest::CreateBranchRequest::DECL,
        rest::SetActiveAssetVersionRequest::DECL,
        rest::ActiveNodeLockDto::DECL,
        rest::BranchSnapshotResponse::DECL,
        // 7. Asset Upload Sessions
        rest::UploadStatus::DECL,
        rest::InitiateUploadRequest::DECL,
        rest::PresignedPartUrl::DECL,
        rest::InitiateUploadResponse::DECL,
        rest::CompletedPartEtag::DECL,
        rest::CompleteUploadRequest::DECL,
        // 8. Asset Versions, Derived Artifacts & Pre-Flight Report
        rest::ArtifactType::DECL,
        rest::ValidationStatus::DECL,
        rest::BudgetStatus::DECL,
        rest::ProcessingStatus::DECL,
        rest::CompressionRecommendation::DECL,
        rest::PreFlightAuditReport::DECL,
        rest::AssetVersionDto::DECL,
        rest::AssetArtifactDto::DECL,
        rest::BoundedBudgetOverrideRequest::DECL,
        // 9. Processing Jobs
        rest::JobType::DECL,
        rest::JobStatus::DECL,
        rest::ProcessingJobDto::DECL,
        // 10. Merge Requests
        rest::MergeStatus::DECL,
        rest::ConflictResolutionStrategy::DECL,
        rest::MergeConflictDto::DECL,
        rest::MergeRequestDto::DECL,
        rest::CreateMergeRequest::DECL,
        rest::ConflictResolutionEntry::DECL,
        rest::ResolveMergeRequest::DECL,
        // 11. Spatial Annotations
        rest::AnnotationSeverity::DECL,
        rest::AnnotationStatus::DECL,
        rest::SpatialAnnotationDto::DECL,
        rest::CreateAnnotationRequest::DECL,
        rest::UpdateAnnotationRequest::DECL,
        // 12. Comments
        rest::AnnotationCommentDto::DECL,
        rest::CreateCommentRequest::DECL,
        // 13. Guest Reviews
        rest::GuestShareLinkDto::DECL,
        rest::CreateGuestShareLinkRequest::DECL,
        rest::GuestReviewBootstrapDto::DECL,
        // 14. Release Approvals
        rest::ApprovalDecision::DECL,
        rest::ReleaseGateCheckDto::DECL,
        rest::ReleaseGateEvaluationDto::DECL,
        rest::ApproveReleaseRequest::DECL,
        rest::ReleaseApprovalDto::DECL,
        // 15. Audit Logs & WORM Checkpoints
        rest::AuditActorType::DECL,
        rest::AuditLogDto::DECL,
        rest::AuditHashCheckpointDto::DECL,
        rest::AuditChainVerificationDto::DECL,
        // WebSocket Binary Framing & 12 Events
        ws::WsMessageType::DECL,
        ws::WsFrameHeader::DECL,
        ws::NodeLockProof::DECL,
        ws::ReplayFromSequence::DECL,
        ws::AcquireNodeLockRequest::DECL,
        ws::RenewNodeLockRequest::DECL,
        ws::ReleaseNodeLockRequest::DECL,
        ws::FrameAck::DECL,
        ws::WsEvent::DECL,
    ];

    let mut out = String::with_capacity(16 * 1024);
    out.push_str("// =============================================================================\n");
    out.push_str("// AUTO-GENERATED BY `crates/shared-protocol` (serde + tsify). DO NOT EDIT.\n");
    out.push_str("// Regenerate via: `cargo run -p shared-protocol --bin export_ts`\n");
    out.push_str("// =============================================================================\n\n");
    out.push_str(&format!(
        "export const PROTOCOL_MAGIC = 0x{:04X} as const;\n",
        PROTOCOL_MAGIC
    ));
    out.push_str(&format!(
        "export const PROTOCOL_VERSION = {} as const;\n",
        PROTOCOL_VERSION
    ));
    out.push_str(&format!(
        "export const FRAME_HEADER_BYTES = {} as const;\n",
        FRAME_HEADER_BYTES
    ));
    out.push_str(&format!(
        "export const MAX_FRAME_BYTES = {} as const;\n",
        MAX_FRAME_BYTES
    ));
    out.push_str(&format!(
        "export const MAX_SAFE_JS_INTEGER = {} as const;\n\n",
        MAX_SAFE_JS_INTEGER
    ));
    out.push_str("export const FRAME_FLAGS = {\n");
    out.push_str(&format!("  RELIABLE: {},\n", frame_flags::RELIABLE));
    out.push_str(&format!("  EPHEMERAL: {},\n", frame_flags::EPHEMERAL));
    out.push_str(&format!("  ACK_REQUIRED: {},\n", frame_flags::ACK_REQUIRED));
    out.push_str("} as const;\n\n");

    for decl in decls {
        out.push_str(decl.trim());
        out.push_str("\n\n");
    }
    out
}
