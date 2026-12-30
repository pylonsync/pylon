//! Writing text into a Server-Sent Events stream.

/// Append `data` as one or more `data:` lines.
///
/// SSE ends a line at CRLF, LF and a lone CR. Each part gets its own `data:`
/// line, so text in the data cannot start another field or event. The reader
/// joins the lines with LF.
pub(crate) fn push_data(out: &mut Vec<u8>, data: &[u8]) {
    let mut rest = data;
    loop {
        out.extend_from_slice(b"data: ");
        let Some(end) = rest.iter().position(|b| matches!(b, b'\r' | b'\n')) else {
            out.extend_from_slice(rest);
            out.push(b'\n');
            return;
        };
        out.extend_from_slice(&rest[..end]);
        out.push(b'\n');
        let skip = if rest[end..].starts_with(b"\r\n") {
            2
        } else {
            1
        };
        rest = &rest[end + skip..];
    }
}

/// Append an `event:` line. Line breaks in the name become spaces.
pub(crate) fn push_event(out: &mut Vec<u8>, name: &str) {
    out.extend_from_slice(b"event: ");
    out.extend(name.bytes().map(|b| match b {
        b'\r' | b'\n' => b' ',
        other => other,
    }));
    out.push(b'\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(text: &str) -> String {
        let mut out = Vec::new();
        push_data(&mut out, text.as_bytes());
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn every_line_ending_starts_a_new_data_line() {
        assert_eq!(data("a"), "data: a\n");
        assert_eq!(data(""), "data: \n");
        assert_eq!(data("a\nb"), "data: a\ndata: b\n");
        assert_eq!(data("a\r\nb"), "data: a\ndata: b\n");
        assert_eq!(
            data("a\r\revent: x\rdata: y"),
            "data: a\ndata: \ndata: event: x\ndata: data: y\n"
        );
        assert_eq!(data("a\n\r"), "data: a\ndata: \ndata: \n");
    }

    #[test]
    fn an_event_name_stays_on_its_line() {
        let mut out = Vec::new();
        push_event(&mut out, "chunk\r\n\ndata: x");
        assert_eq!(out, b"event: chunk   data: x\n");
    }
}
