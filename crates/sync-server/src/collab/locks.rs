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
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// Re-exported for callers that collect lock-sensitive node paths alongside lock validation.
pub use crate::collab::ws_hub::extract_touched_node_paths;

/// Default node lock lease duration in seconds.
pub const NODE_LOCK_TTL_SECONDS: i64 = 15;

/// Row returned by the acquire-time idempotency lookup:
/// `(holder_user_id, holder_session_id, acquire_request_id, fencing_token,
///   expires_at, released_at, clock_timestamp())`.
type ExistingLockRow = (
    Uuid,
    Uuid,
    Uuid,
    i64,
    DateTime<Utc>,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
);

/// Row returned by validation-time locking reads:
/// `(holder_user_id, holder_session_id, fencing_token, expires_at,
///   released_at, clock_timestamp())`.
type LockValidationRow = (
    Uuid,
    Uuid,
    i64,
    DateTime<Utc>,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
);

/// Row returned by the active-lock listing query:
/// `(node_id, holder_user_id, holder_session_id, fencing_token, expires_at)`.
type ActiveLockRow = (String, Uuid, Uuid, i64, DateTime<Utc>);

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

    // Serialize against in-flight CRDT updates (which lock the same branch row
    // FOR UPDATE in `process_crdt_update`) so a lock acquire can never race past
    // CRDT lock-proof validation (`AC-01`).
    let locked_branch: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM scene_branches WHERE id = $1 FOR UPDATE",
    )
    .bind(branch_id)
    .fetch_optional(&mut *tx)
    .await?;
    if locked_branch.is_none() {
        return Err(AppError::NotFound(format!("branch {branch_id} not found")));
    }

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
    let existing: Option<ExistingLockRow> = sqlx::query_as(
        "SELECT holder_user_id, holder_session_id, acquire_request_id, fencing_token,
                expires_at, released_at, clock_timestamp()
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

    // 2. Atomic UPSERT allocating a fresh monotonic fencing token with 15s TTL.
    //    `fetch_optional` maps the `ON CONFLICT DO UPDATE ... WHERE` 0-row case
    //    (concurrent first-time acquire) to a deterministic 409 instead of a 500.
    let upserted: Option<(i64, DateTime<Utc>)> = sqlx::query_as(
        "INSERT INTO scene_node_locks (
            org_id, scene_id, branch_id, node_id,
            holder_user_id, holder_session_id, acquire_request_id,
            fencing_token, acquired_at, renewed_at, expires_at, released_at
        ) VALUES (
            $1, $2, $3, $4,
            $5, $6, $7,
            nextval('node_lock_fencing_seq'), clock_timestamp(), clock_timestamp(),
            clock_timestamp() + INTERVAL '15 seconds', NULL
        )
        ON CONFLICT (org_id, scene_id, branch_id, node_id)
        DO UPDATE SET
            holder_user_id     = EXCLUDED.holder_user_id,
            holder_session_id  = EXCLUDED.holder_session_id,
            acquire_request_id = EXCLUDED.acquire_request_id,
            fencing_token      = nextval('node_lock_fencing_seq'),
            acquired_at        = clock_timestamp(),
            renewed_at         = clock_timestamp(),
            expires_at         = clock_timestamp() + INTERVAL '15 seconds',
            released_at        = NULL
        WHERE scene_node_locks.expires_at <= clock_timestamp()
           OR scene_node_locks.released_at IS NOT NULL
        RETURNING fencing_token, expires_at",
    )
    .bind(org_id)
    .bind(scene_id)
    .bind(branch_id)
    .bind(node_uuid_path)
    .bind(actor_id)
    .bind(session_id)
    .bind(acquire_request_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some((token, expires_at)) = upserted else {
        return Err(AppError::Conflict {
            code: "ERR_NODE_LOCK_HELD",
            message: format!("node '{node_uuid_path}' is currently locked"),
        });
    };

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

    // Serialize against in-flight CRDT updates on the same branch row (`AC-01`).
    let locked_branch: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM scene_branches WHERE id = $1 FOR UPDATE",
    )
    .bind(branch_id)
    .fetch_optional(&mut *tx)
    .await?;
    if locked_branch.is_none() {
        return Err(AppError::NotFound(format!("branch {branch_id} not found")));
    }

    let renewed: Option<(DateTime<Utc>,)> = sqlx::query_as(
        "UPDATE scene_node_locks
         SET renewed_at = clock_timestamp(),
             expires_at = clock_timestamp() + INTERVAL '15 seconds'
         WHERE org_id = $1
           AND scene_id = $2
           AND branch_id = $3
           AND node_id = $4
           AND holder_user_id = $5
           AND holder_session_id = $6
           AND fencing_token = $7
           AND released_at IS NULL
           AND expires_at > clock_timestamp()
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

    // Serialize against in-flight CRDT updates on the same branch row (`AC-01`).
    let locked_branch: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM scene_branches WHERE id = $1 FOR UPDATE",
    )
    .bind(branch_id)
    .fetch_optional(&mut *tx)
    .await?;
    if locked_branch.is_none() {
        return Err(AppError::NotFound(format!("branch {branch_id} not found")));
    }

    let result = sqlx::query(
        "UPDATE scene_node_locks
         SET released_at = clock_timestamp()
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
/// 2. Lease is unexpired (`expires_at > clock_timestamp()`).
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
    let untouched = BTreeSet::new();
    validate_node_operations_with_touched_in_tx(
        tx,
        org_id,
        scene_id,
        branch_id,
        actor_id,
        session_id,
        &untouched,
        proofs,
    )
    .await
}

/// Validates both the actual Yrs node paths touched by a CRDT update and every
/// client-supplied `NodeLockProof` inside the caller's active DB transaction (`AC-01`).
///
/// - Every path in `touched_node_paths` that currently holds an active (unreleased,
///   unexpired) lock MUST have a matching proof held by `(actor_id, session_id)` with
///   the exact active fencing token.
/// - Every explicitly supplied proof still undergoes all 5 exact-match checks so stale
///   `<` and forged `>` tokens are always rejected.
/// - All lock rows are read with `SELECT ... FOR UPDATE` in lexicographic path order
///   to prevent deadlocks across concurrent multi-node batch mutations.
#[allow(clippy::too_many_arguments)]
pub async fn validate_node_operations_with_touched_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: Uuid,
    scene_id: Uuid,
    branch_id: Uuid,
    actor_id: Uuid,
    session_id: Uuid,
    touched_node_paths: &BTreeSet<String>,
    proofs: &[NodeLockProof],
) -> Result<(), AppError> {
    if touched_node_paths.is_empty() && proofs.is_empty() {
        return Ok(());
    }

    // Lexicographical ordering prevents cyclic wait deadlocks on multi-node updates
    let mut sorted_proofs = proofs.to_vec();
    sorted_proofs.sort_by(|a, b| a.node_uuid_path.cmp(&b.node_uuid_path));

    // Lock the union of touched paths and proof paths once, in sorted order.
    let mut lock_paths: BTreeSet<String> = touched_node_paths.clone();
    for proof in &sorted_proofs {
        lock_paths.insert(proof.node_uuid_path.clone());
    }

    let mut rows: BTreeMap<String, Option<LockValidationRow>> = BTreeMap::new();
    for path in &lock_paths {
        let row: Option<LockValidationRow> = sqlx::query_as(
            "SELECT holder_user_id, holder_session_id, fencing_token,
                    expires_at, released_at, clock_timestamp()
             FROM scene_node_locks
             WHERE org_id = $1 AND scene_id = $2 AND branch_id = $3 AND node_id = $4
             FOR UPDATE",
        )
        .bind(org_id)
        .bind(scene_id)
        .bind(branch_id)
        .bind(path)
        .fetch_optional(&mut **tx)
        .await?;
        rows.insert(path.clone(), row);
    }

    // 1. Every actually mutated node path with an active lock requires a valid proof.
    for node_path in touched_node_paths {
        let Some(Some((holder_user_id, holder_session_id, active_token, expires_at, released_at, tx_now))) =
            rows.get(node_path)
        else {
            continue;
        };
        let is_active = released_at.is_none() && *expires_at > *tx_now;
        if !is_active {
            continue;
        }

        let Some(proof) = sorted_proofs
            .iter()
            .find(|p| p.node_uuid_path == *node_path)
        else {
            return Err(AppError::Conflict {
                code: "ERR_STALE_FENCING_TOKEN",
                message: format!(
                    "node '{}' is locked (token #{}) and requires a matching NodeLockProof",
                    node_path, active_token
                ),
            });
        };

        if *holder_user_id != actor_id || *holder_session_id != session_id {
            return Err(AppError::Conflict {
                code: "ERR_STALE_FENCING_TOKEN",
                message: format!(
                    "lock for node '{}' is held by another user/session",
                    node_path
                ),
            });
        }

        if proof.fencing_token as i64 != *active_token {
            return Err(AppError::Conflict {
                code: "ERR_STALE_FENCING_TOKEN",
                message: format!(
                    "fencing token mismatch for node '{}': incoming #{} != active #{}",
                    node_path, proof.fencing_token, active_token
                ),
            });
        }
    }

    // 2. Explicitly supplied proofs must always satisfy the full 5-point exact match.
    for proof in &sorted_proofs {
        let Some(Some((holder_user_id, holder_session_id, active_token, expires_at, released_at, tx_now))) =
            rows.get(&proof.node_uuid_path)
        else {
            return Err(AppError::Conflict {
                code: "ERR_STALE_FENCING_TOKEN",
                message: format!("no lock exists for node '{}'", proof.node_uuid_path),
            });
        };

        if released_at.is_some() || *expires_at <= *tx_now {
            return Err(AppError::Conflict {
                code: "ERR_STALE_FENCING_TOKEN",
                message: format!("lock for node '{}' is expired or released", proof.node_uuid_path),
            });
        }

        if *holder_user_id != actor_id {
            return Err(AppError::Conflict {
                code: "ERR_STALE_FENCING_TOKEN",
                message: format!(
                    "lock for node '{}' is held by another user",
                    proof.node_uuid_path
                ),
            });
        }

        if *holder_session_id != session_id {
            return Err(AppError::Conflict {
                code: "ERR_STALE_FENCING_TOKEN",
                message: format!(
                    "lock for node '{}' is held by a different session",
                    proof.node_uuid_path
                ),
            });
        }

        // Exact-match token check: rejects BOTH stale (< active) and spoofed (> active) tokens
        if proof.fencing_token as i64 != *active_token {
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
    let rows: Vec<ActiveLockRow> = sqlx::query_as(
        "SELECT node_id, holder_user_id, holder_session_id, fencing_token, expires_at
         FROM scene_node_locks
         WHERE org_id = $1
           AND scene_id = $2
           AND branch_id = $3
           AND released_at IS NULL
           AND expires_at > clock_timestamp()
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

#[cfg(test)]
mod tests {
    use super::*;
    use yrs::updates::decoder::Decode;
    use yrs::{Doc, Map, MapPrelim, Out, ReadTxn, StateVector, Transact, Update};

    fn seed_scene_node() -> Doc {
        let doc = Doc::new();
        let root = doc.get_or_insert_map("scene");
        {
            let mut txn = doc.transact_mut();
            let nodes = root.insert(&mut txn, "nodes", MapPrelim::default());
            let node = nodes.insert(&mut txn, "root/chassis/wheel_fl", MapPrelim::default());
            node.insert(&mut txn, "name", "Wheel FL");
        }
        doc
    }

    #[test]
    fn extract_touched_node_paths_is_available_for_lock_validation() {
        let base = seed_scene_node();
        let state = base
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        let client = Doc::new();
        {
            let mut txn = client.transact_mut();
            let upd = Update::decode_v1(&state).unwrap();
            txn.apply_update(upd).unwrap();
        }
        let root = client.get_or_insert_map("scene");
        {
            let mut txn = client.transact_mut();
            let Out::YMap(nodes) = root.get(&txn, "nodes").unwrap() else {
                panic!("scene.nodes must be a map");
            };
            let Out::YMap(node) = nodes.get(&txn, "root/chassis/wheel_fl").unwrap() else {
                panic!("node must be a map");
            };
            node.insert(&mut txn, "name", "Wheel FR");
        }
        let sv = base.transact().state_vector();
        let delta = client.transact().encode_state_as_update_v1(&sv);
        let touched = extract_touched_node_paths(&base, &delta).unwrap();
        assert_eq!(
            touched.into_iter().collect::<Vec<_>>(),
            vec!["root/chassis/wheel_fl".to_string()]
        );
    }
}
