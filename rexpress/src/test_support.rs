use std::{
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

pub fn static_fixture() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let root = std::env::temp_dir().join(format!("rexpress-fixture-{}", std::process::id()));
        let dir = root.join("static");
        fs::create_dir_all(&dir).unwrap();
        fs::write(root.join("secret.txt"), "TOP SECRET").unwrap();
        fs::write(dir.join("index.html"), "<!doctype html><html><body>index</body></html>").unwrap();
        fs::write(dir.join("style.css"), "body { margin: 0 }").unwrap();
        fs::create_dir_all(dir.join("private")).unwrap();
        fs::write(dir.join("private/plan.txt"), "PRIVATE PLAN").unwrap();
        #[cfg(unix)]
        {
            let link = dir.join("link.txt");
            if !link.exists() {
                std::os::unix::fs::symlink(root.join("secret.txt"), link).unwrap();
            }
        }
        fs::canonicalize(dir).unwrap()
    })
}
