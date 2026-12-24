use serde::Deserialize;
use serde::de::{self, MapAccess, Visitor};
use std::fmt;
use std::io::{self, Read, Write};

const MAX_NATIVE_MESSAGE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeMessage {
    Hover { url: String },
    Exit,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlValidationError {
    Empty,
    UnsupportedScheme,
    ContainsCredentials,
}

pub fn validate_remote_url(url: &str) -> Result<(), UrlValidationError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(UrlValidationError::Empty);
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return Err(UrlValidationError::UnsupportedScheme);
    }
    let after_scheme = lower
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or_default();
    let host_part = after_scheme.split('/').next().unwrap_or_default();
    if host_part.contains('@') {
        return Err(UrlValidationError::ContainsCredentials);
    }
    Ok(())
}

// Decode the exact wire object, rather than searching substrings (including
// duplicate/nested fields or bytes outside a JSON value).
struct WireMessage(NativeMessage);

impl<'de> Deserialize<'de> for WireMessage {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MessageVisitor;

        impl<'de> Visitor<'de> for MessageVisitor {
            type Value = WireMessage;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a Hover native message object")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut kind: Option<String> = None;
                let mut url: Option<String> = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "type" => {
                            if kind.is_some() {
                                return Err(de::Error::duplicate_field("type"));
                            }
                            kind = Some(map.next_value()?);
                        }
                        "url" => {
                            if url.is_some() {
                                return Err(de::Error::duplicate_field("url"));
                            }
                            url = Some(map.next_value()?);
                        }
                        _ => return Err(de::Error::unknown_field(&key, &["type", "url"])),
                    }
                }
                match (kind.as_deref(), url) {
                    (Some("hover"), Some(url)) => Ok(WireMessage(NativeMessage::Hover { url })),
                    (Some("exit"), None) => Ok(WireMessage(NativeMessage::Exit)),
                    _ => Err(de::Error::custom("unsupported native message envelope")),
                }
            }
        }

        deserializer.deserialize_map(MessageVisitor)
    }
}

pub fn parse_message(payload: &str) -> NativeMessage {
    serde_json::from_str::<WireMessage>(payload)
        .map(|wire| wire.0)
        .unwrap_or(NativeMessage::Unknown)
}

pub fn read_native_message<R: Read>(mut reader: R) -> io::Result<Option<NativeMessage>> {
    let mut len_bytes = [0u8; 4];
    let read = loop {
        match reader.read(&mut len_bytes) {
            Ok(count) => break count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    };
    if read == 0 {
        // Only EOF before the first length byte is a normal disconnect.
        return Ok(None);
    }
    reader.read_exact(&mut len_bytes[read..])?;
    let len = u32::from_le_bytes(len_bytes) as usize;
    if len == 0 || len > MAX_NATIVE_MESSAGE_BYTES {
        // The framing boundary is now untrusted. Close rather than treating
        // bytes of the oversized payload as another message's length prefix.
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid native message length",
        ));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    // This bounded frame has been consumed, so a rejected payload can recover
    // at the next frame without synthesizing replacement characters in URLs.
    let message = std::str::from_utf8(&payload)
        .map(parse_message)
        .unwrap_or(NativeMessage::Unknown);
    Ok(Some(message))
}

pub fn write_native_message<W: Write>(mut writer: W, payload: &[u8]) -> io::Result<()> {
    let len = payload.len() as u32;
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_only_http_and_https_without_credentials() {
        assert!(validate_remote_url("https://example.com/a.png").is_ok());
        assert!(validate_remote_url("http://example.com/a.png").is_ok());
        assert_eq!(
            validate_remote_url("file:///c:/a.png"),
            Err(UrlValidationError::UnsupportedScheme)
        );
        assert_eq!(
            validate_remote_url("https://user:pass@example.com/a.png"),
            Err(UrlValidationError::ContainsCredentials)
        );
    }

    #[test]
    fn strict_wire_preserves_decoded_strings_and_rejects_ambiguous_requests() {
        assert_eq!(
            parse_message(r#" { "url": "https://example.invalid/a?x=\u0026", "type" : "hover" } "#),
            NativeMessage::Hover {
                url: "https://example.invalid/a?x=&".to_string()
            }
        );
        assert_eq!(parse_message(r#"{"type":"exit"}"#), NativeMessage::Exit);
        for bad in [
            r#"{"type":"hover","url":"https://example.invalid/a"} trailing"#,
            r#"{"type":"hover","type":"exit","url":"https://example.invalid/a"}"#,
            r#"{"type":"hover","url":"https://example.invalid/a","u\u0072l":"https://example.invalid/b"}"#,
            r#"{"type":"hover","url":null}"#,
            r#"{"type":"hover","url":42}"#,
            r#"{"type":"hover","url":"https://example.invalid/a","extra":true}"#,
            r#"{"type":"exit","url":"https://example.invalid/a"}"#,
            r#"{"nested":{"type":"hover","url":"https://example.invalid/a"}}"#,
            r#"["type","hover"]"#,
        ] {
            assert_eq!(parse_message(bad), NativeMessage::Unknown, "{bad}");
        }
    }

    #[test]
    fn framing_distinguishes_clean_eof_from_partial_length_and_payload() {
        assert_eq!(read_native_message(&[][..]).unwrap(), None);
        for length in 1..4 {
            assert_eq!(
                read_native_message(&[0u8; 3][..length]).unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof
            );
        }
        let mut truncated = 5u32.to_le_bytes().to_vec();
        truncated.extend_from_slice(b"abc");
        assert_eq!(
            read_native_message(truncated.as_slice())
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        for length in [0, MAX_NATIVE_MESSAGE_BYTES as u32 + 1] {
            let mut frame = length.to_le_bytes().to_vec();
            write_native_message(&mut frame, br#"{"type":"exit"}"#).unwrap();
            let mut input = io::Cursor::new(frame);
            assert_eq!(
                read_native_message(&mut input).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(input.position(), 4);
        }
    }

    #[test]
    fn rejected_bounded_payloads_recover_on_the_next_frame() {
        let mut bytes = Vec::new();
        write_native_message(&mut bytes, b"not JSON").unwrap();
        write_native_message(
            &mut bytes,
            b"{\"type\":\"hover\",\"url\":\"https://example.invalid/\xff\"}",
        )
        .unwrap();
        write_native_message(
            &mut bytes,
            br#"{"type":"hover","url":"https://example.invalid/a"}"#,
        )
        .unwrap();
        let mut input = io::Cursor::new(bytes);
        assert_eq!(
            read_native_message(&mut input).unwrap(),
            Some(NativeMessage::Unknown)
        );
        assert_eq!(
            read_native_message(&mut input).unwrap(),
            Some(NativeMessage::Unknown)
        );
        assert_eq!(
            read_native_message(&mut input).unwrap(),
            Some(NativeMessage::Hover {
                url: "https://example.invalid/a".to_string()
            })
        );
        assert_eq!(read_native_message(&mut input).unwrap(), None);
    }

    #[test]
    fn parses_hover_message() {
        let message = parse_message(r#"{"type":"hover","url":"https://example.com/a.png"}"#);
        assert_eq!(
            message,
            NativeMessage::Hover {
                url: "https://example.com/a.png".to_string()
            }
        );
    }
}
