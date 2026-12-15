use std::future::Future;
use std::pin::Pin;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::IngestError;

pub type IngestFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, IngestError>> + Send + 'a>>;

/// How a raw payload is to be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SourceFormat {
    #[default]
    Text,
    Markdown,
    /// JSON chat transcript: `{"messages": [{"speaker", "text", "sent_at"}]}`
    /// or a bare array of such messages.
    ChatJson,
}

/// One piece of raw material to ingest, exactly as captured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInput {
    /// Where it came from, such as `telegram`, `chat-export`, `mcp`.
    pub source_kind: String,
    /// Locator inside that source, such as `chat-42/message-9`.
    pub source_reference: String,
    pub format: SourceFormat,
    pub payload: Vec<u8>,
    pub captured_at: DateTime<Utc>,
}

impl SourceInput {
    /// Provenance string recorded in entry `sources`.
    pub fn source_label(&self) -> String {
        format!("{}:{}", self.source_kind, self.source_reference)
    }
}

/// A pull-based source of raw material (message history, mailboxes,
/// calendars). Implemented by the Telegram and import connectors; the
/// scheduler polls each connector and feeds what it returns to the pipeline.
pub trait Connector: Send + Sync {
    fn name(&self) -> &str;

    /// New material since the previous successful poll.
    fn poll<'a>(&'a self) -> IngestFuture<'a, Vec<SourceInput>>;
}
