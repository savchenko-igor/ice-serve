use std::{borrow::Cow, fs::File, io, path::Path, time::UNIX_EPOCH};

use super::date::format_http_date;
use crate::websocket::Upgrade;

const HTML: &str = "text/html; charset=utf-8";
const TEXT: &str = "text/plain; charset=utf-8";
const JSON: &str = "application/json";
const BINARY: &str = "application/octet-stream";

pub(crate) enum Body {
    Empty,
    Bytes(Vec<u8>),
    File { file: File, offset: u64, len: u64 },
    Stream(Box<dyn Iterator<Item = Vec<u8>>>),
}

pub struct Response {
    pub(crate) status: u16,
    pub(crate) content_type: Option<String>,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Body,
    pub(crate) upgrade: Option<Upgrade>,
}

pub trait SendBody {
    fn into_body(self) -> (Vec<u8>, &'static str);
}

impl SendBody for &str {
    fn into_body(self) -> (Vec<u8>, &'static str) {
        (self.as_bytes().to_vec(), HTML)
    }
}

impl SendBody for String {
    fn into_body(self) -> (Vec<u8>, &'static str) {
        (self.into_bytes(), HTML)
    }
}

impl SendBody for &String {
    fn into_body(self) -> (Vec<u8>, &'static str) {
        (self.as_bytes().to_vec(), HTML)
    }
}

impl SendBody for Cow<'_, str> {
    fn into_body(self) -> (Vec<u8>, &'static str) {
        (self.into_owned().into_bytes(), HTML)
    }
}

impl SendBody for Vec<u8> {
    fn into_body(self) -> (Vec<u8>, &'static str) {
        (self, BINARY)
    }
}

impl SendBody for &[u8] {
    fn into_body(self) -> (Vec<u8>, &'static str) {
        (self.to_vec(), BINARY)
    }
}

impl<const N: usize> SendBody for [u8; N] {
    fn into_body(self) -> (Vec<u8>, &'static str) {
        (self.to_vec(), BINARY)
    }
}

impl<const N: usize> SendBody for &[u8; N] {
    fn into_body(self) -> (Vec<u8>, &'static str) {
        (self.to_vec(), BINARY)
    }
}

impl Response {
    pub(crate) fn new() -> Self {
        Self::with_status(200)
    }

    pub(crate) fn with_status(status: u16) -> Self {
        Self { status, content_type: None, headers: Vec::new(), body: Body::Empty, upgrade: None }
    }

    pub(crate) fn with_text(status: u16, text: impl Into<String>) -> Self {
        let mut response = Self::with_status(status);
        response.text(text);
        response
    }

    pub(crate) fn with_html(status: u16, html: impl Into<String>) -> Self {
        let mut response = Self::with_status(status);
        response.html(html);
        response
    }

    pub(crate) fn with_json(status: u16, json: impl Into<String>) -> Self {
        let mut response = Self::with_status(status);
        response.json(json);
        response
    }

    pub(crate) fn adopt(&mut self, other: Response) {
        self.status = other.status;
        self.content_type = other.content_type;
        self.body = other.body;
        self.headers.extend(other.headers);
    }

    pub(crate) fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_owned(), value.into()));
        self
    }

    pub fn status(&mut self, status: u16) -> &mut Self {
        self.status = status;
        self
    }

    pub fn status_code(&self) -> u16 {
        self.status
    }

    pub fn content_type(&mut self, content_type: impl Into<String>) -> &mut Self {
        self.content_type = Some(content_type.into());
        self
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn set_header(&mut self, name: &str, value: impl Into<String>) -> &mut Self {
        self.remove_header(name);
        self.headers.push((name.to_owned(), value.into()));
        self
    }

    pub fn remove_header(&mut self, name: &str) -> &mut Self {
        self.headers.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
        self
    }

    pub fn send(&mut self, body: impl SendBody) {
        let (bytes, default_type) = body.into_body();
        self.content_type.get_or_insert_with(|| default_type.to_owned());
        self.body = Body::Bytes(bytes);
    }

    pub fn text(&mut self, text: impl Into<String>) {
        self.set_body(TEXT, text.into().into_bytes());
    }

    pub fn html(&mut self, html: impl Into<String>) {
        self.set_body(HTML, html.into().into_bytes());
    }

    pub fn json(&mut self, json: impl Into<String>) {
        self.set_body(JSON, json.into().into_bytes());
    }

    pub fn redirect(&mut self, location: &str) {
        self.status = 303;
        self.set_header("Location", location);
        self.content_type = None;
        self.body = Body::Empty;
    }

    pub fn stream<I>(&mut self, chunks: I)
    where
        I: IntoIterator,
        I::Item: Into<Vec<u8>> + 'static,
        I::IntoIter: 'static,
    {
        self.content_type.get_or_insert_with(|| BINARY.to_owned());
        self.body = Body::Stream(Box::new(chunks.into_iter().map(Into::into)));
    }

    pub fn send_file(&mut self, path: impl AsRef<Path>) -> io::Result<()> {
        let path = path.as_ref();
        let file = File::open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not a file", path.display()),
            ));
        }
        let len = meta.len();
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        let mtime = modified.duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);

        self.content_type.get_or_insert_with(|| mime_type(path).to_owned());
        self.body = Body::File { file, offset: 0, len };
        self.set_header("ETag", format!("\"{len:x}-{mtime:x}\""))
            .set_header("Last-Modified", format_http_date(modified))
            .set_header("Accept-Ranges", "bytes");
        if self.header("cache-control").is_none() {
            self.set_header("Cache-Control", "no-cache");
        }
        Ok(())
    }

    fn set_body(&mut self, content_type: &str, bytes: Vec<u8>) {
        self.content_type = Some(content_type.to_owned());
        self.body = Body::Bytes(bytes);
    }
}

pub(crate) fn mime_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => HTML,
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => JSON,
        "txt" => TEXT,
        "csv" => "text/csv; charset=utf-8",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "pdf" => "application/pdf",
        "wasm" => "application/wasm",
        "woff2" => "font/woff2",
        "mp4" => "video/mp4",
        _ => BINARY,
    }
}

pub fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(response: &Response) -> &[u8] {
        match &response.body {
            Body::Bytes(bytes) => bytes,
            _ => panic!("expected a byte body"),
        }
    }

    #[test]
    fn send_picks_type_from_the_body_unless_set() {
        let mut res = Response::new();
        res.send("<b>hi</b>");
        assert_eq!(res.content_type.as_deref(), Some(HTML));

        let mut res = Response::new();
        res.send(b"\x00\x01");
        assert_eq!((res.content_type.as_deref(), bytes(&res)), (Some(BINARY), &[0u8, 1][..]));

        let mut res = Response::new();
        res.content_type("text/csv").send(vec![b'a']);
        assert_eq!(res.content_type.as_deref(), Some("text/csv"));
    }

    #[test]
    fn status_and_body_chain() {
        let mut res = Response::new();
        res.status(201).set_header("X-Id", "7").json(r#"{"ok":true}"#);
        assert_eq!((res.status, res.header("x-id")), (201, Some("7")));
        assert_eq!(res.content_type.as_deref(), Some(JSON));
    }

    #[test]
    fn stream_accepts_strings_and_bytes() {
        let mut res = Response::new();
        res.stream(["a".to_owned(), "b".to_owned()]);
        let Body::Stream(chunks) = &mut res.body else { panic!("expected a stream") };
        assert_eq!(chunks.collect::<Vec<_>>(), [b"a".to_vec(), b"b".to_vec()]);
        assert_eq!(res.content_type.as_deref(), Some(BINARY));
    }

    #[test]
    fn send_file_sets_type_and_validators() {
        let dir = crate::test_support::static_fixture();
        let mut res = Response::new();
        res.send_file(dir.join("style.css")).unwrap();
        assert_eq!(res.content_type.as_deref(), Some("text/css; charset=utf-8"));
        assert!(res.header("etag").is_some() && res.header("last-modified").is_some());
        assert!(matches!(res.body, Body::File { len: 18, .. }));

        let mut res = Response::new();
        assert_eq!(res.send_file(dir.join("missing.txt")).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(res.send_file(dir).is_err());
    }
}
