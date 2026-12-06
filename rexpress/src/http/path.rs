pub(crate) fn normalize(raw: &str) -> Option<String> {
    let mut path = String::with_capacity(raw.len());
    for segment in raw.split('/').filter(|segment| !segment.is_empty()) {
        let segment = decode(segment)?;
        if matches!(segment.as_str(), "." | "..") || segment.contains(['/', '\\', '\0']) {
            return None;
        }
        path.push('/');
        path.push_str(&segment);
    }
    if path.is_empty() || raw.ends_with('/') {
        path.push('/');
    }
    Some(path)
}

fn decode(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = segment.get(i + 1..i + 3).filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_decoded_and_collapsed() {
        for (raw, expected) in [
            ("/", "/"),
            ("//", "/"),
            ("/a/b", "/a/b"),
            ("/a/b/", "/a/b/"),
            ("//a///b//", "/a/b/"),
            ("/a%20b/caf%C3%A9", "/a b/caf\u{e9}"),
            ("/static/%70rivate/plan.txt", "/static/private/plan.txt"),
            ("/static/%2570rivate", "/static/%70rivate"),
            ("/.well-known/x", "/.well-known/x"),
        ] {
            assert_eq!(normalize(raw).as_deref(), Some(expected), "{raw}");
        }
    }

    #[test]
    fn unsafe_paths_are_rejected() {
        for raw in [
            "/a/..",
            "/a/./b",
            "/%2e%2e/secret.txt",
            "/a/%2E%2E/b",
            "/..%2Fsecret.txt",
            "/a%5Cb",
            "/a\\b",
            "/x%00y",
            "/%zz",
            "/%2",
            "/%FF",
        ] {
            assert_eq!(normalize(raw), None, "{raw}");
        }
    }
}
