use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;

/// Encodes a header value using RFC 2047 UTF-8 Base64 encoded-word syntax
/// whenever it contains non-ASCII characters (e.g., Vietnamese text).
pub fn encode_header_utf8(input: &str) -> String {
    if input.is_ascii() {
        return input.to_string();
    }
    let encoded = BASE64.encode(input.as_bytes());
    format!("=?UTF-8?B?{encoded}?=")
}

/// Encodes binary/text bytes as Base64 wrapped at 76 characters per `<CRLF>` line
/// per RFC 2045 §6.8 so every SMTP text line stays well under RFC 5321's 1000-octet limit.
pub fn encode_base64_wrapped(data: &[u8]) -> String {
    let encoded = BASE64.encode(data);
    let mut out = String::with_capacity(encoded.len() + (encoded.len() / 76) * 2 + 2);
    for (i, chunk) in encoded.as_bytes().chunks(76).enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_ascii_subject_plain() {
        assert_eq!(encode_header_utf8("Hello SMTP"), "Hello SMTP");
    }

    #[test]
    fn encodes_vietnamese_subject_rfc2047() {
        let enc = encode_header_utf8("Báo cáo Hệ thống phân tán");
        assert!(enc.starts_with("=?UTF-8?B?"));
        assert!(enc.ends_with("?="));
        assert!(enc.is_ascii());
    }

    #[test]
    fn wraps_base64_at_76_chars() {
        let data = vec![b'A'; 200];
        let wrapped = encode_base64_wrapped(&data);
        for line in wrapped.split("\r\n") {
            assert!(line.len() <= 76);
        }
    }
}
