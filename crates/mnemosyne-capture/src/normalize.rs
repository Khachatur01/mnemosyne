use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::error::CaptureError;
use crate::source::SourceFormat;

/// Turns a raw payload into clean text: UTF-8, `\n` line endings, no BOM, no
/// control characters other than tab and newline, no trailing spaces, at most
/// one blank line in a row. Chat transcripts become one line per message.
pub fn normalize_payload(format: SourceFormat, payload: &[u8]) -> Result<String, CaptureError> {
    let text = std::str::from_utf8(payload)
        .map_err(|_| CaptureError::InvalidSource("payload is not valid UTF-8".to_owned()))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let text = match format {
        SourceFormat::Text | SourceFormat::Markdown => text.to_owned(),
        SourceFormat::ChatJson => render_chat_transcript(text)?,
    };
    Ok(clean_text(&text))
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ChatTranscript {
    Wrapped { messages: Vec<ChatMessage> },
    Bare(Vec<ChatMessage>),
}

#[derive(Debug, Deserialize)]
struct ChatMessage {
    #[serde(default, alias = "from", alias = "author")]
    speaker: Option<String>,
    #[serde(alias = "content")]
    text: String,
    #[serde(default, alias = "timestamp", alias = "date")]
    sent_at: Option<DateTime<Utc>>,
}

fn render_chat_transcript(json_text: &str) -> Result<String, CaptureError> {
    let transcript: ChatTranscript = serde_json::from_str(json_text).map_err(|error| {
        CaptureError::InvalidSource(format!("invalid chat transcript: {error}"))
    })?;
    let messages = match transcript {
        ChatTranscript::Wrapped { messages } | ChatTranscript::Bare(messages) => messages,
    };
    let mut rendered = String::new();
    for message in messages {
        let body = message.text.trim();
        if body.is_empty() {
            continue;
        }
        if let Some(sent_at) = message.sent_at {
            rendered.push_str(&format!("[{}] ", sent_at.format("%Y-%m-%d %H:%M")));
        }
        let speaker = message.speaker.as_deref().map(str::trim).unwrap_or("");
        let speaker = if speaker.is_empty() {
            "unknown"
        } else {
            speaker
        };
        rendered.push_str(speaker);
        rendered.push_str(": ");
        // Continuation lines are indented so every line start is a message.
        rendered.push_str(&body.replace('\n', "\n    "));
        rendered.push('\n');
    }
    Ok(rendered)
}

fn clean_text(text: &str) -> String {
    let unified = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut cleaned = String::with_capacity(unified.len());
    let mut blank_run = 0usize;
    for line in unified.split('\n') {
        let line: String = line
            .chars()
            .filter(|character| *character == '\t' || !character.is_control())
            .collect();
        let line = line.trim_end();
        if line.is_empty() {
            blank_run += 1;
            if blank_run > 1 || cleaned.is_empty() {
                continue;
            }
        } else {
            blank_run = 0;
        }
        cleaned.push_str(line);
        cleaned.push('\n');
    }
    while cleaned.ends_with("\n\n") {
        cleaned.pop();
    }
    cleaned
}

/// Splits text into parts of at most `max_chars` characters, preferring
/// paragraph breaks, then line breaks, then any character boundary. Quotes
/// are checked against the part they were extracted from.
pub fn split_into_parts(text: &str, max_chars: usize) -> Vec<String> {
    let max_chars = max_chars.max(1);
    let mut parts = Vec::new();
    let mut remaining = text.trim_end();
    while !remaining.is_empty() {
        if remaining.chars().count() <= max_chars {
            parts.push(remaining.to_owned());
            break;
        }
        let limit = remaining
            .char_indices()
            .nth(max_chars)
            .map_or(remaining.len(), |(offset, _)| offset);
        let window = &remaining[..limit];
        let cut = window
            .rfind("\n\n")
            .map(|offset| offset + 2)
            .or_else(|| window.rfind('\n').map(|offset| offset + 1))
            .filter(|offset| *offset > 0)
            .unwrap_or(limit);
        let part = remaining[..cut].trim_end();
        if !part.is_empty() {
            parts.push(part.to_owned());
        }
        remaining = remaining[cut..].trim_start_matches('\n');
    }
    parts
}

/// Canonical form for comparing a quote with its source: lowercase, unified
/// quote marks, one dash for any run of dashes, no Markdown emphasis or
/// heading marks, single spaces. Models quote the words, not the markup.
pub fn normalize_for_matching(text: &str) -> String {
    let mut normalized = String::with_capacity(text.len());
    let mut pending_space = false;
    for character in text.chars() {
        let mapped = match character {
            '*' | '_' | '#' | '`' | '>' => continue,
            '\u{2018}' | '\u{2019}' | '\u{201b}' => '\'',
            '\u{201c}' | '\u{201d}' | '\u{201e}' | '«' | '»' => '"',
            '\u{2013}' | '\u{2014}' | '\u{2212}' => '-',
            '\u{00a0}' => ' ',
            other => other,
        };
        if mapped.is_whitespace() {
            pending_space = !normalized.is_empty();
            continue;
        }
        if mapped == '-' && !pending_space && normalized.ends_with('-') {
            continue;
        }
        if pending_space {
            normalized.push(' ');
            pending_space = false;
        }
        normalized.extend(mapped.to_lowercase());
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_line_endings_controls_and_blank_runs() {
        let raw = "\u{feff}Line one  \r\n\r\n\r\n\u{7}Line two\t\r\n\n\n";
        assert_eq!(
            normalize_payload(SourceFormat::Text, raw.as_bytes()).unwrap(),
            "Line one\n\nLine two\n"
        );
        assert!(normalize_payload(SourceFormat::Text, &[0xff, 0xfe, 0x00]).is_err());
    }

    #[test]
    fn renders_chat_transcripts_one_message_per_line() {
        let json = r#"{"messages": [
            {"speaker": "Aram", "text": "I'll send the deck\nby Friday", "sent_at": "2026-12-01T09:30:00Z"},
            {"from": "Khachatur", "content": "  "},
            {"author": "Khachatur", "text": "Thanks!"}
        ]}"#;
        assert_eq!(
            normalize_payload(SourceFormat::ChatJson, json.as_bytes()).unwrap(),
            "[2026-12-01 09:30] Aram: I'll send the deck\n    by Friday\nKhachatur: Thanks!\n"
        );
        let bare = r#"[{"speaker": "A", "text": "hi"}]"#;
        assert_eq!(
            normalize_payload(SourceFormat::ChatJson, bare.as_bytes()).unwrap(),
            "A: hi\n"
        );
    }

    #[test]
    fn splits_at_paragraphs_then_lines_then_characters() {
        let text = "aaaa\n\nbbbb\ncccc\n\ndddddddddd";
        assert_eq!(
            split_into_parts(text, 12),
            vec!["aaaa", "bbbb\ncccc", "dddddddddd"]
        );
        assert_eq!(split_into_parts("ԱԲԳԴԵԶ", 4), vec!["ԱԲԳԴ", "ԵԶ"]);
        assert!(split_into_parts("", 10).is_empty());
    }

    #[test]
    fn matching_ignores_case_spacing_and_typography() {
        assert_eq!(
            normalize_for_matching("  I’ll  send\n“the deck” — Friday "),
            normalize_for_matching("i'll send \"the deck\" - friday")
        );
    }

    #[test]
    fn matching_ignores_markdown_marks_and_dash_runs() {
        let source = normalize_for_matching(
            "## Ephen --- Automation\n- **Your savings** were _being_ spent.",
        );
        assert!(source.contains(&normalize_for_matching("Ephen — Automation")));
        assert!(source.contains(&normalize_for_matching("Your savings were being spent.")));
        assert_eq!(normalize_for_matching("a - - b"), "a - - b");
    }
}
