//! Database pool hygiene (`RESET ALL`) and verified-JWT tenant RLS transactions.
//!
//! Runtime connections MUST use `APP_DATABASE_URL` (`tessera_app_role`, non-superuser)
//! so PostgreSQL `FORCE ROW LEVEL SECURITY` is strictly enforced on every query.

use crate::error::AppError;
use sqlx::postgres::PgPoolOptions;
use sqlx::{Executor, PgPool, Postgres, Transaction};
use std::time::Duration;
use uuid::Uuid;

/// Builds a `PgPool` configured with an `after_release` hook that executes
/// `RESET ALL` before returning any connection to the pool, guaranteeing that
/// `app.current_org_id` and `app.current_user_id` can never bleed across requests.
pub async fn build_app_pool(app_database_url: &str, max_connections: u32) -> Result<PgPool, AppError> {
    let pool = PgPoolOptions::new()
        .max_connections(max_connections)
        .acquire_timeout(Duration::from_secs(10))
        .after_release(|conn, _meta| {
            Box::pin(async move {
                conn.execute("RESET ALL").await?;
                Ok(true)
            })
        })
        .connect(app_database_url)
        .await?;

    verify_non_superuser_role(&pool).await?;
    Ok(pool)
}

/// Refuses to boot if `APP_DATABASE_URL` accidentally connects as a superuser or
/// a role with `BYPASSRLS`, enforcing `AC-03` defense-in-depth at startup.
pub async fn verify_non_superuser_role(pool: &PgPool) -> Result<(), AppError> {
    let (rolname, is_super, bypass_rls): (String, bool, bool) = sqlx::query_as(
        "SELECT rolname, rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user",
    )
    .fetch_one(pool)
    .await?;

    if is_super || bypass_rls {
        return Err(AppError::Forbidden {
            code: "ERR_UNSAFE_DB_ROLE",
            message: format!(
                "sync-server refuses to run as privileged role '{}' (rolsuper={}, rolbypassrls={}); use APP_DATABASE_URL with tessera_app_role",
                rolname, is_super, bypass_rls
            ),
        });
    }
    Ok(())
}

/// Begins a transaction and injects `SET LOCAL app.current_org_id` and
/// `SET LOCAL app.current_user_id` strictly from verified JWT claims.
pub async fn begin_tenant_tx(
    pool: &PgPool,
    org_id: Uuid,
    user_id: Uuid,
) -> Result<Transaction<'_, Postgres>, AppError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT set_config('app.current_org_id', $1, true)")
        .bind(org_id.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT set_config('app.current_user_id', $1, true)")
        .bind(user_id.to_string())
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}
