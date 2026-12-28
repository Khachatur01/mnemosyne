use crate::model::LlmTask;

#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    #[error("LLM configuration error: {0}")]
    Config(String),

    #[error("no model is routed for task `{0}`")]
    NotConfigured(LlmTask),

    #[error("a provider with `allow_sensitive: true` is required for this sensitive operation")]
    SensitiveModelRequired,

    #[error("request to `{provider}` failed: {message}")]
    Transport { provider: String, message: String },

    /// No answer within the provider's `timeout_seconds`. Not retried: a
    /// slow server keeps working on the abandoned request, so a retry only
    /// adds to its load.
    #[error(
        "`{provider}` gave no answer within {seconds} s; raise the provider's `timeout_seconds`, let it wait as long as needed (`no_timeout`), or use a faster model"
    )]
    TimedOut { provider: String, seconds: u64 },

    #[error("`{provider}` returned HTTP {status}: {body}")]
    Status {
        provider: String,
        status: u16,
        body: String,
    },

    #[error("`{provider}` declined the request")]
    Refusal { provider: String },

    #[error("`{provider}` stopped at the output token limit")]
    Truncated { provider: String },

    #[error("invalid response from `{provider}`: {message}")]
    InvalidResponse { provider: String, message: String },

    /// The model answered, but the answer broke the expected contract. The raw
    /// answer is kept so it can be shown to a reviewer.
    #[error("model output rejected: {reason}")]
    InvalidOutput { reason: String, raw_output: String },
}

impl LlmError {
    /// Whether retrying the same request later could succeed.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Transport { .. } => true,
            Self::Status { status, .. } => *status == 408 || *status == 429 || *status >= 500,
            _ => false,
        }
    }
}
