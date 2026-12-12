use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum WorkerError {
    #[error("unsafe database role: {0}")]
    UnsafeDbRole(String),

    #[error("zombie worker attempt rejected (job_id={job_id}, attempt={attempt_id})")]
    ZombieAttemptRejected { job_id: Uuid, attempt_id: Uuid },

    #[error("sanitizer rejected asset ({code}): {message}")]
    SanitizerRejected { code: &'static str, message: String },

    #[error("S3 error: {0}")]
    S3(String),

    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("redis error: {0}")]
    Redis(#[from] redis::RedisError),

    #[error("internal worker error: {0}")]
    Internal(String),
}
