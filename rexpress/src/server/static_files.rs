use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::http::Response;

pub(super) fn serve(dir: &Path, rel: &str) -> Response {
    let Some(mut path) = resolve_url(dir, rel) else {
        return super::not_found(Some(dir));
    };
    if path.is_dir() {
        path.push("index.html");
    }

    let mut response = Response::new();
    match response.send_file(&path) {
        Ok(()) => response,
        Err(_) => super::not_found(Some(dir)),
    }
}

fn resolve_url(dir: &Path, rel: &str) -> Option<PathBuf> {
    let decoded = String::from_utf8(percent_decode(rel)?).ok()?;
    resolve_inside(dir, &decoded)
}

pub(crate) fn resolve_inside(dir: &Path, rel: &str) -> Option<PathBuf> {
    let mut path = dir.to_path_buf();
    for segment in rel.split('/') {
        match segment {
            "" => continue,
            s if s.starts_with('.') => return None,
            s if s.contains(['\\', '\0']) => return None,
            s => path.push(s),
        }
    }

    let real = fs::canonicalize(&path).ok()?;
    real.starts_with(dir).then_some(real)
}

fn percent_decode(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            out.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoding() {
        assert_eq!(percent_decode("a%20b%C3%A9").unwrap(), "a b\u{e9}".as_bytes());
        assert_eq!(percent_decode("%2"), None);
        assert_eq!(percent_decode("%+f"), None);
    }

    #[test]
    fn traversal_is_rejected() {
        let dir = crate::test_support::static_fixture();
        assert!(dir.join("../secret.txt").exists());

        for bad in [
            "../secret.txt",
            "%2e%2e/secret.txt",
            "a/%2E%2E/%2E%2E/secret.txt",
            "..%2Fsecret.txt",
            ".hidden",
            "x%00y",
        ] {
            assert_eq!(resolve_url(dir, bad), None, "{bad}");
        }
        assert!(resolve_url(dir, "style.css").is_some());
        assert!(resolve_url(dir, "/style.css").is_some());

        for bad in ["../secret.txt", "/etc/passwd/../../secret.txt", ".hidden"] {
            assert_eq!(resolve_inside(dir, bad), None, "{bad}");
        }
        assert!(resolve_inside(dir, "index.html").is_some());
        assert_eq!(resolve_inside(dir, "/etc/passwd"), None);
        #[cfg(unix)]
        assert_eq!(resolve_inside(dir, "link.txt"), None);
    }
}
