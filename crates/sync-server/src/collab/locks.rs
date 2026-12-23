//! Exact-Match Distributed Pessimistic Node Locking (`AC-01`).
//!
//! Lease TTL = 15 seconds, monotonically increasing `fencing_token` from
//! PostgreSQL `node_lock_fencing_seq`, idempotent acquisition via
//! `acquire_request_id`, and lexicographically ordered `SELECT ... FOR UPDATE`
//! validation inside the same DB transaction as CRDT mutations.

use crate::db::begin_tenant_tx;
use crate::error::AppError;
use chrono::{DateTime, Utc};
use shared_protocol::rest::ActiveNodeLockDto;
use shared_protocol::ws::NodeLockProof;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// Default node lock lease duration in seconds.
pub const NODE_LOCK_TTL_SECONDS: i64 = 15;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcquiredNodeLock {
    pub node_uuid_path: String,
    pub holder_user_id: Uuid,
    pub holder_session_id: Uuid,
    pub acquire_request_id: Uuid,
    pub fencing_token: u64,
    pub expires_at: DateTime<Utc>,
}

/// Acquires a 15-second pessimistic lease on `node_uuid_path`.
///
/// - Idempotent when called again with the same `(actor_id, session_id, acquire_request_id)`
///   while the lease is still active (returns the exact same `fencing_token`).
/// - Atomically claims an unheld, released, or expired lock using a fresh monotonic
///   token from `nextval('node_lock_fencing_seq')`.
/// - Returns `409 ERR_NODE_LOCK_HELD` if actively held by another user/session.
#[allow(clippy::too_many_arguments)]
pub async fn acquire_node_lock(
    pool: &PgPool,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    node_uuid_path: &str,
    actor_id: Uuid,
    session_id: Uuid,
    acquire_request_id: Uuid,
) -> Result<AcquiredNodeLock, AppError> {
    let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;

    // Check release-lock status before acquiring
    let branch_locked: Option<(bool,)> = sqlx::query_as(
        "SELECT is_release_locked FROM scene_branches WHERE org_id = $1 AND scene_id = $2 AND id = $3",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .fetch_optional(&mut *tx)
    .await?;

    match branch_locked {
        None => return Err(AppError::NotFound(format!("branch {branch_id} not found"))),
        Some((true,)) => {
            return Err(AppError::Conflict {
                code: "ERR_BRANCH_RELEASE_LOCKED",
                message: format!("branch {branch_id} is release-locked"),
            })
        }
        Some((false,)) => {}
    }

    // 1. Idempotency check: same user + session + acquire_request_id on an active lock
    let existing: Option<(Uuid, Uuid, Uuid, i64, DateTime<Utc>, Option<DateTime<Utc>>, DateTime<Utc>)> =
        sqlx::query_as(
            "SELECT holder_user_id, holder_session_id, acquire_request_id, fencing_token, expires_at, released_at, NOW()
             FROM scene_node_locks
             WHERE org_id = $1 AND scene_id = $2 AND branch_id = $3 AND node_id = $4
             FOR UPDATE",
        )
        .bind(org_id)
        .bind(scene_id)
        .bind(branch_id)
        .bind(node_uuid_path)
        .fetch_optional(&mut *tx)
        .await?;

    if let Some((holder_u, holder_s, req_id, token, expires_at, released_at, tx_now)) = existing {
        let is_active = released_at.is_none() && expires_at > tx_now;
        if is_active {
            if holder_u == actor_id && holder_s == session_id && req_id == acquire_request_id {
                tx.commit().await?;
                return Ok(AcquiredNodeLock {
                    node_uuid_path: node_uuid_path.to_string(),
                    holder_user_id: holder_u,
                    holder_session_id: holder_s,
                    acquire_request_id: req_id,
                    fencing_token: token as u64,
                    expires_at,
                });
            }
            return Err(AppError::Conflict {
                code: "ERR_NODE_LOCK_HELD",
                message: format!(
                    "node '{}' is currently locked by user {} (token #{})",
                    node_uuid_path, holder_u, token
                ),
            });
        }
    }

    // 2. Atomic UPSERT allocating a fresh monotonic fencing token with 15s TTL
    let (token, expires_at): (i64, DateTime<Utc>) = sqlx::query_as(
        "INSERT INTO scene_node_locks (
            org_id, scene_id, branch_id, node_id,
            holder_user_id, holder_session_id, acquire_request_id,
            fencing_token, acquired_at, renewed_at, expires_at, released_at
        ) VALUES (
            $1, $2, $3, $4,
            $5, $6, $7,
            nextval('node_lock_fencing_seq'), NOW(), NOW(), NOW() + INTERVAL '15 seconds', NULL
        )
        ON CONFLICT (org_id, scene_id, branch_id, node_id)
        DO UPDATE SET
            holder_user_id     = EXCLUDED.holder_user_id,
            holder_session_id  = EXCLUDED.holder_session_id,
            acquire_request_id = EXCLUDED.acquire_request_id,
            fencing_token      = nextval('node_lock_fencing_seq'),
            acquired_at        = NOW(),
            renewed_at         = NOW(),
            expires_at         = NOW() + INTERVAL '15 seconds',
            released_at        = NULL
        WHERE scene_node_locks.expires_at <= NOW() OR scene_node_locks.released_at IS NOT NULL
        RETURNING fencing_token, expires_at",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(node_uuid_path)
    .bind(actor_id)
    .bind(session_id)
    .bind(acquire_request_id)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(AcquiredNodeLock {
        node_uuid_path: node_uuid_path.to_string(),
        holder_user_id: actor_id,
        holder_session_id: session_id,
        acquire_request_id,
        fencing_token: token as u64,
        expires_at,
    })
}

/// Heartbeat renewal extending `expires_at` by 15s only when holder, session, and
/// exact `fencing_token` match an active unexpired lease.
#[allow(clippy::too_many_arguments)]
pub async fn renew_node_lock(
    pool: &PgPool,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    node_uuid_path: &str,
    actor_id: Uuid,
    session_id: Uuid,
    fencing_token: u64,
) -> Result<DateTime<Utc>, AppError> {
    let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;

    let renewed: Option<(DateTime<Utc>,)> = sqlx::query_as(
        "UPDATE scene_node_locks
         SET renewed_at = NOW(),
             expires_at = NOW() + INTERVAL '15 seconds'
         WHERE org_id = $1
           AND scene_id = $2
           AND branch_id = $3
           AND node_id = $4
           AND holder_user_id = $5
           AND holder_session_id = $6
           AND fencing_token = $7
           AND released_at IS NULL
           AND expires_at > NOW()
         RETURNING expires_at",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(node_uuid_path)
    .bind(actor_id)
    .bind(session_id)
    .bind(fencing_token as i64)
    .fetch_optional(&mut *tx)
    .await?;

    let (expires_at,) = renewed.ok_or_else(|| AppError::Conflict {
        code: "ERR_STALE_FENCING_TOKEN",
        message: format!(
            "cannot renew lock for node '{}': lock missing, expired, or token #{} mismatched",
            node_uuid_path, fencing_token
        ),
    })?;

    tx.commit().await?;
    Ok(expires_at)
}

/// Explicitly releases a node lock when holder, session, and exact `fencing_token` match.
#[allow(clippy::too_many_arguments)]
pub async fn release_node_lock(
    pool: &PgPool,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    node_uuid_path: &str,
    actor_id: Uuid,
    session_id: Uuid,
    fencing_token: u64,
) -> Result<(), AppError> {
    let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;

    let result = sqlx::query(
        "UPDATE scene_node_locks
         SET released_at = NOW()
         WHERE org_id = $1
           AND scene_id = $2
           AND branch_id = $3
           AND node_id = $4
           AND holder_user_id = $5
           AND holder_session_id = $6
           AND fencing_token = $7
           AND released_at IS NULL",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(node_uuid_path)
    .bind(actor_id)
    .bind(session_id)
    .bind(fencing_token as i64)
    .execute(&mut *tx)
    .await?;

    if result.rows_affected() == 0 {
        return Err(AppError::Conflict {
            code: "ERR_STALE_FENCING_TOKEN",
            message: format!(
                "cannot release lock for node '{}': not held by caller with token #{}",
                node_uuid_path, fencing_token
            ),
        });
    }

    tx.commit().await?;
    Ok(())
}

/// Validates every node lock proof inside the caller's active DB transaction (`AC-01`).
///
/// Sorts `node_uuid_path` lexicographically before executing `SELECT ... FOR UPDATE`
/// to prevent deadlocks across concurrent multi-node batch mutations.
/// Enforces all 5 exact-match conditions:
/// 1. Lock row exists and is not released (`released_at IS NULL`).
/// 2. Lease is unexpired (`expires_at > tx_now`).
/// 3. `holder_user_id == actor_id`.
/// 4. `holder_session_id == session_id`.
/// 5. `incoming_token == lock.fencing_token` (rejects BOTH stale `<` AND spoofed `>` tokens).
#[allow(clippy::too_many_arguments)]
pub async fn validate_node_operations_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    actor_id: Uuid,
    session_id: Uuid,
    proofs: &[NodeLockProof],
) -> Result<(), AppError> {
    if proofs.is_empty() {
        return Ok(());
    }

    // Lexicographical ordering prevents cyclic wait deadlocks on multi-node updates
    let mut sorted_proofs = proofs.to_vec();
    sorted_proofs.sort_by(|a, b| a.node_uuid_path.cmp(&b.node_uuid_path));
    sorted_proofs.dedup_by(|a, b| {
        a.node_uuid_path == b.node_uuid_path && a.fencing_token == b.fencing_token
    });

    let (tx_now,): (DateTime<Utc>,) = sqlx::query_as("SELECT NOW()")
        .fetch_one(&mut **tx)
        .await?;

    for proof in &sorted_proofs {
        let row: Option<(Uuid, Uuid, i64, DateTime<Utc>, Option<DateTime<Utc>>)> =
            sqlx::query_as(
                "SELECT holder_user_id, holder_session_id, fencing_token, expires_at, released_at
                 FROM scene_node_locks
                 WHERE org_id = $1 AND scene_id = $2 AND branch_id = $3 AND node_id = $4
                 FOR UPDATE",
            )
            .bind(org_id)
            .bind(scene_id)
            .bind(branch_id)
            .bind(&proof.node_uuid_path)
            .fetch_optional(&mut **tx)
            .await?;

        let Some((holder_user_id, holder_session_id, active_token, expires_at, released_at)) = row
        else {
            return Err(AppError::Conflict {
                code: "ERR_STALE_FENCING_TOKEN",
                message: format!("no lock exists for node '{}'", proof.node_uuid_path),
            });
        };

        if released_at.is_some() || expires_at <= tx_now {
            return Err(AppError::Conflict {
                code: "ERR_STALE_FENCING_TOKEN",
                message: format!("lock for node '{}' is expired or released", proof.node_uuid_path),
            });
        }

        if holder_user_id != actor_id {
            return Err(AppError::Conflict {
                code: "ERR_STALE_FENCING_TOKEN",
                message: format!(
                    "lock for node '{}' is held by another user",
                    proof.node_uuid_path
                ),
            });
        }

        if holder_session_id != session_id {
            return Err(AppError::Conflict {
                code: "ERR_STALE_FENCING_TOKEN",
                message: format!(
                    "lock for node '{}' is held by a different session",
                    proof.node_uuid_path
                ),
            });
        }

        // Exact-match token check: rejects BOTH stale (< active) and spoofed (> active) tokens
        if proof.fencing_token as i64 != active_token {
            return Err(AppError::Conflict {
                code: "ERR_STALE_FENCING_TOKEN",
                message: format!(
                    "fencing token mismatch for node '{}': incoming #{} != active #{}",
                    proof.node_uuid_path, proof.fencing_token, active_token
                ),
            });
        }
    }

    Ok(())
}

/// Returns all currently active (unreleased, unexpired) pessimistic node locks on a branch.
pub async fn list_active_node_locks(
    pool: &PgPool,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    actor_id: Uuid,
) -> Result<Vec<ActiveNodeLockDto>, AppError> {
    let mut tx = begin_tenant_tx(pool, org_id, actor_id).await?;
    let rows: Vec<(String, Uuid, Uuid, i64, DateTime<Utc>)> = sqlx::query_as(
        "SELECT node_id, holder_user_id, holder_session_id, fencing_token, expires_at
         FROM scene_node_locks
         WHERE org_id = $1
           AND scene_id = $2
           AND branch_id = $3
           AND released_at IS NULL
           AND expires_at > NOW()
         ORDER BY node_id ASC",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(rows
        .into_iter()
        .map(
            |(node_uuid_path, holder_user_id, holder_session_id, fencing_token, expires_at)| {
                ActiveNodeLockDto {
                    node_uuid_path,
                    holder_user_id,
                    holder_session_id,
                    fencing_token: fencing_token as u64,
                    expires_at,
                }
            },
        )
        .collect())
}
