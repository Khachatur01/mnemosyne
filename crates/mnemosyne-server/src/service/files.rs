//! Any file the owner sends: the server reads what it can (text, Markdown,
//! chat JSON, PDF, DOCX), transcribes speech with the `transcribe` route,
//! and queues the text for background capture; anything else is refused with
//! the reason.

use chrono::{DateTime, Utc};
use mnemosyne_capture::SourceFormat;
use mnemosyne_capture::files::{FileKind, FileReading, read_file};
use mnemosyne_core::{Line, Text};
use mnemosyne_llm::{AudioInput, Transcript, TranscriptionModel};
use serde::{Deserialize, Serialize};

use super::MnemosyneService;
use crate::api_types::{CaptureBatchRequest, CaptureJobView};
use crate::error::ServerError;

/// The largest file taken: what hosted speech-to-text services accept.
pub const MAX_FILE_BYTES: usize = 25 * 1024 * 1024;

/// A file as received: its name, media type if given, and bytes.
#[derive(Debug, Clone)]
pub struct FileUpload {
    pub file_name: Line,
    pub media_type: Option<String>,
    pub bytes: Vec<u8>,
}

/// Where the file came from, for `POST /v1/capture/file` (the file is the
/// body) and the MCP tool `capture_file`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureFileParams {
    pub file_name: Line,
    /// Default `file`.
    #[serde(default)]
    pub source_kind: Option<Line>,
    /// Default: the file name.
    #[serde(default)]
    pub source_reference: Option<Line>,
    #[serde(default)]
    pub captured_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub sensitive: Option<bool>,
}

/// For `POST /v1/transcribe` (the audio is the body).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscribeParams {
    pub file_name: Line,
    #[serde(default)]
    pub sensitive: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureFileResponse {
    pub file_name: String,
    pub read_as: FileKind,
    /// What was heard, for audio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcribed_by: Option<String>,
    pub job: CaptureJobView,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscribeResponse {
    pub text: String,
    /// `provider/model`.
    pub transcribed_by: String,
}

impl MnemosyneService {
    /// Reads a file and queues its text for background capture.
    pub async fn capture_file(
        &self,
        raw_token: Option<&str>,
        params: CaptureFileParams,
        upload: FileUpload,
    ) -> Result<CaptureFileResponse, ServerError> {
        self.authenticate(raw_token)?;
        check_size(&upload)?;
        let sensitive = params.sensitive.unwrap_or(false);
        let file_name = upload.file_name.to_string();
        let (read_as, format, text, transcript) =
            match read_file(&file_name, upload.media_type.as_deref(), &upload.bytes) {
                FileReading::Text { kind, format, text } => (kind, format, text, None),
                FileReading::Audio {
                    file_name: audio_name,
                    media_type,
                } => {
                    let transcript = self
                        .transcribe_audio(
                            AudioInput {
                                bytes: upload.bytes,
                                file_name: audio_name,
                                media_type,
                            },
                            sensitive,
                        )
                        .await?;
                    (
                        FileKind::Audio,
                        SourceFormat::Text,
                        transcript.text.clone(),
                        Some(transcript),
                    )
                }
                FileReading::Refused(reason) => return Err(ServerError::Unsupported(reason)),
            };
        let content = Text::new(&text)
            .map_err(|_| ServerError::Unsupported(format!("`{file_name}` has no text")))?;
        let job = self
            .capture_batch(
                raw_token,
                CaptureBatchRequest {
                    source_kind: params
                        .source_kind
                        .unwrap_or_else(|| Line::new("file").expect("a line")),
                    source_reference: params
                        .source_reference
                        .unwrap_or_else(|| params.file_name.clone()),
                    format,
                    content,
                    captured_at: params.captured_at,
                    owner_names: Vec::new(),
                    force: params.force,
                },
            )
            .await?;
        Ok(CaptureFileResponse {
            file_name,
            read_as,
            transcribed_by: transcript
                .as_ref()
                .map(|transcript| format!("{}/{}", transcript.provider, transcript.model)),
            transcript: transcript.map(|transcript| transcript.text),
            job,
        })
    }

    /// What is said in an audio file.
    pub async fn transcribe(
        &self,
        raw_token: Option<&str>,
        sensitive: bool,
        upload: FileUpload,
    ) -> Result<TranscribeResponse, ServerError> {
        self.authenticate(raw_token)?;
        check_size(&upload)?;
        let file_name = upload.file_name.to_string();
        match read_file(&file_name, upload.media_type.as_deref(), &upload.bytes) {
            FileReading::Audio {
                file_name,
                media_type,
            } => {
                let transcript = self
                    .transcribe_audio(
                        AudioInput {
                            bytes: upload.bytes,
                            file_name,
                            media_type,
                        },
                        sensitive,
                    )
                    .await?;
                Ok(TranscribeResponse {
                    transcribed_by: format!("{}/{}", transcript.provider, transcript.model),
                    text: transcript.text,
                })
            }
            FileReading::Refused(reason) => Err(ServerError::Unsupported(reason)),
            FileReading::Text { .. } => Err(ServerError::Unsupported(format!(
                "`{file_name}` is not audio"
            ))),
        }
    }

    async fn transcribe_audio(
        &self,
        audio: AudioInput,
        sensitive: bool,
    ) -> Result<Transcript, ServerError> {
        let transcriber = self.runtime().router.transcribe_for(sensitive)?;
        let transcript = transcriber.transcribe(&audio).await?;
        if transcript.text.trim().is_empty() {
            return Err(ServerError::Unsupported(
                "no speech was heard in the recording".to_owned(),
            ));
        }
        Ok(transcript)
    }
}

fn check_size(upload: &FileUpload) -> Result<(), ServerError> {
    if upload.bytes.len() > MAX_FILE_BYTES {
        return Err(ServerError::TooLarge(format!(
            "files are at most {} MiB",
            MAX_FILE_BYTES / 1024 / 1024
        )));
    }
    Ok(())
}
