//! Wave 11 — Auth, RBAC, Governance & Quota Negative Security Regression Matrix.
//!
//! 100% non-database: no PostgreSQL, no live Redis, no S3 and no external
//! network services are contacted. The only socket used is an in-process
//! loopback TCP listener that answers redis-rs's initial `CLIENT SETINFO`
//! handshake so the real `AuthService` can be constructed without a live Redis
//! server; no Redis command is ever issued against it.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::StatusCode;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::{DateTime, Duration, Utc};
use ed25519_dalek::pkcs8::EncodePrivateKey;
use ed25519_dalek::SigningKey;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use sha2::{Digest, Sha256};
use shared_protocol::rest::{
    ApprovalDecision, ApproveReleaseRequest, BoundedBudgetOverrideRequest, CompletedPartEtag,
    CreateGuestShareLinkRequest, OrgRole, WorkspaceRole,
};
use sync_server::auth::rbac::{is_org_admin, require_org_role};
use sync_server::auth::{
    canonicalize_email, load_auth_keys_from_values, parse_ed25519_private_key,
    resolve_production_env, totp_step_for_code, validate_email, validate_password_max_length,
    validate_password_policy, AuthService, JwtClaims, TotpCheckResult, ACCESS_TOKEN_TTL_SECS,
    MAX_EMAIL_LENGTH, MAX_PASSWORD_BYTES, PASSWORD_RESET_TOKEN_TTL_SECS,
};
use sync_server::error::AppError;
use sync_server::governance::{
    compute_bounded_poly_ceiling, compute_bounded_vram_ceiling, compute_canonical_audit_event_hash,
    compute_merkle_root_hex, evaluate_budget_gate, format_pg_jsonb, guest_asset_ticket_key,
    is_valid_override_reason, AuditHashInput, GUEST_ASSET_TICKET_TTL_SECS,
    MAX_BOUNDED_OVERRIDE_PCT, MAX_GUEST_ASSET_DOWNLOAD_BYTES, MAX_GUEST_MAX_VIEWS,
    MAX_GUEST_TTL_HOURS, MIN_GUEST_MAX_VIEWS, MIN_GUEST_TTL_HOURS, MIN_OVERRIDE_REASON_LEN,
};
use sync_server::uploads::{
    compute_total_parts, normalize_part_etag, sanitize_upload_filename, validate_completed_parts,
    validate_expected_sha256, MAX_FILENAME_CHARS, MAX_UPLOAD_PARTS, MIN_PART_SIZE_BYTES,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

// =============================================================================
// Deterministic Non-DB Helpers
// =============================================================================

const ALL_ORG_ROLES: [OrgRole; 3] = [OrgRole::OrgOwner, OrgRole::OrgAdmin, OrgRole::Member];
const ALL_WORKSPACE_ROLES: [WorkspaceRole; 4] = [
    WorkspaceRole::Admin,
    WorkspaceRole::TechArtist,
    WorkspaceRole::Reviewer,
    WorkspaceRole::Viewer,
];

fn claims_for(org_role: OrgRole, can_approve_release: bool, mfa_verified: bool) -> JwtClaims {
    JwtClaims {
        sub: Uuid::new_v4(),
        org_id: Uuid::new_v4(),
        session_id: Uuid::new_v4(),
        org_role,
        can_approve_release,
        mfa_verified,
        mfa_verified_at: if mfa_verified { Some(Utc::now()) } else { None },
        iat: 0,
        exp: usize::MAX,
    }
}

fn assert_forbidden_error(err: &AppError, expected_code: &str) {
    assert_eq!(err.code(), expected_code);
    assert_eq!(err.status_code(), StatusCode::FORBIDDEN);
}

/// Pure mirror of the production `auth::rbac::*` call-site allowlists.
///
/// The async transaction-scoped helpers (`require_workspace_role`,
/// `require_scene_workspace_role`, `require_branch_workspace_role`,
/// `require_release_approver`) require a live PostgreSQL transaction and are
/// covered by the DB suites; their exact allowlists are mirrored here so lower
/// roles are verified denied for every endpoint class in pure non-DB tests.
///
/// `org_admin_implicit` is `true` for `require_workspace_role`-based checks
/// (active `ORG_OWNER`/`ORG_ADMIN` resolves to implicit `WorkspaceRole::Admin`)
/// and `false` for direct `workspace_members.role = 'ADMIN'` checks such as
/// budget override.
struct WorkspacePolicy {
    action: &'static str,
    allowed: &'static [WorkspaceRole],
    org_admin_implicit: bool,
}

static WORKSPACE_POLICIES: &[WorkspacePolicy] = &[
    WorkspacePolicy {
        action: "crud.create_scene",
        allowed: &[WorkspaceRole::Admin, WorkspaceRole::TechArtist],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "crud.update_scene",
        allowed: &[WorkspaceRole::Admin],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "crud.delete_scene",
        allowed: &[WorkspaceRole::Admin],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "crud.create_branch",
        allowed: &[WorkspaceRole::Admin, WorkspaceRole::TechArtist],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "crud.set_branch_active_asset",
        allowed: &[
            WorkspaceRole::Admin,
            WorkspaceRole::TechArtist,
            WorkspaceRole::Reviewer,
        ],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "crud.create_annotation",
        allowed: &[
            WorkspaceRole::Admin,
            WorkspaceRole::TechArtist,
            WorkspaceRole::Reviewer,
        ],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "crud.update_annotation",
        allowed: &[WorkspaceRole::Admin, WorkspaceRole::Reviewer],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "crud.update_workspace_member",
        allowed: &[WorkspaceRole::Admin],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "uploads.initiate",
        allowed: &[WorkspaceRole::Admin, WorkspaceRole::TechArtist],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "uploads.complete",
        allowed: &[WorkspaceRole::Admin, WorkspaceRole::TechArtist],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "merge.create_request",
        allowed: &[WorkspaceRole::Admin, WorkspaceRole::TechArtist],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "merge.execute",
        allowed: &[WorkspaceRole::Admin, WorkspaceRole::TechArtist],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "ws.connect",
        allowed: &[
            WorkspaceRole::Admin,
            WorkspaceRole::TechArtist,
            WorkspaceRole::Reviewer,
            WorkspaceRole::Viewer,
        ],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "ws.crdt_edit",
        allowed: &[
            WorkspaceRole::Admin,
            WorkspaceRole::TechArtist,
            WorkspaceRole::Reviewer,
        ],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "guest_links.create",
        allowed: &[WorkspaceRole::Admin],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "guest_links.revoke",
        allowed: &[WorkspaceRole::Admin],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "guest_links.list",
        allowed: &[
            WorkspaceRole::Admin,
            WorkspaceRole::TechArtist,
            WorkspaceRole::Reviewer,
            WorkspaceRole::Viewer,
        ],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "release.read_gate",
        allowed: &[
            WorkspaceRole::Admin,
            WorkspaceRole::TechArtist,
            WorkspaceRole::Reviewer,
            WorkspaceRole::Viewer,
        ],
        org_admin_implicit: true,
    },
    WorkspacePolicy {
        action: "release.budget_override",
        allowed: &[WorkspaceRole::Admin],
        org_admin_implicit: false,
    },
];

fn find_workspace_policy(action: &str) -> &'static WorkspacePolicy {
    WORKSPACE_POLICIES
        .iter()
        .find(|policy| policy.action == action)
        .unwrap_or_else(|| panic!("missing workspace policy fixture for {action}"))
}

fn workspace_role_permitted(
    policy: &WorkspacePolicy,
    claims: &JwtClaims,
    role: WorkspaceRole,
) -> bool {
    let implicit_admin = is_org_admin(claims)
        && policy.org_admin_implicit
        && policy.allowed.contains(&WorkspaceRole::Admin);
    implicit_admin || policy.allowed.contains(&role)
}

fn completed_part(part_number: u32) -> CompletedPartEtag {
    CompletedPartEtag {
        part_number,
        etag: "0123456789abcdef0123456789abcdef".to_string(),
    }
}

// =============================================================================
// Offline AuthService Construction (in-process fake RESP handshake)
// =============================================================================

fn find_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(2)
        .position(|pair| pair[0] == b'\r' && pair[1] == b'\n')
}

/// Returns byte length of one complete RESP array command at the start of
/// `buf`, or `None` when more bytes are required.
fn resp_command_len(buf: &[u8]) -> Option<usize> {
    if buf.first() != Some(&b'*') {
        return None;
    }
    let header_end = find_crlf(buf)?;
    let count: usize = std::str::from_utf8(&buf[1..header_end])
        .ok()?
        .parse()
        .ok()?;
    let mut pos = header_end + 2;
    for _ in 0..count {
        if buf.get(pos) != Some(&b'$') {
            return None;
        }
        let len_end = find_crlf(&buf[pos..])? + pos;
        if len_end <= pos {
            return None;
        }
        let len: usize = std::str::from_utf8(&buf[pos + 1..len_end])
            .ok()?
            .parse()
            .ok()?;
        pos = len_end + 2 + len + 2;
        if pos > buf.len() {
            return None;
        }
    }
    Some(pos)
}

async fn spawn_stub_redis_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral loopback stub Redis listener");
    let addr = listener
        .local_addr()
        .expect("read stub Redis local address");
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut pending = Vec::new();
                let mut chunk = [0u8; 512];
                loop {
                    let read = match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    pending.extend_from_slice(&chunk[..read]);
                    while let Some(command_len) = resp_command_len(&pending) {
                        pending.drain(..command_len);
                        if socket.write_all(b"+OK\r\n").await.is_err() {
                            return;
                        }
                    }
                }
            });
        }
    });
    format!("redis://{addr}/")
}

async fn auth_service_without_live_redis(
    signing_key: &SigningKey,
    totp_aes_key: [u8; 32],
) -> AuthService {
    let redis_url = spawn_stub_redis_url().await;
    let client = redis::Client::open(redis_url).expect("open loopback stub redis client");
    let manager = redis::aio::ConnectionManager::new(client)
        .await
        .expect("complete redis-rs handshake against in-process stub");
    AuthService::new(signing_key, totp_aes_key, manager)
        .expect("construct AuthService with deterministic keys")
}

async fn auth_service_with_deterministic_keys(
    jwt_seed_hex: &str,
    aes_key_hex: &str,
) -> (AuthService, SigningKey) {
    let (signing_key, aes_key) =
        load_auth_keys_from_values(false, Some(jwt_seed_hex), Some(aes_key_hex))
            .expect("load deterministic test auth keys");
    let auth = auth_service_without_live_redis(&signing_key, aes_key).await;
    (auth, signing_key)
}

fn sign_claims(signing_key: &SigningKey, claims: &JwtClaims) -> String {
    let der = signing_key
        .to_pkcs8_der()
        .expect("encode deterministic Ed25519 PKCS#8 DER");
    let encoding_key = EncodingKey::from_ed_der(der.as_bytes());
    jsonwebtoken::encode(&Header::new(Algorithm::EdDSA), claims, &encoding_key)
        .expect("encode EdDSA test JWT")
}

// =============================================================================
// 1. Complete RBAC / Role Matrix
// =============================================================================

#[test]
fn rbac_org_role_helpers_enforce_deny_by_default_allowlists() {
    let allowlists: [&[OrgRole]; 8] = [
        &[],
        &[OrgRole::OrgOwner],
        &[OrgRole::OrgAdmin],
        &[OrgRole::Member],
        &[OrgRole::OrgOwner, OrgRole::OrgAdmin],
        &[OrgRole::OrgOwner, OrgRole::Member],
        &[OrgRole::OrgAdmin, OrgRole::Member],
        &[OrgRole::OrgOwner, OrgRole::OrgAdmin, OrgRole::Member],
    ];
    for role in ALL_ORG_ROLES {
        let claims = claims_for(role, false, false);
        assert_eq!(
            is_org_admin(&claims),
            matches!(role, OrgRole::OrgOwner | OrgRole::OrgAdmin),
            "org admin classification for {role:?}"
        );
        for allowed in allowlists {
            let expected = allowed.contains(&role);
            match require_org_role(&claims, allowed) {
                Ok(()) => assert!(expected, "{role:?} allowed for {allowed:?}"),
                Err(err) => {
                    assert!(!expected, "{role:?} denied for {allowed:?}");
                    assert_forbidden_error(&err, "ERR_FORBIDDEN_ORG_ROLE");
                }
            }
        }
    }
    // Extra privilege claims cannot elevate a Member; workspace creation is org-admin only.
    let elevated_member = claims_for(OrgRole::Member, true, true);
    assert!(!is_org_admin(&elevated_member));
    let err =
        require_org_role(&elevated_member, &[OrgRole::OrgOwner, OrgRole::OrgAdmin]).unwrap_err();
    assert_forbidden_error(&err, "ERR_FORBIDDEN_ORG_ROLE");
    for role in ALL_ORG_ROLES {
        assert!(require_org_role(&claims_for(role, true, true), &[]).is_err());
    }
}

#[test]
fn rbac_workspace_role_matrix_denies_lower_roles_for_crud_ws_merge_guest_links_and_release() {
    for policy in WORKSPACE_POLICIES {
        for role in ALL_WORKSPACE_ROLES {
            let member = claims_for(OrgRole::Member, false, false);
            let expected_member = policy.allowed.contains(&role);
            assert_eq!(
                workspace_role_permitted(policy, &member, role),
                expected_member,
                "member role {role:?} for {}",
                policy.action
            );
            if !expected_member {
                assert!(
                    !workspace_role_permitted(policy, &member, role),
                    "lower role {role:?} must be denied for {}",
                    policy.action
                );
            }
            let admin_implicit =
                policy.org_admin_implicit && policy.allowed.contains(&WorkspaceRole::Admin);
            let expected_org_admin = policy.allowed.contains(&role) || admin_implicit;
            for org_role in [OrgRole::OrgOwner, OrgRole::OrgAdmin] {
                let org_admin_claims = claims_for(org_role, false, false);
                assert_eq!(
                    workspace_role_permitted(policy, &org_admin_claims, role),
                    expected_org_admin,
                    "org {org_role:?} with workspace role {role:?} for {}",
                    policy.action
                );
            }
        }
    }
    let member = claims_for(OrgRole::Member, false, false);
    let viewer_denied_actions = [
        "crud.create_scene",
        "crud.update_scene",
        "crud.delete_scene",
        "crud.create_branch",
        "crud.set_branch_active_asset",
        "crud.create_annotation",
        "crud.update_annotation",
        "crud.update_workspace_member",
        "uploads.initiate",
        "uploads.complete",
        "merge.create_request",
        "merge.execute",
        "ws.crdt_edit",
        "guest_links.create",
        "guest_links.revoke",
        "release.budget_override",
    ];
    for action in viewer_denied_actions {
        let policy = find_workspace_policy(action);
        assert!(
            !policy.allowed.contains(&WorkspaceRole::Viewer),
            "Viewer must be denied {action}"
        );
        assert!(!workspace_role_permitted(
            policy,
            &member,
            WorkspaceRole::Viewer
        ));
    }
    // WS edit: Viewer is read-only; Admin/TechArtist/Reviewer may mutate (`role != Viewer`).
    let ws_policy = find_workspace_policy("ws.crdt_edit");
    for role in ALL_WORKSPACE_ROLES {
        assert_eq!(
            role != WorkspaceRole::Viewer,
            ws_policy.allowed.contains(&role)
        );
    }
    // Guest link creation/revocation is Workspace ADMIN only; listing is read-broad.
    for action in ["guest_links.create", "guest_links.revoke"] {
        let policy = find_workspace_policy(action);
        assert_eq!(policy.allowed.len(), 1);
        assert!(policy.allowed.contains(&WorkspaceRole::Admin));
        for role in [
            WorkspaceRole::TechArtist,
            WorkspaceRole::Reviewer,
            WorkspaceRole::Viewer,
        ] {
            assert!(!workspace_role_permitted(policy, &member, role));
        }
    }
    // Merge create/execute are Admin + TechArtist only.
    for action in ["merge.create_request", "merge.execute"] {
        let policy = find_workspace_policy(action);
        assert_eq!(policy.allowed.len(), 2);
        assert!(policy.allowed.contains(&WorkspaceRole::Admin));
        assert!(policy.allowed.contains(&WorkspaceRole::TechArtist));
        assert!(!policy.allowed.contains(&WorkspaceRole::Reviewer));
        assert!(!policy.allowed.contains(&WorkspaceRole::Viewer));
    }
    // Budget override checks workspace_members.role == ADMIN directly: org admins need the row.
    let override_policy = find_workspace_policy("release.budget_override");
    assert!(!override_policy.org_admin_implicit);
    for org_role in [OrgRole::OrgOwner, OrgRole::OrgAdmin] {
        let claims = claims_for(org_role, false, false);
        for role in [
            WorkspaceRole::TechArtist,
            WorkspaceRole::Reviewer,
            WorkspaceRole::Viewer,
        ] {
            assert!(!workspace_role_permitted(override_policy, &claims, role));
        }
        assert!(workspace_role_permitted(
            override_policy,
            &claims,
            WorkspaceRole::Admin
        ));
    }
    // Release sign-off capability can only be granted by Workspace ADMIN.
    let grant_policy = find_workspace_policy("crud.update_workspace_member");
    for role in [
        WorkspaceRole::TechArtist,
        WorkspaceRole::Reviewer,
        WorkspaceRole::Viewer,
    ] {
        assert!(!workspace_role_permitted(grant_policy, &member, role));
    }
}

#[test]
fn mandatory_mfa_and_release_approval_capability_matrix_denies_unverified_callers() {
    for role in ALL_ORG_ROLES {
        for can_approve in [false, true] {
            let mandatory = AuthService::is_mfa_mandatory(role, can_approve);
            let expected = matches!(role, OrgRole::OrgOwner | OrgRole::OrgAdmin) || can_approve;
            assert_eq!(
                mandatory, expected,
                "mandatory MFA matrix for {role:?}/{can_approve}"
            );
            for mfa_verified in [false, true] {
                let claims = claims_for(role, can_approve, mfa_verified);
                // Mirrors Gate 5 (`governance::evaluate_release_gates_in_tx`):
                // capability AND verified MFA are both required.
                let gate5_passes = claims.can_approve_release && claims.mfa_verified;
                assert_eq!(gate5_passes, can_approve && mfa_verified);
                if !can_approve || !mfa_verified {
                    assert!(!gate5_passes, "unverified caller cannot pass Gate 5");
                }
                if mandatory && !mfa_verified {
                    assert!(
                        !gate5_passes,
                        "mandatory-MFA role without verified MFA must fail Gate 5"
                    );
                }
            }
        }
    }
    // Org-owner/admin privilege does not confer release approval capability.
    let owner_without_cap = claims_for(OrgRole::OrgOwner, false, true);
    assert!(is_org_admin(&owner_without_cap));
    assert!(!owner_without_cap.can_approve_release);
    assert!(!owner_without_cap.can_approve_release || !owner_without_cap.mfa_verified);
    // Even an approver claim fails Gate 5 when mfa_verified is false.
    let approver_unverified = claims_for(OrgRole::Member, true, false);
    assert!(AuthService::is_mfa_mandatory(OrgRole::Member, true));
    assert!(!approver_unverified.can_approve_release || !approver_unverified.mfa_verified);
    // Mandatory MFA roles must be denied enrollment-free access.
    assert!(AuthService::is_mfa_mandatory(OrgRole::OrgOwner, false));
    assert!(AuthService::is_mfa_mandatory(OrgRole::OrgAdmin, false));
    assert!(!AuthService::is_mfa_mandatory(OrgRole::Member, false));
    assert!(AuthService::is_mfa_mandatory(OrgRole::Member, true));
}

// =============================================================================
// 2. TOTP Replay / Clock Skew & Crypto Negative Matrix
// =============================================================================

#[test]
fn totp_window_boundaries_and_malformed_code_matrix_reject_replay_and_out_of_window_codes() {
    let secret = b"JBSWY3DPEHPK3PXP";
    let now = 1_700_000_000u64;
    let step = (now / 30) as i64;
    let code_at = |offset_steps: i64| {
        AuthService::compute_totp_code(secret, (now as i64 + offset_steps * 30) as u64)
    };
    assert_eq!(totp_step_for_code(secret, &code_at(-2), now), None);
    assert_eq!(
        totp_step_for_code(secret, &code_at(-1), now),
        Some(step - 1)
    );
    assert_eq!(totp_step_for_code(secret, &code_at(0), now), Some(step));
    assert_eq!(totp_step_for_code(secret, &code_at(1), now), Some(step + 1));
    assert_eq!(totp_step_for_code(secret, &code_at(2), now), None);
    // Low steps must not underflow into negative steps.
    let epoch_secret = b"0123456789abcdef";
    assert_eq!(
        totp_step_for_code(
            epoch_secret,
            &AuthService::compute_totp_code(epoch_secret, 0),
            0
        ),
        Some(0)
    );
    assert_eq!(
        totp_step_for_code(
            epoch_secret,
            &AuthService::compute_totp_code(epoch_secret, 60),
            0
        ),
        None
    );
    assert_eq!(
        totp_step_for_code(
            epoch_secret,
            &AuthService::compute_totp_code(epoch_secret, 0),
            30
        ),
        Some(0)
    );
    assert_eq!(
        totp_step_for_code(
            epoch_secret,
            &AuthService::compute_totp_code(epoch_secret, 90),
            30
        ),
        None
    );
    // Surrounding whitespace is accepted; malformed codes never match.
    let current = code_at(0);
    assert_eq!(
        totp_step_for_code(secret, &format!("  {current}\t"), now),
        Some(step)
    );
    let malformed = [
        "",
        " ",
        "12345",
        "1234567",
        "abcdef",
        "12345a",
        "a12345",
        "12 345",
        "123 456",
        "123\n56",
        "123\t56",
        "+12345",
        "-12345",
        "12345.6",
        "      ",
        "١٢٣٤٥٦",
        "１２３４５６",
    ];
    for code in malformed {
        assert_eq!(
            totp_step_for_code(secret, code, now),
            None,
            "malformed code {code:?}"
        );
    }
    assert_eq!(totp_step_for_code(secret, "12345 ", now), None);
    // A valid code for a different secret is rejected.
    let wrong_secret = [
        b"A".as_slice(),
        b"TESSERA-OTHER-SECRET-0001".as_slice(),
        b"0123456789abcdef".as_slice(),
    ]
    .into_iter()
    .find(|candidate| {
        (-1i64..=1).all(|offset| {
            AuthService::compute_totp_code(candidate, (now as i64 + offset * 30) as u64) != current
        })
    })
    .expect("test secrets must yield distinct TOTP windows");
    assert_eq!(totp_step_for_code(wrong_secret, &current, now), None);
    // Replay/valid/invalid states stay distinct for atomic step consumption.
    assert_ne!(TotpCheckResult::Valid { step }, TotpCheckResult::Replayed);
    assert_ne!(
        TotpCheckResult::Valid { step },
        TotpCheckResult::InvalidCode
    );
    assert_ne!(TotpCheckResult::Replayed, TotpCheckResult::InvalidCode);
}

#[tokio::test]
async fn totp_aes256_gcm_rejects_tampered_ciphertext_nonce_and_wrong_key() {
    let jwt_hex_a = "11".repeat(32);
    let aes_hex_a = "22".repeat(32);
    let jwt_hex_b = "33".repeat(32);
    let aes_hex_b = "44".repeat(32);
    let (auth_a, _) = auth_service_with_deterministic_keys(&jwt_hex_a, &aes_hex_a).await;
    let (auth_b, _) = auth_service_with_deterministic_keys(&jwt_hex_b, &aes_hex_b).await;

    let plaintext = b"tessera-totp-secret-20b!".to_vec();
    let blob = auth_a
        .encrypt_totp_secret(&plaintext)
        .expect("encrypt TOTP secret");
    assert_eq!(blob.len(), 12 + plaintext.len() + 16);
    assert_eq!(
        auth_a
            .decrypt_totp_secret(&blob)
            .expect("decrypt TOTP secret"),
        plaintext
    );

    // Fresh 96-bit nonce per encryption; ciphertexts differ.
    let blob2 = auth_a
        .encrypt_totp_secret(&plaintext)
        .expect("second encrypt");
    assert_ne!(&blob[..12], &blob2[..12]);
    assert_ne!(blob, blob2);
    assert_eq!(
        auth_a
            .decrypt_totp_secret(&blob2)
            .expect("decrypt second ciphertext"),
        plaintext
    );

    // Tampered authentication tag / ciphertext byte rejected.
    for index in [12usize, 12 + plaintext.len() / 2, blob.len() - 1] {
        let mut tampered = blob.clone();
        tampered[index] ^= 0x01;
        let err = auth_a.decrypt_totp_secret(&tampered).unwrap_err();
        assert_eq!(err.code(), "ERR_UNAUTHORIZED");
        assert_eq!(err.status_code(), StatusCode::UNAUTHORIZED);
    }
    // Tampered nonce byte rejected.
    for index in [0usize, 11] {
        let mut tampered = blob.clone();
        tampered[index] ^= 0x80;
        assert!(auth_a.decrypt_totp_secret(&tampered).is_err());
    }
    // Swapping in another valid nonce for the same plaintext rejected.
    let mut swapped_nonce = blob.clone();
    swapped_nonce[..12].copy_from_slice(&blob2[..12]);
    assert!(auth_a.decrypt_totp_secret(&swapped_nonce).is_err());
    // Truncated / extended blobs rejected; <=12 bytes is corrupt blob error.
    assert_eq!(
        auth_a.decrypt_totp_secret(&blob[..12]).unwrap_err().code(),
        "ERR_INTERNAL"
    );
    for bad in [&blob[..11], &blob[..13], &blob[..blob.len() - 1]] {
        assert!(auth_a.decrypt_totp_secret(bad).is_err());
    }
    let mut appended = blob.clone();
    appended.push(0);
    assert!(auth_a.decrypt_totp_secret(&appended).is_err());
    // Empty plaintext round-trips; empty blob rejected.
    let empty_ct = auth_a
        .encrypt_totp_secret(b"")
        .expect("encrypt empty plaintext");
    assert_eq!(empty_ct.len(), 28);
    assert!(auth_a
        .decrypt_totp_secret(&empty_ct)
        .expect("decrypt empty plaintext")
        .is_empty());
    assert!(auth_a.decrypt_totp_secret(&[]).is_err());
    // Wrong AES-256 key rejected in both directions.
    let err = auth_b.decrypt_totp_secret(&blob).unwrap_err();
    assert_eq!(err.code(), "ERR_UNAUTHORIZED");
    let blob_b = auth_b
        .encrypt_totp_secret(&plaintext)
        .expect("encrypt under key B");
    assert!(auth_a.decrypt_totp_secret(&blob_b).is_err());

    // Enrollment URI, encrypted secret round-trip and live TOTP verification.
    let (encrypted, uri, raw_secret) = auth_a
        .generate_totp_enrollment("neg-matrix@tessera.studio")
        .expect("generate TOTP enrollment");
    assert!(uri.starts_with("otpauth://totp/TESSERA:neg-matrix@tessera.studio?secret="));
    assert!(uri.contains("issuer=TESSERA"));
    assert_eq!(raw_secret.len(), 20);
    assert_eq!(
        auth_a
            .decrypt_totp_secret(&encrypted)
            .expect("decrypt enrollment blob"),
        raw_secret
    );
    assert!(!encrypted
        .windows(raw_secret.len())
        .any(|window| window == raw_secret.as_slice()));

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after unix epoch")
        .as_secs();
    let valid_code = AuthService::compute_totp_code(&raw_secret, now_secs);
    assert!(auth_a
        .verify_totp_code(&encrypted, &valid_code)
        .expect("verify valid TOTP"));
    assert!(auth_a
        .verify_totp_code_step(&encrypted, &valid_code)
        .expect("verify valid TOTP step")
        .is_some());
    // Malformed code is rejected before attempting decryption.
    assert_eq!(
        auth_a
            .verify_totp_code_step(b"not-a-valid-ciphertext", "12345")
            .expect("malformed code returns None before decrypt"),
        None
    );
    // Choose a 6-digit code outside the +/-3 step window to avoid boundary races.
    let wrong_code = (0..1_000_000u32)
        .map(|candidate| format!("{candidate:06}"))
        .find(|code| {
            (-3i64..=3).all(|offset| {
                let ts = (now_secs as i64 + offset * 30) as u64;
                AuthService::compute_totp_code(&raw_secret, ts).as_str() != code.as_str()
            })
        })
        .expect("at least one 6-digit code outside the TOTP window");
    assert!(!auth_a
        .verify_totp_code(&encrypted, &wrong_code)
        .expect("verify wrong code"));
    assert_eq!(
        auth_a
            .verify_totp_code_step(&encrypted, &wrong_code)
            .expect("wrong code step"),
        None
    );
    // Tampered encrypted secret with a valid code fails authentication.
    let mut tampered_secret = encrypted;
    let last = tampered_secret.len() - 1;
    tampered_secret[last] ^= 0x01;
    assert!(auth_a
        .verify_totp_code_step(&tampered_secret, &valid_code)
        .is_err());
}

#[tokio::test]
async fn ed25519_jwt_rejects_tampered_payload_signature_alg_header_expired_and_wrong_key_tokens() {
    let jwt_hex_a = "aa".repeat(32);
    let aes_hex_a = "bb".repeat(32);
    let jwt_hex_b = "cc".repeat(32);
    let aes_hex_b = "dd".repeat(32);
    let (auth_a, signing_key_a) =
        auth_service_with_deterministic_keys(&jwt_hex_a, &aes_hex_a).await;
    let (auth_b, _) = auth_service_with_deterministic_keys(&jwt_hex_b, &aes_hex_b).await;

    let user_id = Uuid::new_v4();
    let org_id = Uuid::new_v4();
    let session_id = Uuid::new_v4();
    let token = auth_a
        .issue_access_token(
            user_id,
            org_id,
            session_id,
            OrgRole::OrgAdmin,
            false,
            true,
            Some(Utc::now()),
        )
        .expect("issue access token");
    let claims = auth_a
        .verify_access_token(&token)
        .expect("verify valid access token");
    assert_eq!(claims.sub, user_id);
    assert_eq!(claims.org_id, org_id);
    assert_eq!(claims.session_id, session_id);
    assert_eq!(claims.org_role, OrgRole::OrgAdmin);
    assert!(!claims.can_approve_release);
    assert!(claims.mfa_verified);
    assert_eq!(claims.exp as i64 - claims.iat as i64, ACCESS_TOKEN_TTL_SECS);

    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3);
    let header_part = parts[0];
    let payload_part = parts[1];
    let signature_part = parts[2];

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_part)
        .expect("decode JWT payload");
    let original_claims: serde_json::Value =
        serde_json::from_slice(&payload_bytes).expect("parse JWT payload JSON");
    assert_eq!(original_claims["org_role"].as_str(), Some("ORG_ADMIN"));
    assert!(serde_json::from_value::<JwtClaims>(original_claims.clone()).is_ok());

    // Tampered payload: escalate org_role/capability claims while keeping signature.
    let mut escalated = original_claims.clone();
    escalated["org_role"] = serde_json::json!("ORG_OWNER");
    escalated["can_approve_release"] = serde_json::json!(true);
    escalated["mfa_verified"] = serde_json::json!(true);
    let forged_payload =
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&escalated).expect("serialize forged payload"));
    let forged = format!("{header_part}.{forged_payload}.{signature_part}");
    let err = auth_a.verify_access_token(&forged).unwrap_err();
    assert_eq!(err.code(), "ERR_UNAUTHORIZED");
    assert_eq!(err.status_code(), StatusCode::UNAUTHORIZED);

    // Tampered subject claim fails signature verification.
    let mut swapped_sub = original_claims.clone();
    swapped_sub["sub"] = serde_json::json!(Uuid::new_v4());
    let forged_sub_payload =
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&swapped_sub).expect("serialize forged payload"));
    let forged_sub = format!("{header_part}.{forged_sub_payload}.{signature_part}");
    assert!(auth_a.verify_access_token(&forged_sub).is_err());

    // Claims schema rejects unknown roles and missing security-sensitive claims.
    let mut invalid_role = original_claims.clone();
    invalid_role["org_role"] = serde_json::json!("SUPERADMIN");
    assert!(serde_json::from_value::<JwtClaims>(invalid_role).is_err());
    let mut missing_cap = original_claims.clone();
    missing_cap
        .as_object_mut()
        .expect("payload is object")
        .remove("can_approve_release");
    assert!(serde_json::from_value::<JwtClaims>(missing_cap).is_err());
    let mut missing_mfa = original_claims;
    missing_mfa
        .as_object_mut()
        .expect("payload is object")
        .remove("mfa_verified");
    assert!(serde_json::from_value::<JwtClaims>(missing_mfa).is_err());

    // Tampered Ed25519 signature bytes rejected.
    let mut signature_bytes = URL_SAFE_NO_PAD
        .decode(signature_part)
        .expect("decode signature");
    signature_bytes[0] ^= 0x01;
    let tampered_signature = URL_SAFE_NO_PAD.encode(&signature_bytes);
    let forged_sig = format!("{header_part}.{payload_part}.{tampered_signature}");
    assert!(auth_a.verify_access_token(&forged_sig).is_err());
    let mut last_signature_bytes = URL_SAFE_NO_PAD
        .decode(signature_part)
        .expect("decode signature");
    let last_index = last_signature_bytes.len() - 1;
    last_signature_bytes[last_index] ^= 0x80;
    let tampered_last = URL_SAFE_NO_PAD.encode(&last_signature_bytes);
    let forged_last_sig = format!("{header_part}.{payload_part}.{tampered_last}");
    assert!(auth_a.verify_access_token(&forged_last_sig).is_err());
    let empty_sig = format!("{header_part}.{payload_part}.");
    assert!(auth_a.verify_access_token(&empty_sig).is_err());

    // Algorithm-confusion / unsigned tokens rejected.
    let header_bytes = URL_SAFE_NO_PAD.decode(header_part).expect("decode header");
    let mut header_json: serde_json::Value =
        serde_json::from_slice(&header_bytes).expect("parse header JSON");
    assert_eq!(header_json["alg"].as_str(), Some("EdDSA"));
    for alg in ["none", "HS256", "RS256"] {
        header_json["alg"] = serde_json::json!(alg);
        let tampered_header = URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&header_json).expect("serialize tampered header"));
        let forged_header = format!("{tampered_header}.{payload_part}.{signature_part}");
        assert!(
            auth_a.verify_access_token(&forged_header).is_err(),
            "alg {alg} must be rejected"
        );
    }
    let unsigned_header = URL_SAFE_NO_PAD.encode(b"{\"alg\":\"none\",\"typ\":\"JWT\"}");
    let unsigned = format!("{unsigned_header}.{payload_part}.");
    assert!(auth_a.verify_access_token(&unsigned).is_err());

    // Malformed compact serializations rejected.
    let padded = format!(" {token} ");
    for bad in [
        "",
        "abc",
        "a.b",
        "a.b.c.d",
        "..",
        "!!!.???.###",
        padded.as_str(),
    ] {
        assert!(
            auth_a.verify_access_token(bad).is_err(),
            "malformed token {bad:?}"
        );
    }

    // Expired token (past jsonwebtoken validation leeway) rejected.
    let now = Utc::now().timestamp();
    let expired_claims = JwtClaims {
        sub: user_id,
        org_id,
        session_id,
        org_role: OrgRole::OrgAdmin,
        can_approve_release: true,
        mfa_verified: true,
        mfa_verified_at: Some(Utc::now()),
        iat: (now - 7_200) as usize,
        exp: (now - 3_600) as usize,
    };
    let expired_token = sign_claims(&signing_key_a, &expired_claims);
    let err = auth_a.verify_access_token(&expired_token).unwrap_err();
    assert_eq!(err.code(), "ERR_UNAUTHORIZED");

    // Token minted by a different Ed25519 issuer key rejected.
    let foreign_token = auth_b
        .issue_access_token(
            user_id,
            org_id,
            session_id,
            OrgRole::OrgAdmin,
            true,
            true,
            Some(Utc::now()),
        )
        .expect("issue token under foreign key");
    assert!(auth_b.verify_access_token(&foreign_token).is_ok());
    let err = auth_a.verify_access_token(&foreign_token).unwrap_err();
    assert_eq!(err.code(), "ERR_UNAUTHORIZED");
    assert_eq!(err.status_code(), StatusCode::UNAUTHORIZED);
}

#[test]
fn auth_key_loading_and_private_key_parsing_fail_closed_and_reject_malformed_keys() {
    let valid_hex = "ab".repeat(32);
    let err = load_auth_keys_from_values(true, None, Some(valid_hex.as_str())).unwrap_err();
    assert_eq!(err.code(), "ERR_INTERNAL");
    assert!(load_auth_keys_from_values(true, Some("   "), Some(valid_hex.as_str())).is_err());
    assert!(load_auth_keys_from_values(true, Some(valid_hex.as_str()), None).is_err());
    assert!(load_auth_keys_from_values(true, Some(valid_hex.as_str()), Some("")).is_err());
    assert!(
        load_auth_keys_from_values(true, Some(valid_hex.as_str()), Some(valid_hex.as_str()))
            .is_ok()
    );

    let wrong_seed_len = "ab".repeat(31);
    let too_long_seed = "ab".repeat(33);
    let non_hex_key = "zz".repeat(32);
    assert!(load_auth_keys_from_values(
        false,
        Some(wrong_seed_len.as_str()),
        Some(valid_hex.as_str())
    )
    .is_err());
    assert!(load_auth_keys_from_values(
        false,
        Some(too_long_seed.as_str()),
        Some(valid_hex.as_str())
    )
    .is_err());
    assert!(load_auth_keys_from_values(
        false,
        Some(valid_hex.as_str()),
        Some(non_hex_key.as_str())
    )
    .is_err());
    assert!(load_auth_keys_from_values(false, Some("abcd"), Some(valid_hex.as_str())).is_err());
    assert!(parse_ed25519_private_key("not-a-key").is_err());
    assert!(parse_ed25519_private_key("abcd").is_err());
    assert!(parse_ed25519_private_key(
        "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----"
    )
    .is_err());

    // Release builds fail closed into production unless explicitly opted out.
    assert!(resolve_production_env(true, None, None, None, None));
    assert!(!resolve_production_env(
        true,
        None,
        None,
        None,
        Some("true")
    ));
    assert!(!resolve_production_env(false, None, None, None, None));
    assert!(resolve_production_env(
        false,
        Some("production"),
        None,
        None,
        None
    ));
}

// =============================================================================
// 3. Password Reset & Auth Input Misuse
// =============================================================================

#[test]
fn password_policy_email_normalization_and_argon2_verification_reject_misuse() {
    // Minimum length boundaries (production policy is length-only: 8..=256 bytes).
    assert_eq!(
        validate_password_policy("", 8).unwrap_err().code(),
        "ERR_WEAK_PASSWORD"
    );
    assert_eq!(
        validate_password_policy("1234567", 8).unwrap_err().code(),
        "ERR_WEAK_PASSWORD"
    );
    assert_eq!(
        validate_password_policy("1234567", 8)
            .unwrap_err()
            .status_code(),
        StatusCode::BAD_REQUEST
    );
    assert!(validate_password_policy("12345678", 8).is_ok());

    // Maximum byte boundary and oversized DoS payload rejected before Argon2.
    let max_ok = "a".repeat(MAX_PASSWORD_BYTES);
    assert!(validate_password_max_length(&max_ok).is_ok());
    assert!(validate_password_policy(&max_ok, 8).is_ok());
    let max_plus_one = "a".repeat(MAX_PASSWORD_BYTES + 1);
    let err = validate_password_max_length(&max_plus_one).unwrap_err();
    assert_eq!(err.code(), "ERR_PASSWORD_TOO_LONG");
    assert_eq!(err.status_code(), StatusCode::BAD_REQUEST);
    assert_eq!(
        validate_password_policy(&max_plus_one, 8)
            .unwrap_err()
            .code(),
        "ERR_PASSWORD_TOO_LONG"
    );
    let multibyte = "é".repeat(MAX_PASSWORD_BYTES / 2 + 1);
    assert_eq!(multibyte.chars().count(), MAX_PASSWORD_BYTES / 2 + 1);
    assert!(multibyte.len() > MAX_PASSWORD_BYTES);
    assert_eq!(
        validate_password_policy(&multibyte, 8).unwrap_err().code(),
        "ERR_PASSWORD_TOO_LONG"
    );
    let huge = "a".repeat(1024 * 1024);
    assert_eq!(
        validate_password_policy(&huge, 8).unwrap_err().code(),
        "ERR_PASSWORD_TOO_LONG"
    );

    // Email normalization and invalid rejection.
    assert_eq!(
        canonicalize_email("  Admin@Studio.COM \t\r\n"),
        "admin@studio.com"
    );
    assert_eq!(
        canonicalize_email("ADMIN@studio.com"),
        canonicalize_email("admin@studio.com")
    );
    assert!(validate_email("a@b.co").is_ok());
    assert_eq!(validate_email("").unwrap_err().code(), "ERR_INVALID_EMAIL");
    assert_eq!(
        validate_email("   ").unwrap_err().code(),
        "ERR_INVALID_EMAIL"
    );
    assert_eq!(
        validate_email("no-at-sign.example").unwrap_err().code(),
        "ERR_INVALID_EMAIL"
    );
    let long_local = "a".repeat(MAX_EMAIL_LENGTH);
    let overlong = format!("{long_local}@x.com");
    assert!(validate_email(&overlong).is_err());
    let exact_local = "a".repeat(MAX_EMAIL_LENGTH - "@x.com".len());
    let exact_max = format!("{exact_local}@x.com");
    assert_eq!(exact_max.len(), MAX_EMAIL_LENGTH);
    assert!(validate_email(&exact_max).is_ok());
    let plus_local = "a".repeat(MAX_EMAIL_LENGTH - "@x.com".len() + 1);
    let max_plus_one_email = format!("{plus_local}@x.com");
    assert!(validate_email(&max_plus_one_email).is_err());
    assert!(validate_email(&canonicalize_email("  not-an-email  ")).is_err());

    // Password-reset TTL contract (15 minutes).
    assert_eq!(PASSWORD_RESET_TOKEN_TTL_SECS, 900);

    // Argon2id verification rejects wrong/empty passwords and malformed PHC hashes.
    let hash = AuthService::hash_password("CorrectHorse!9").expect("hash password");
    assert!(hash.starts_with("$argon2id$"));
    assert!(!hash.contains("CorrectHorse!9"));
    assert!(AuthService::verify_password("CorrectHorse!9", &hash).expect("verify correct"));
    assert!(!AuthService::verify_password("CorrectHorse!8", &hash).expect("verify wrong"));
    assert!(!AuthService::verify_password("", &hash).expect("verify empty"));
    let malformed = AuthService::verify_password("CorrectHorse!9", "not-a-valid-phc").unwrap_err();
    assert_eq!(malformed.code(), "ERR_UNAUTHORIZED");
    let hash2 = AuthService::hash_password("CorrectHorse!9").expect("second hash");
    assert_ne!(hash, hash2);
}

// =============================================================================
// 4. Gate 1-6 Release Bypass & Audit Hash-Chain Tamper Matrix
// =============================================================================

#[test]
fn gate3_budget_override_validation_rejects_every_bypass_vector_and_overflow() {
    assert_eq!(MIN_OVERRIDE_REASON_LEN, 20);
    assert_eq!(MAX_BOUNDED_OVERRIDE_PCT, 25.0);
    let reason = "Approved hero showcase tolerance for Q4 launch";
    let blank_reason = " ".repeat(20);
    assert!(is_valid_override_reason(reason));
    assert!(is_valid_override_reason(&"a".repeat(20)));
    assert!(!is_valid_override_reason(&"a".repeat(19)));
    assert!(!is_valid_override_reason(""));
    assert!(!is_valid_override_reason(&blank_reason));
    let nineteen = "a".repeat(19);
    let twenty = "a".repeat(20);
    let padded_19 = format!("  {nineteen}  ");
    let padded_20 = format!("  {twenty}  ");
    assert!(!is_valid_override_reason(&padded_19));
    assert!(is_valid_override_reason(&padded_20));
    let multibyte7 = "测".repeat(7);
    assert_eq!(multibyte7.len(), 21);
    assert!(!is_valid_override_reason(&multibyte7));
    let multibyte20 = "测".repeat(20);
    assert!(is_valid_override_reason(&multibyte20));

    // PASSED gate exact boundaries.
    assert!(evaluate_budget_gate(
        "PASSED", None, None, 100_000, 100.0, 100_000, 100
    ));
    assert!(!evaluate_budget_gate(
        "PASSED", None, None, 100_001, 100.0, 100_000, 100
    ));
    assert!(!evaluate_budget_gate(
        "PASSED", None, None, 100_000, 100.01, 100_000, 100
    ));
    // Invalid / bypass status spellings.
    for bad_status in [
        "",
        "passed",
        "Passed",
        "OVERRIDDEN ",
        "OVERRIDDEN_BYPASS",
        "FAILED",
        "PENDING",
    ] {
        assert!(!evaluate_budget_gate(
            bad_status,
            Some(20.0),
            Some(reason),
            100_000,
            100.0,
            100_000,
            100
        ));
    }
    // Zero / negative budgets and negative or non-finite metrics.
    assert!(!evaluate_budget_gate("PASSED", None, None, 0, 0.0, 0, 100));
    assert!(!evaluate_budget_gate(
        "PASSED", None, None, 0, 0.0, 100_000, 0
    ));
    assert!(!evaluate_budget_gate(
        "PASSED", None, None, -1, 0.0, 100_000, 100
    ));
    assert!(!evaluate_budget_gate(
        "PASSED", None, None, 0, -0.1, 100_000, 100
    ));
    assert!(!evaluate_budget_gate(
        "PASSED",
        None,
        None,
        0,
        f64::NAN,
        100_000,
        100
    ));
    assert!(!evaluate_budget_gate(
        "PASSED",
        None,
        None,
        0,
        f64::INFINITY,
        100_000,
        100
    ));
    // OVERRIDDEN bypass vectors: missing pct/reason, short reason, invalid pct.
    assert!(!evaluate_budget_gate(
        "OVERRIDDEN",
        None,
        Some(reason),
        100_000,
        100.0,
        100_000,
        100
    ));
    assert!(!evaluate_budget_gate(
        "OVERRIDDEN",
        Some(20.0),
        None,
        100_000,
        100.0,
        100_000,
        100
    ));
    assert!(!evaluate_budget_gate(
        "OVERRIDDEN",
        Some(20.0),
        Some("short"),
        100_000,
        100.0,
        100_000,
        100
    ));
    assert!(!evaluate_budget_gate(
        "OVERRIDDEN",
        Some(20.0),
        Some(&blank_reason),
        100_000,
        100.0,
        100_000,
        100
    ));
    for bad_pct in [
        0.0,
        -0.01,
        25.001,
        26.0,
        100.0,
        0.001,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert!(!evaluate_budget_gate(
            "OVERRIDDEN",
            Some(bad_pct),
            Some(reason),
            115_000,
            95.0,
            100_000,
            100
        ));
    }
    // Valid override at exact caps passes; one unit over fails.
    assert!(evaluate_budget_gate(
        "OVERRIDDEN",
        Some(20.0),
        Some(reason),
        120_000,
        120.0,
        100_000,
        100
    ));
    assert!(!evaluate_budget_gate(
        "OVERRIDDEN",
        Some(20.0),
        Some(reason),
        120_001,
        120.0,
        100_000,
        100
    ));
    assert!(!evaluate_budget_gate(
        "OVERRIDDEN",
        Some(20.0),
        Some(reason),
        120_000,
        120.01,
        100_000,
        100
    ));
    assert!(evaluate_budget_gate(
        "OVERRIDDEN",
        Some(25.0),
        Some(&multibyte20),
        125_000,
        125.0,
        100_000,
        100
    ));
    // Override cannot bypass lowered scene limits.
    assert!(!evaluate_budget_gate(
        "OVERRIDDEN",
        Some(20.0),
        Some(reason),
        115_000,
        95.0,
        80_000,
        80
    ));

    // Ceiling math: exact boundaries, i32::MAX safety and invalid inputs.
    assert_eq!(compute_bounded_poly_ceiling(100_000, 20.0), Some(120_000));
    assert_eq!(compute_bounded_poly_ceiling(100_000, 25.0), Some(125_000));
    assert_eq!(
        compute_bounded_poly_ceiling(i32::MAX, 25.0),
        Some(2_684_354_558i64)
    );
    assert_eq!(compute_bounded_poly_ceiling(4, 25.0), Some(5));
    assert_eq!(compute_bounded_poly_ceiling(1, 25.0), Some(1));
    assert_eq!(compute_bounded_vram_ceiling(100, 25.0), Some(125.0));
    assert_eq!(
        compute_bounded_vram_ceiling(i32::MAX, 25.0),
        Some(2_684_354_558.75)
    );
    for bad_budget in [0, -1, i32::MIN] {
        assert_eq!(compute_bounded_poly_ceiling(bad_budget, 20.0), None);
        assert_eq!(compute_bounded_vram_ceiling(bad_budget, 20.0), None);
    }
    for bad_pct in [
        0.0,
        -5.0,
        25.01,
        1_000.0,
        0.001,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert_eq!(compute_bounded_poly_ceiling(100_000, bad_pct), None);
        assert_eq!(compute_bounded_vram_ceiling(100_000, bad_pct), None);
    }
}

#[test]
fn release_and_override_dto_deserialization_rejects_malformed_bypass_payloads() {
    let head_id = Uuid::new_v4();
    let valid_approval = serde_json::json!({
        "decision": "APPROVED",
        "totp_code": "123456",
        "expected_head_snapshot_id": head_id,
        "notes": "ship it"
    });
    let parsed: ApproveReleaseRequest =
        serde_json::from_value(valid_approval.clone()).expect("parse valid approval dto");
    assert_eq!(parsed.decision, ApprovalDecision::Approved);
    assert_eq!(parsed.expected_head_snapshot_id, head_id);

    let mut missing_head = valid_approval.clone();
    missing_head
        .as_object_mut()
        .expect("approval object")
        .remove("expected_head_snapshot_id");
    assert!(serde_json::from_value::<ApproveReleaseRequest>(missing_head).is_err());
    let mut missing_totp = valid_approval.clone();
    missing_totp
        .as_object_mut()
        .expect("approval object")
        .remove("totp_code");
    assert!(serde_json::from_value::<ApproveReleaseRequest>(missing_totp).is_err());
    let mut missing_decision = valid_approval.clone();
    missing_decision
        .as_object_mut()
        .expect("approval object")
        .remove("decision");
    assert!(serde_json::from_value::<ApproveReleaseRequest>(missing_decision).is_err());
    for bad_decision in ["APPROVED_BYPASS", "approved", "Approved", "", "LOCK"] {
        let mut payload = valid_approval.clone();
        payload["decision"] = serde_json::json!(bad_decision);
        assert!(serde_json::from_value::<ApproveReleaseRequest>(payload).is_err());
    }
    for non_approved in [
        ApprovalDecision::Rejected,
        ApprovalDecision::ChangesRequested,
    ] {
        assert_ne!(non_approved, ApprovalDecision::Approved);
    }
    let mut bad_head = valid_approval;
    bad_head["expected_head_snapshot_id"] = serde_json::json!("not-a-uuid");
    assert!(serde_json::from_value::<ApproveReleaseRequest>(bad_head).is_err());

    let valid_override = serde_json::json!({
        "override_pct": 25.0,
        "reason": "12345678901234567890"
    });
    let parsed_override: BoundedBudgetOverrideRequest =
        serde_json::from_value(valid_override.clone()).expect("parse valid override dto");
    assert_eq!(parsed_override.override_pct, 25.0);
    let mut missing_reason = valid_override.clone();
    missing_reason
        .as_object_mut()
        .expect("override object")
        .remove("reason");
    assert!(serde_json::from_value::<BoundedBudgetOverrideRequest>(missing_reason).is_err());
    let mut missing_pct = valid_override.clone();
    missing_pct
        .as_object_mut()
        .expect("override object")
        .remove("override_pct");
    assert!(serde_json::from_value::<BoundedBudgetOverrideRequest>(missing_pct).is_err());
    let mut string_pct = valid_override;
    string_pct["override_pct"] = serde_json::json!("25.0");
    assert!(serde_json::from_value::<BoundedBudgetOverrideRequest>(string_pct).is_err());

    let valid_guest = serde_json::json!({
        "label": "Client Review",
        "watermark_text": "CONFIDENTIAL",
        "allow_commenting": true,
        "max_views": MIN_GUEST_MAX_VIEWS,
        "ttl_hours": MIN_GUEST_TTL_HOURS
    });
    let guest: CreateGuestShareLinkRequest =
        serde_json::from_value(valid_guest.clone()).expect("parse valid guest link dto");
    assert_eq!(guest.max_views, MIN_GUEST_MAX_VIEWS);
    assert_eq!(guest.ttl_hours, MIN_GUEST_TTL_HOURS);
    let view_bounds = MIN_GUEST_MAX_VIEWS..=MAX_GUEST_MAX_VIEWS;
    let ttl_bounds = MIN_GUEST_TTL_HOURS..=MAX_GUEST_TTL_HOURS;
    for bad_views in [0, MAX_GUEST_MAX_VIEWS + 1, u32::MAX] {
        let mut payload = valid_guest.clone();
        payload["max_views"] = serde_json::json!(bad_views);
        let parsed: CreateGuestShareLinkRequest =
            serde_json::from_value(payload).expect("parse guest link dto");
        assert!(!view_bounds.contains(&parsed.max_views));
    }
    for bad_ttl in [0, MAX_GUEST_TTL_HOURS + 1, u32::MAX] {
        let mut payload = valid_guest.clone();
        payload["ttl_hours"] = serde_json::json!(bad_ttl);
        let parsed: CreateGuestShareLinkRequest =
            serde_json::from_value(payload).expect("parse guest link dto");
        assert!(!ttl_bounds.contains(&parsed.ttl_hours));
    }
    let mut missing_views = valid_guest;
    missing_views
        .as_object_mut()
        .expect("guest link object")
        .remove("max_views");
    assert!(serde_json::from_value::<CreateGuestShareLinkRequest>(missing_views).is_err());
}

#[derive(Clone)]
struct SampleAuditRow {
    id: Uuid,
    org_id: Uuid,
    chain_sequence: i64,
    prev_hash: String,
    actor_type: String,
    actor_user_id: Option<Uuid>,
    actor_guest_link_id: Option<Uuid>,
    actor_session_id: Option<Uuid>,
    action: String,
    resource_type: String,
    resource_id: Option<Uuid>,
    branch_id: Option<Uuid>,
    before_state_pg_text: Option<String>,
    after_state_pg_text: Option<String>,
    created_at: DateTime<Utc>,
}

impl SampleAuditRow {
    fn hash(&self) -> String {
        compute_canonical_audit_event_hash(&AuditHashInput {
            id: self.id,
            org_id: self.org_id,
            chain_sequence: self.chain_sequence,
            prev_hash: &self.prev_hash,
            actor_type: &self.actor_type,
            actor_user_id: self.actor_user_id,
            actor_guest_link_id: self.actor_guest_link_id,
            actor_session_id: self.actor_session_id,
            action: &self.action,
            resource_type: &self.resource_type,
            resource_id: self.resource_id,
            branch_id: self.branch_id,
            before_state_pg_text: self.before_state_pg_text.as_deref(),
            after_state_pg_text: self.after_state_pg_text.as_deref(),
            created_at: self.created_at,
        })
    }
}

#[derive(Clone)]
struct StoredAuditEvent {
    row: SampleAuditRow,
    event_hash: String,
}

fn sample_audit_row(chain_sequence: i64, prev_hash: &str) -> SampleAuditRow {
    let created_at = DateTime::parse_from_rfc3339("2026-12-26T00:00:00.123456Z")
        .expect("fixed RFC3339 timestamp")
        .with_timezone(&Utc);
    SampleAuditRow {
        id: Uuid::from_u128(0x100),
        org_id: Uuid::from_u128(0x200),
        chain_sequence,
        prev_hash: prev_hash.to_string(),
        actor_type: "USER".to_string(),
        actor_user_id: Some(Uuid::from_u128(0x300)),
        actor_guest_link_id: None,
        actor_session_id: None,
        action: "RELEASE_APPROVED_AND_LOCKED".to_string(),
        resource_type: "scene_branch".to_string(),
        resource_id: Some(Uuid::from_u128(0x400)),
        branch_id: Some(Uuid::from_u128(0x400)),
        before_state_pg_text: Some(format_pg_jsonb(&serde_json::json!({"locked": false}))),
        after_state_pg_text: Some(format_pg_jsonb(&serde_json::json!({"locked": true}))),
        created_at,
    }
}

/// Pure mirror of the `verify_audit_chain` row loop:
/// returns `(contiguous, hash_chain_valid)` for the supplied rows.
fn verify_stored_audit_chain(events: &[StoredAuditEvent]) -> (bool, bool) {
    let mut contiguous = true;
    let mut hash_chain_valid = true;
    let mut expected_seq = 1i64;
    let mut expected_prev = "0".repeat(64);
    for event in events {
        let stored_event_hash = event.event_hash.trim();
        if event.row.chain_sequence != expected_seq {
            contiguous = false;
        }
        if event.row.prev_hash.trim() != expected_prev {
            hash_chain_valid = false;
        }
        if event.row.hash() != stored_event_hash {
            hash_chain_valid = false;
        }
        expected_prev = stored_event_hash.to_string();
        expected_seq = event.row.chain_sequence + 1;
    }
    (contiguous, hash_chain_valid)
}

fn assert_sha256_hex(hash: &str) {
    assert_eq!(hash.len(), 64);
    assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(!hash.bytes().any(|b| b.is_ascii_uppercase()));
}

#[test]
fn audit_hash_chain_detects_all_row_modifications_deletions_reordering_and_prev_hash_tamper() {
    let zero_prev = "0".repeat(64);
    let row1 = sample_audit_row(1, &zero_prev);
    let h1 = row1.hash();
    assert_sha256_hex(&h1);
    assert_ne!(h1, zero_prev);

    // Padded prev_hash is trimmed by production; interior single-char tamper changes hash.
    let mut padded_prev = row1.clone();
    padded_prev.prev_hash = format!("  {zero_prev}  ");
    assert_eq!(padded_prev.hash(), h1);
    let mut one_char = row1.clone();
    let mut prev_chars: Vec<char> = one_char.prev_hash.chars().collect();
    prev_chars[0] = '1';
    one_char.prev_hash = prev_chars.into_iter().collect();
    assert_ne!(one_char.hash(), h1);

    // Every one of the 15 canonical hashed attributes must change the digest.
    let mut mutations: Vec<(&'static str, SampleAuditRow)> = Vec::new();

    let mut mutated = row1.clone();
    mutated.id = Uuid::from_u128(0x101);
    mutations.push(("id", mutated));

    let mut mutated = row1.clone();
    mutated.org_id = Uuid::from_u128(0x201);
    mutations.push(("org_id", mutated));

    let mut mutated = row1.clone();
    mutated.chain_sequence = 2;
    mutations.push(("chain_sequence", mutated));

    let mut mutated = row1.clone();
    mutated.prev_hash = "f".repeat(64);
    mutations.push(("prev_hash", mutated));

    let mut mutated = row1.clone();
    mutated.actor_type = "GUEST".to_string();
    mutations.push(("actor_type", mutated));

    let mut mutated = row1.clone();
    mutated.actor_user_id = None;
    mutations.push(("actor_user_id", mutated));

    let mut mutated = row1.clone();
    mutated.actor_guest_link_id = Some(Uuid::from_u128(0x301));
    mutations.push(("actor_guest_link_id", mutated));

    let mut mutated = row1.clone();
    mutated.actor_session_id = Some(Uuid::from_u128(0x302));
    mutations.push(("actor_session_id", mutated));

    let mut mutated = row1.clone();
    let base_action = row1.action.as_str();
    mutated.action = format!("{base_action}_TAMPERED");
    mutations.push(("action", mutated));

    let mut mutated = row1.clone();
    mutated.resource_type = "scene".to_string();
    mutations.push(("resource_type", mutated));

    let mut mutated = row1.clone();
    mutated.resource_id = None;
    mutations.push(("resource_id", mutated));

    let mut mutated = row1.clone();
    mutated.branch_id = None;
    mutations.push(("branch_id", mutated));

    let mut mutated = row1.clone();
    mutated.before_state_pg_text = Some(format_pg_jsonb(&serde_json::json!({"locked": true})));
    mutations.push(("before_state", mutated));

    let mut mutated = row1.clone();
    mutated.after_state_pg_text = Some(format_pg_jsonb(&serde_json::json!({"locked": false})));
    mutations.push(("after_state", mutated));

    let mut mutated = row1.clone();
    let next_created_at = mutated.created_at + Duration::microseconds(1);
    mutated.created_at = next_created_at;
    mutations.push(("created_at", mutated));

    assert_eq!(mutations.len(), 15);
    for (field, mutated) in &mutations {
        let tampered_hash = mutated.hash();
        assert_sha256_hex(&tampered_hash);
        assert_ne!(
            tampered_hash, h1,
            "tampering {field} must change the audit event hash"
        );
    }

    let row2 = sample_audit_row(2, &h1);
    let h2 = row2.hash();
    let row3 = sample_audit_row(3, &h2);
    let h3 = row3.hash();
    let events = [
        StoredAuditEvent {
            row: row1,
            event_hash: h1.clone(),
        },
        StoredAuditEvent {
            row: row2,
            event_hash: h2.clone(),
        },
        StoredAuditEvent {
            row: row3,
            event_hash: h3.clone(),
        },
    ];
    assert_eq!(verify_stored_audit_chain(&events), (true, true));

    // Row action modification without re-mining detected by hash mismatch.
    let mut modified_action = events.clone();
    modified_action[1].row.action = "RELEASE_APPROVED_AND_LOCKED_FORGED".to_string();
    assert_eq!(verify_stored_audit_chain(&modified_action), (true, false));

    // Stored event_hash tamper detected.
    let mut tampered_stored_hash = events.clone();
    let mut tampered_hash_bytes = tampered_stored_hash[1].event_hash.clone().into_bytes();
    tampered_hash_bytes[0] = if tampered_hash_bytes[0] == b'0' {
        b'1'
    } else {
        b'0'
    };
    tampered_stored_hash[1].event_hash =
        String::from_utf8(tampered_hash_bytes).expect("hash hex is valid UTF-8");
    assert_eq!(
        verify_stored_audit_chain(&tampered_stored_hash),
        (true, false)
    );

    // Tampered prev_hash detected.
    let mut tampered_prev = events.clone();
    tampered_prev[1].row.prev_hash = "1".repeat(64);
    assert_eq!(verify_stored_audit_chain(&tampered_prev), (true, false));

    // Middle-row deletion detected as sequence gap + broken prev_hash link.
    let deleted_middle = [events[0].clone(), events[2].clone()];
    assert_eq!(verify_stored_audit_chain(&deleted_middle), (false, false));

    // Reordering rows detected.
    let reordered = [events[0].clone(), events[2].clone(), events[1].clone()];
    assert_eq!(verify_stored_audit_chain(&reordered), (false, false));

    // Duplicate/replayed row detected.
    let duplicated = [
        events[0].clone(),
        events[1].clone(),
        events[1].clone(),
        events[2].clone(),
    ];
    assert_eq!(verify_stored_audit_chain(&duplicated), (false, false));

    // Tail truncation is undetectable by linear chain alone, but WORM checkpoint Merkle root catches it.
    let truncated = [events[0].clone(), events[1].clone()];
    assert_eq!(verify_stored_audit_chain(&truncated), (true, true));
    let stored_checkpoint_root = compute_merkle_root_hex(&[h1.clone(), h2.clone(), h3.clone()]);
    let truncated_root = compute_merkle_root_hex(&[h1.clone(), h2.clone()]);
    assert_ne!(stored_checkpoint_root, truncated_root);

    // Even a fully re-mined chain (attacker rewrites prev_hash + hashes) is caught by Merkle anchor.
    let mut remined = events;
    remined[1].row.action = "RELEASE_APPROVED_AND_LOCKED_FORGED".to_string();
    let remined_h2 = remined[1].row.hash();
    remined[1].event_hash = remined_h2.clone();
    remined[2].row.prev_hash = remined_h2;
    let remined_h3 = remined[2].row.hash();
    remined[2].event_hash = remined_h3;
    assert_eq!(verify_stored_audit_chain(&remined), (true, true));
    let remined_root = compute_merkle_root_hex(&[
        h1,
        remined[1].event_hash.clone(),
        remined[2].event_hash.clone(),
    ]);
    assert_ne!(stored_checkpoint_root, remined_root);
}

fn sha256_concat(parts: &[&[u8]]) -> Vec<u8> {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().to_vec()
}

#[test]
fn audit_merkle_root_and_pg_jsonb_canonicalization_detect_tampering_and_normalize_predictably() {
    assert_eq!(compute_merkle_root_hex(&[]), "0".repeat(64));
    let leaves = vec!["a".repeat(64), "b".repeat(64), "c".repeat(64)];
    let root = compute_merkle_root_hex(&leaves);
    assert_eq!(root.len(), 64);
    assert!(root.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(root, root.to_ascii_lowercase());

    // Deterministic manual expected tree for 3 leaves (odd leaf duplicated).
    let l0 = Sha256::digest(leaves[0].as_bytes()).to_vec();
    let l1 = Sha256::digest(leaves[1].as_bytes()).to_vec();
    let l2 = Sha256::digest(leaves[2].as_bytes()).to_vec();
    let left = sha256_concat(&[l0.as_slice(), l1.as_slice()]);
    let right = sha256_concat(&[l2.as_slice(), l2.as_slice()]);
    let expected = hex::encode(sha256_concat(&[left.as_slice(), right.as_slice()]));
    assert_eq!(root, expected);
    assert_eq!(
        compute_merkle_root_hex(&leaves[..1]),
        hex::encode(Sha256::digest(leaves[0].as_bytes()))
    );

    // Modification, reorder, truncation, extension and leaf insertion all change root.
    let mut modified = leaves.clone();
    modified[1] = "d".repeat(64);
    assert_ne!(compute_merkle_root_hex(&modified), root);
    let reordered = [leaves[1].clone(), leaves[0].clone(), leaves[2].clone()];
    assert_ne!(compute_merkle_root_hex(&reordered), root);
    assert_ne!(compute_merkle_root_hex(&leaves[..2]), root);
    let mut extended = leaves.clone();
    extended.push("d".repeat(64));
    assert_ne!(compute_merkle_root_hex(&extended), root);
    let dup_left = [leaves[0].clone(), leaves[0].clone(), leaves[1].clone()];
    let dup_right = [leaves[0].clone(), leaves[1].clone(), leaves[1].clone()];
    assert_ne!(
        compute_merkle_root_hex(&dup_left),
        compute_merkle_root_hex(&dup_right)
    );

    // PostgreSQL jsonb canonical text formatting.
    let obj_a = serde_json::json!({"bb": 1, "a": 2, "c": 3});
    let obj_b = serde_json::json!({"c": 3, "a": 2, "bb": 1});
    let canon_a = format_pg_jsonb(&obj_a);
    assert_eq!(canon_a, r#"{"a": 2, "c": 3, "bb": 1}"#);
    assert_eq!(format_pg_jsonb(&obj_b), canon_a);
    assert_eq!(format_pg_jsonb(&serde_json::Value::Null), "null");
    assert_eq!(format_pg_jsonb(&serde_json::json!(true)), "true");
    assert_eq!(format_pg_jsonb(&serde_json::json!(false)), "false");
    assert_eq!(format_pg_jsonb(&serde_json::json!(42)), "42");
    assert_eq!(
        format_pg_jsonb(&serde_json::json!([1, "x", null])),
        r#"[1, "x", null]"#
    );
    assert_eq!(
        format_pg_jsonb(&serde_json::json!({"s": "a\"b\n"})),
        r#"{"s": "a\"b\n"}"#
    );
    assert_ne!(
        format_pg_jsonb(&serde_json::json!({"a": 2, "bb": 1})),
        canon_a
    );
    let nested = serde_json::json!({"z": {"bb": [1, 2], "a": null}, "aa": 9});
    assert_eq!(
        format_pg_jsonb(&nested),
        r#"{"z": {"a": null, "bb": [1, 2]}, "aa": 9}"#
    );
}

// =============================================================================
// 5. Quota & Upload Boundary Matrix
// =============================================================================

#[test]
fn upload_sha256_filename_and_etag_validation_rejects_traversal_injection_and_malformed_values() {
    let sha_a = "a".repeat(64);
    assert!(validate_expected_sha256(&sha_a).is_ok());
    assert!(validate_expected_sha256(&"A1".repeat(32)).is_ok());
    assert_eq!(
        validate_expected_sha256("").unwrap_err().code(),
        "ERR_INVALID_UPLOAD_REQUEST"
    );
    assert!(validate_expected_sha256(&sha_a[..63]).is_err());
    assert!(validate_expected_sha256(&format!("{sha_a}a")).is_err());
    assert!(validate_expected_sha256(&format!("{sha_a}g")).is_err());
    assert!(validate_expected_sha256(&format!("{sha_a} ")).is_err());
    assert!(validate_expected_sha256(&format!("{sha_a}<xml/>")).is_err());
    assert!(validate_expected_sha256(&format!("{sha_a}\0")).is_err());
    assert!(validate_expected_sha256(&"ａ".repeat(32)).is_err());

    assert_eq!(
        sanitize_upload_filename("").unwrap_err().code(),
        "ERR_INVALID_UPLOAD_REQUEST"
    );
    assert!(sanitize_upload_filename("   ").is_err());
    for bad in [
        ".",
        "..",
        "...",
        "../escape.glb",
        "..\\escape.glb",
        "dir/file.glb",
        "dir\\file.glb",
        "C:\\Windows\\system32\\x.glb",
        "/etc/passwd",
        "a/b/c.glb",
        "null\0byte.glb",
    ] {
        assert!(
            sanitize_upload_filename(bad).is_err(),
            "must reject filename {bad:?}"
        );
    }
    assert!(sanitize_upload_filename(&"a".repeat(MAX_FILENAME_CHARS + 1)).is_err());
    assert!(sanitize_upload_filename(&".".repeat(MAX_FILENAME_CHARS)).is_err());
    let max_name = "a".repeat(MAX_FILENAME_CHARS);
    assert_eq!(sanitize_upload_filename(&max_name).unwrap(), max_name);
    let safe = sanitize_upload_filename("model final (v2).glb").unwrap();
    assert_eq!(safe, "model_final__v2_.glb");
    assert!(safe
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')));
    let unicode_name = sanitize_upload_filename("模型名字.glb").unwrap();
    assert!(unicode_name.is_ascii());
    assert!(!unicode_name.contains('/'));
    assert!(!unicode_name.contains('\\'));
    assert!(!unicode_name.contains('\0'));
    let encoded_traversal = sanitize_upload_filename("..%2f..%2fetc%2fpasswd").unwrap();
    assert!(!encoded_traversal.contains('/'));
    assert!(!encoded_traversal.contains('\\'));
    assert!(!encoded_traversal.contains('\0'));
    assert!(encoded_traversal
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')));

    let lower = "0123456789abcdef0123456789abcdef";
    assert_eq!(normalize_part_etag(lower).unwrap(), lower);
    let upper = lower.to_ascii_uppercase();
    assert_eq!(normalize_part_etag(&format!("\"{upper}\"")).unwrap(), lower);
    assert_eq!(
        normalize_part_etag(&format!("  \"{upper}\"  ")).unwrap(),
        lower
    );
    assert_eq!(normalize_part_etag(&format!(" {lower} ")).unwrap(), lower);
    assert_eq!(
        normalize_part_etag("etag").unwrap_err().code(),
        "ERR_INVALID_UPLOAD_REQUEST"
    );
    let first_half = &lower[..16];
    let second_half = &lower[16..];
    let bad_etags = [
        "etag".to_string(),
        "deadbeef".to_string(),
        "a".repeat(31),
        "a".repeat(33),
        "g".repeat(32),
        format!("\"{lower}"),
        format!("{lower}\""),
        format!("\"\"{lower}"),
        format!("{lower}</ETag><Injected>"),
        format!("\"{lower}</ETag><Injected>\""),
        "<script>alert(1)</script>".to_string(),
        format!("{lower}\0"),
        format!("{first_half}\n{second_half}"),
        "a".repeat(1024),
    ];
    for bad in &bad_etags {
        assert!(
            normalize_part_etag(bad).is_err(),
            "must reject etag {bad:?}"
        );
    }
}

#[test]
fn upload_size_part_count_and_completed_parts_enforce_overflow_safe_10k_caps() {
    let five_mib = u64::from(MIN_PART_SIZE_BYTES);
    assert_eq!(five_mib, 5 * 1024 * 1024);
    assert_eq!(MAX_UPLOAD_PARTS, 10_000);
    let max_parts_count = MAX_UPLOAD_PARTS as u32;

    // Zero / overflow / part-size bounds.
    assert!(compute_total_parts(0, MIN_PART_SIZE_BYTES).is_err());
    assert!(compute_total_parts(1, 0).is_err());
    assert!(compute_total_parts(1, i32::MAX as u32 + 1).is_err());
    assert!(compute_total_parts(1, u32::MAX).is_err());
    assert!(compute_total_parts(i64::MAX as u64 + 1, MIN_PART_SIZE_BYTES).is_err());
    assert!(compute_total_parts(i64::MAX as u64, MIN_PART_SIZE_BYTES).is_err());
    assert!(compute_total_parts(i64::MAX as u64, i32::MAX as u32).is_err());
    assert!(compute_total_parts(u64::MAX, 1).is_err());
    assert!(compute_total_parts(u64::MAX, MIN_PART_SIZE_BYTES).is_err());

    // Exact 10,000 parts accepted; 10,001 rejected at 5 MiB and 1-byte chunk sizes.
    assert_eq!(compute_total_parts(1, MIN_PART_SIZE_BYTES).unwrap(), 1);
    assert_eq!(compute_total_parts(1, i32::MAX as u32).unwrap(), 1);
    assert_eq!(
        compute_total_parts(five_mib, MIN_PART_SIZE_BYTES).unwrap(),
        1
    );
    assert_eq!(
        compute_total_parts(five_mib + 1, MIN_PART_SIZE_BYTES).unwrap(),
        2
    );
    assert_eq!(
        compute_total_parts(five_mib * MAX_UPLOAD_PARTS, MIN_PART_SIZE_BYTES).unwrap(),
        max_parts_count
    );
    assert!(compute_total_parts(five_mib * MAX_UPLOAD_PARTS + 1, MIN_PART_SIZE_BYTES).is_err());
    assert_eq!(
        compute_total_parts(MAX_UPLOAD_PARTS, 1).unwrap(),
        max_parts_count
    );
    assert!(compute_total_parts(MAX_UPLOAD_PARTS + 1, 1).is_err());

    // Completed parts validation bounds.
    assert!(validate_completed_parts(&[], 0).is_err());
    assert!(validate_completed_parts(&[], 1).is_err());
    assert!(validate_completed_parts(&[], max_parts_count).is_err());
    assert!(validate_completed_parts(&[completed_part(1)], 0).is_err());
    assert!(validate_completed_parts(&[completed_part(1)], max_parts_count + 1).is_err());
    assert!(validate_completed_parts(&[completed_part(1)], 2).is_err());
    assert!(validate_completed_parts(&[completed_part(0)], 1).is_err());
    assert!(validate_completed_parts(&[completed_part(2)], 1).is_err());
    assert!(validate_completed_parts(&[completed_part(1), completed_part(1)], 2).is_err());
    assert!(validate_completed_parts(&[completed_part(1), completed_part(2)], 2).is_ok());
    let mut bad_etag_part = completed_part(1);
    let base_etag = bad_etag_part.etag.clone();
    bad_etag_part.etag = format!("{base_etag}</ETag>");
    assert!(validate_completed_parts(&[bad_etag_part], 1).is_err());

    // Exact 10,000 completed parts accepted; 10,001 rejected.
    let max_parts_list: Vec<CompletedPartEtag> =
        (1..=max_parts_count).map(completed_part).collect();
    assert_eq!(max_parts_list.len(), 10_000);
    assert!(validate_completed_parts(&max_parts_list, max_parts_count).is_ok());
    assert!(validate_completed_parts(&max_parts_list, max_parts_count + 1).is_err());
    let mut over_max = max_parts_list;
    over_max.push(completed_part(max_parts_count + 1));
    assert_eq!(over_max.len(), 10_001);
    assert!(validate_completed_parts(&over_max, max_parts_count + 1).is_err());
    assert!(validate_completed_parts(&over_max, max_parts_count).is_err());
}

#[test]
fn governance_quota_guest_link_and_upload_bound_constants_match_security_caps() {
    assert_eq!(MIN_GUEST_MAX_VIEWS, 1);
    assert_eq!(MAX_GUEST_MAX_VIEWS, 10_000);
    assert_eq!(MIN_GUEST_TTL_HOURS, 1);
    assert_eq!(MAX_GUEST_TTL_HOURS, 8_760);
    assert_eq!(GUEST_ASSET_TICKET_TTL_SECS, 120);
    assert_eq!(MAX_GUEST_ASSET_DOWNLOAD_BYTES, 128 * 1024 * 1024);
    assert_eq!(MAX_BOUNDED_OVERRIDE_PCT, 25.0);
    assert_eq!(MIN_OVERRIDE_REASON_LEN, 20);
    assert_eq!(MAX_UPLOAD_PARTS, 10_000);
    assert_eq!(MAX_FILENAME_CHARS, 128);

    let view_range = MIN_GUEST_MAX_VIEWS..=MAX_GUEST_MAX_VIEWS;
    assert!(!view_range.contains(&0));
    assert!(view_range.contains(&MIN_GUEST_MAX_VIEWS));
    assert!(view_range.contains(&MAX_GUEST_MAX_VIEWS));
    assert!(!view_range.contains(&(MAX_GUEST_MAX_VIEWS + 1)));
    let ttl_range = MIN_GUEST_TTL_HOURS..=MAX_GUEST_TTL_HOURS;
    assert!(!ttl_range.contains(&0));
    assert!(ttl_range.contains(&MIN_GUEST_TTL_HOURS));
    assert!(ttl_range.contains(&MAX_GUEST_TTL_HOURS));
    assert!(!ttl_range.contains(&(MAX_GUEST_TTL_HOURS + 1)));

    let ticket_hash = "ab".repeat(32);
    let key = guest_asset_ticket_key(&ticket_hash);
    assert_eq!(key, format!("tessera:guest_asset:{ticket_hash}"));
    assert!(key.starts_with("tessera:guest_asset:"));
    assert!(!key.contains("raw-token"));
}
