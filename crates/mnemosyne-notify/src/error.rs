#[derive(Debug, thiserror::Error)]
pub enum NotifyError {
    #[error("notification config: {0}")]
    Config(String),

    #[error("invalid notification preference: {0}")]
    InvalidPreference(String),

    #[error("invalid trigger: {0}")]
    InvalidTrigger(String),

    #[error("delivery through `{channel}` failed: {message}")]
    Delivery { channel: String, message: String },

    #[error("turso error: {0}")]
    Turso(#[from] turso::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("corrupt notification record: {0}")]
    CorruptRecord(String),
}
