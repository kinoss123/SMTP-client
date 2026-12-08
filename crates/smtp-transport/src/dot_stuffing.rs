/// Applies RFC 5321 §4.5.2 transparency (dot-stuffing) to message content:
///
/// 1. Normalizes line endings (`\r\n`, bare `\n`, bare `\r`) to strict `<CRLF>`.
/// 2. Prepends an extra `.` to any line beginning with `.`.
/// 3. Terminates the payload with `<CRLF>.<CRLF>`.
///
/// A payload that already ends with a line break does not gain an extra empty
/// line before the terminator.
pub fn dot_stuff_payload(raw_payload: &str) -> Vec<u8> {
    let lines = split_lines(raw_payload);
    if lines.is_empty() {
        return b".\r\n".to_vec();
    }

    let mut stuffed = String::with_capacity(raw_payload.len() + raw_payload.len() / 32 + 8);
    for line in lines {
        if line.starts_with('.') {
            stuffed.push('.');
        }
        stuffed.push_str(line);
        stuffed.push_str("\r\n");
    }
    stuffed.push_str(".\r\n");

    stuffed.into_bytes()
}

/// Splits message content into lines, treating `\r\n`, bare `\n` and bare `\r`
/// as line separators.
fn split_lines(payload: &str) -> Vec<&str> {
    let bytes = payload.as_bytes();
    let mut lines = Vec::new();
    let mut line_start = 0;
    let mut index = 0;

    while index < bytes.len() {
        let separator_len = match bytes[index] {
            b'\r' if bytes.get(index + 1) == Some(&b'\n') => 2,
            b'\r' | b'\n' => 1,
            _ => {
                index += 1;
                continue;
            }
        };

        lines.push(&payload[line_start..index]);
        index += separator_len;
        line_start = index;
    }

    if line_start < bytes.len() {
        lines.push(&payload[line_start..]);
    }

    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stuffed_string(payload: &str) -> String {
        String::from_utf8(dot_stuff_payload(payload)).unwrap()
    }

    #[test]
    fn dot_stuffs_leading_periods_and_terminates() {
        let input = "Hello\n.single dot\n..double dot\r\n.\r\nEnd";
        let stuffed = stuffed_string(input);

        assert!(stuffed.contains("..single dot\r\n"));
        assert!(stuffed.contains("...double dot\r\n"));
        assert!(stuffed.contains("\r\n..\r\n"));
        assert!(stuffed.ends_with("End\r\n.\r\n"));
    }

    #[test]
    fn adds_no_blank_line_when_payload_ends_with_crlf() {
        let input = "Subject: hi\r\n\r\nBody\r\n";

        assert_eq!(stuffed_string(input), "Subject: hi\r\n\r\nBody\r\n.\r\n");
    }

    #[test]
    fn keeps_intentional_trailing_blank_line() {
        assert_eq!(stuffed_string("Body\r\n\r\n"), "Body\r\n\r\n.\r\n");
    }

    #[test]
    fn terminates_empty_payload_with_bare_terminator() {
        assert_eq!(stuffed_string(""), ".\r\n");
    }

    #[test]
    fn normalizes_mixed_line_endings() {
        assert_eq!(stuffed_string("a\rb\nc\r\nd"), "a\r\nb\r\nc\r\nd\r\n.\r\n");
    }

    #[test]
    fn dot_stuffs_line_that_consists_only_of_a_dot() {
        assert_eq!(stuffed_string(".\r\n"), "..\r\n.\r\n");
    }
}
