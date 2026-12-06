use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::http::Response;

pub(super) fn serve(dir: &Path, rel: &str) -> Response {
    let Some(mut path) = resolve_inside(dir, rel) else {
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

fn resolve_inside(dir: &Path, rel: &str) -> Option<PathBuf> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traversal_is_rejected() {
        let dir = crate::test_support::static_fixture();
        assert!(dir.join("../secret.txt").exists());

        for bad in ["../secret.txt", "/etc/passwd/../../secret.txt", ".hidden"] {
            assert_eq!(resolve_inside(dir, bad), None, "{bad}");
        }
        assert!(resolve_inside(dir, "index.html").is_some());
        assert_eq!(resolve_inside(dir, "/etc/passwd"), None);
        #[cfg(unix)]
        assert_eq!(resolve_inside(dir, "link.txt"), None);
    }
}
