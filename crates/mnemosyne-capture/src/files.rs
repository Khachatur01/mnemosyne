//! What a file is and the text in it: the server takes any file and decides
//! here whether to read it as text, transcribe it, pull the text out of a
//! document, or refuse it.

use std::io::Read;

use serde::{Deserialize, Serialize};

use crate::source::SourceFormat;

/// What a file was read as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Text,
    Markdown,
    ChatJson,
    Pdf,
    Docx,
    Audio,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileReading {
    /// Text to ingest.
    Text {
        kind: FileKind,
        format: SourceFormat,
        text: String,
    },
    /// Speech, to transcribe; the name and media type to send it under.
    Audio {
        file_name: String,
        media_type: String,
    },
    /// Why it cannot be read.
    Refused(String),
}

const AUDIO_EXTENSIONS: [&str; 12] = [
    "ogg", "oga", "opus", "mp3", "mpga", "mpeg", "m4a", "wav", "webm", "flac", "aac", "mp4",
];
const TEXT_EXTENSIONS: [&str; 8] = ["txt", "text", "log", "csv", "tsv", "html", "htm", "org"];
const MARKDOWN_EXTENSIONS: [&str; 3] = ["md", "markdown", "mdown"];

/// Reads a file by its name, its media type if known, and its bytes.
pub fn read_file(file_name: &str, media_type: Option<&str>, bytes: &[u8]) -> FileReading {
    let extension = file_name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    let media_type = media_type
        .map(|media_type| {
            media_type
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    if bytes.is_empty() {
        return FileReading::Refused("the file is empty".to_owned());
    }
    if extension == "pdf" || media_type == "application/pdf" || bytes.starts_with(b"%PDF-") {
        return read_pdf(bytes);
    }
    if extension == "docx"
        || media_type == "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    {
        return read_docx(bytes);
    }
    if AUDIO_EXTENSIONS.contains(&extension.as_str()) || media_type.starts_with("audio/") {
        return audio(file_name, &extension, &media_type);
    }
    let Some(text) = utf8_text(bytes) else {
        let described = if media_type.is_empty() {
            format!("`.{extension}` files")
        } else {
            format!("`{media_type}` files")
        };
        return FileReading::Refused(format!(
            "Mnemosyne cannot read {described}: it reads text, Markdown, chat JSON, PDF, DOCX and audio"
        ));
    };
    if MARKDOWN_EXTENSIONS.contains(&extension.as_str()) || media_type == "text/markdown" {
        return text_reading(FileKind::Markdown, SourceFormat::Markdown, text);
    }
    if (extension == "json" || media_type == "application/json") && is_chat_json(&text) {
        return text_reading(FileKind::ChatJson, SourceFormat::ChatJson, text);
    }
    if extension == "json"
        || TEXT_EXTENSIONS.contains(&extension.as_str())
        || media_type.starts_with("text/")
        || media_type == "application/json"
        || extension.is_empty()
        || media_type.is_empty()
    {
        return text_reading(FileKind::Text, SourceFormat::Text, text);
    }
    FileReading::Refused(format!(
        "Mnemosyne cannot read `{media_type}` files: it reads text, Markdown, chat JSON, PDF, DOCX and audio"
    ))
}

fn text_reading(kind: FileKind, format: SourceFormat, text: String) -> FileReading {
    if text.trim().is_empty() {
        return FileReading::Refused("the file has no text".to_owned());
    }
    FileReading::Text { kind, format, text }
}

/// UTF-8 text without its byte-order mark; none for binary data.
fn utf8_text(bytes: &[u8]) -> Option<String> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).ok()?;
    if text.contains('\0') {
        return None;
    }
    Some(text.to_owned())
}

/// Whether the JSON is a chat transcript the chat reader takes.
fn is_chat_json(text: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    let messages = value.get("messages").unwrap_or(&value);
    messages.as_array().is_some_and(|messages| {
        !messages.is_empty()
            && messages.iter().all(|message| {
                message
                    .get("text")
                    .is_some_and(serde_json::Value::is_string)
            })
    })
}

/// Speech-to-text servers know formats by extension; Telegram's voice notes
/// come as `.oga`, which most only know as `.ogg`.
fn audio(file_name: &str, extension: &str, media_type: &str) -> FileReading {
    let stem = file_name
        .rsplit_once('.')
        .map_or(file_name, |(stem, _)| stem);
    let stem = if stem.is_empty() { "audio" } else { stem };
    let (extension, media_type) = match extension {
        "oga" | "opus" | "ogg" => ("ogg", "audio/ogg".to_owned()),
        "" => match media_type {
            "audio/ogg" | "audio/opus" => ("ogg", "audio/ogg".to_owned()),
            "audio/mpeg" | "audio/mp3" => ("mp3", media_type.to_owned()),
            "audio/wav" | "audio/x-wav" | "audio/wave" => ("wav", media_type.to_owned()),
            "audio/mp4" | "audio/m4a" | "audio/x-m4a" => ("m4a", media_type.to_owned()),
            "audio/webm" => ("webm", media_type.to_owned()),
            "audio/flac" => ("flac", media_type.to_owned()),
            _ => ("ogg", "audio/ogg".to_owned()),
        },
        other => (
            other,
            if media_type.starts_with("audio/") {
                media_type.to_owned()
            } else {
                format!("audio/{other}")
            },
        ),
    };
    FileReading::Audio {
        file_name: format!("{stem}.{extension}"),
        media_type,
    }
}

fn read_pdf(bytes: &[u8]) -> FileReading {
    // The PDF reader panics on some damaged files; a panic is a refusal.
    let extracted = std::panic::catch_unwind(|| pdf_extract::extract_text_from_mem(bytes));
    match extracted {
        Ok(Ok(text)) if !text.trim().is_empty() => FileReading::Text {
            kind: FileKind::Pdf,
            format: SourceFormat::Text,
            text: tidy(&text),
        },
        Ok(Ok(_)) => FileReading::Refused(
            "the PDF has no text layer (a scan?); Mnemosyne does not read images".to_owned(),
        ),
        Ok(Err(error)) => FileReading::Refused(format!("the PDF cannot be read: {error}")),
        Err(_) => FileReading::Refused("the PDF cannot be read".to_owned()),
    }
}

/// The paragraphs of a Word document's body, one per line.
fn read_docx(bytes: &[u8]) -> FileReading {
    let refused = |why: String| FileReading::Refused(format!("the DOCX cannot be read: {why}"));
    let mut archive = match zip::ZipArchive::new(std::io::Cursor::new(bytes)) {
        Ok(archive) => archive,
        Err(error) => return refused(error.to_string()),
    };
    let mut xml = String::new();
    match archive.by_name("word/document.xml") {
        Ok(entry) => {
            // A document's XML is small; a huge one is not a document.
            if let Err(error) = entry.take(64 * 1024 * 1024).read_to_string(&mut xml) {
                return refused(error.to_string());
            }
        }
        Err(error) => return refused(error.to_string()),
    }
    let text = docx_text(&xml);
    if text.trim().is_empty() {
        return FileReading::Refused("the DOCX has no text".to_owned());
    }
    FileReading::Text {
        kind: FileKind::Docx,
        format: SourceFormat::Text,
        text,
    }
}

/// Text runs (`<w:t>`), tabs and breaks, with a line per paragraph.
fn docx_text(xml: &str) -> String {
    let mut text = String::new();
    let mut rest = xml;
    while let Some(start) = rest.find('<') {
        let Some(end) = rest[start..].find('>') else {
            break;
        };
        let tag = &rest[start + 1..start + end];
        rest = &rest[start + end + 1..];
        let name = tag
            .trim_start_matches('/')
            .split(|character: char| character.is_whitespace() || character == '/')
            .next()
            .unwrap_or_default();
        match name {
            "w:t" if !tag.starts_with('/') && !tag.ends_with('/') => {
                let close = rest.find("</w:t>").unwrap_or(rest.len());
                text.push_str(&unescape_xml(&rest[..close]));
                rest = &rest[close..];
            }
            "w:tab" if !tag.starts_with('/') => text.push('\t'),
            "w:br" | "w:cr" if !tag.starts_with('/') => text.push('\n'),
            "w:p" if tag.starts_with('/') || tag.ends_with('/') => text.push('\n'),
            _ => {}
        }
    }
    tidy(&text)
}

fn unescape_xml(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        plain.push_str(&rest[..start]);
        rest = &rest[start..];
        let Some(end) = rest.find(';').filter(|end| *end <= 10) else {
            plain.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let character = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| {
                    entity
                        .strip_prefix('#')
                        .and_then(|decimal| decimal.parse().ok())
                })
                .and_then(char::from_u32),
        };
        match character {
            Some(character) => {
                plain.push(character);
                rest = &rest[end + 1..];
            }
            None => {
                plain.push('&');
                rest = &rest[1..];
            }
        }
    }
    plain.push_str(rest);
    plain
}

/// Trailing spaces off, at most one blank line in a row.
fn tidy(text: &str) -> String {
    let mut tidied = String::with_capacity(text.len());
    let mut blank_lines = 0;
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank_lines += 1;
            if blank_lines > 1 {
                continue;
            }
        } else {
            blank_lines = 0;
        }
        tidied.push_str(line);
        tidied.push('\n');
    }
    tidied.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn docx(document_xml: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut archive = zip::ZipWriter::new(std::io::Cursor::new(&mut bytes));
            archive
                .start_file(
                    "word/document.xml",
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            archive.write_all(document_xml.as_bytes()).unwrap();
            archive.finish().unwrap();
        }
        bytes
    }

    #[test]
    fn text_markdown_and_chat_json_are_read_as_they_are() {
        assert!(matches!(
            read_file("notes.md", None, b"# Plan\nShip it."),
            FileReading::Text {
                kind: FileKind::Markdown,
                ..
            }
        ));
        assert!(matches!(
            read_file("notes", Some("text/plain; charset=utf-8"), "\u{feff}Hi".as_bytes()),
            FileReading::Text { kind: FileKind::Text, ref text, .. } if text == "Hi"
        ));
        let chat = r#"{"messages": [{"speaker": "Aram", "text": "Friday", "sent_at": null}]}"#;
        assert!(matches!(
            read_file("chat.json", None, chat.as_bytes()),
            FileReading::Text {
                kind: FileKind::ChatJson,
                format: SourceFormat::ChatJson,
                ..
            }
        ));
        assert!(matches!(
            read_file("data.json", None, br#"{"a": 1}"#),
            FileReading::Text {
                kind: FileKind::Text,
                ..
            }
        ));
    }

    #[test]
    fn audio_is_named_for_speech_to_text_servers() {
        assert_eq!(
            read_file("file_12.oga", Some("audio/ogg"), b"OggS"),
            FileReading::Audio {
                file_name: "file_12.ogg".to_owned(),
                media_type: "audio/ogg".to_owned()
            }
        );
        assert_eq!(
            read_file("memo", Some("audio/mpeg"), b"ID3"),
            FileReading::Audio {
                file_name: "memo.mp3".to_owned(),
                media_type: "audio/mpeg".to_owned()
            }
        );
    }

    #[test]
    fn word_documents_give_their_paragraphs() {
        let xml = r#"<w:document><w:body><w:p><w:r><w:t>Aram &amp; Sam</w:t></w:r><w:r><w:tab/><w:t xml:space="preserve"> meet</w:t></w:r></w:p><w:p/><w:p><w:r><w:t>on Friday&#x2e;</w:t></w:r></w:p></w:body></w:document>"#;
        assert_eq!(
            read_file("plan.docx", None, &docx(xml)),
            FileReading::Text {
                kind: FileKind::Docx,
                format: SourceFormat::Text,
                text: "Aram & Sam\t meet\n\non Friday.".to_owned()
            }
        );
        assert!(matches!(
            read_file("broken.docx", None, b"not a zip"),
            FileReading::Refused(_)
        ));
    }

    #[test]
    fn binary_and_damaged_files_are_refused_with_a_reason() {
        let FileReading::Refused(why) =
            read_file("photo.jpg", Some("image/jpeg"), b"\xFF\xD8\xFF\x00")
        else {
            panic!("an image is refused");
        };
        assert!(why.contains("image/jpeg"), "{why}");
        assert!(matches!(
            read_file("empty.txt", None, b""),
            FileReading::Refused(_)
        ));
        assert!(matches!(
            read_file("broken.pdf", None, b"%PDF-1.7 garbage"),
            FileReading::Refused(_)
        ));
    }
}

#[cfg(test)]
mod pdf_tests {
    use lopdf::content::{Content, Operation};
    use lopdf::{Document, Object, Stream, dictionary};

    use super::*;

    /// A one-page PDF with a line of text, as a word processor would write.
    fn pdf(line: &str) -> Vec<u8> {
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let font_id = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let resources_id = document.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let content = Content {
            operations: vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec!["F1".into(), 12.into()]),
                Operation::new("Td", vec![72.into(), 700.into()]),
                Operation::new("Tj", vec![Object::string_literal(line)]),
                Operation::new("ET", vec![]),
            ],
        };
        let content_id =
            document.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
        });
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
                "Resources" => resources_id,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            }),
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn pdfs_give_their_text() {
        let FileReading::Text { kind, text, .. } =
            read_file("minutes.pdf", None, &pdf("Aram sends the deck by Friday."))
        else {
            panic!("the PDF has text");
        };
        assert_eq!(kind, FileKind::Pdf);
        assert!(text.contains("Aram sends the deck by Friday."), "{text:?}");
    }
}
