use std::{
    io::{Read, Seek, SeekFrom},
    mem,
};

use crate::{
    gzip,
    http::{Body, Request, Response, parse_http_date},
};

const MIN_COMPRESS_SIZE: usize = 512;
const MAX_COMPRESS_FILE: u64 = 1024 * 1024;
const MAX_COMPRESS_BYTES: usize = 16 * 1024 * 1024;

pub(super) fn finalize(request: &Request, response: &mut Response) {
    let owned = mem::replace(response, Response::new());
    *response = negotiated(request, owned);
}

fn negotiated(request: &Request, mut response: Response) -> Response {
    let cacheable = response.status == 200 && matches!(request.method.as_str(), "GET" | "HEAD");

    if cacheable {
        if let Some(etag) = not_modified(request, &response) {
            return into_not_modified(response, etag);
        }
        if let Some(range) = request.header("range")
            && range_applicable(request, &response)
        {
            response = apply_range(range, response);
        }
    }

    compress(request, &mut response);
    response
}

fn not_modified(request: &Request, response: &Response) -> Option<Option<String>> {
    if let Some(list) = request.header("if-none-match") {
        let etag = response.header("etag")?;
        return matching_etag(list, etag).map(Some);
    }

    let since = parse_http_date(request.header("if-modified-since")?)?;
    let modified = parse_http_date(response.header("last-modified")?)?;
    (modified <= since).then(|| response.header("etag").map(str::to_owned))
}

fn matching_etag(list: &str, etag: &str) -> Option<String> {
    let bare = etag.trim_start_matches("W/");
    let gzipped = gzip_etag(bare);
    for tag in list.split(',').map(str::trim) {
        if tag == "*" || tag.trim_start_matches("W/") == bare {
            return Some(etag.to_owned());
        }
        if gzipped.as_deref() == Some(tag.trim_start_matches("W/")) {
            return gzipped;
        }
    }
    None
}

fn into_not_modified(response: Response, etag: Option<String>) -> Response {
    const KEEP: [&str; 6] = ["cache-control", "content-location", "expires", "last-modified", "set-cookie", "vary"];

    let compressible = response.content_type.as_deref().is_some_and(is_compressible);
    let mut result = Response::with_status(304);
    result.headers = response
        .headers
        .into_iter()
        .filter(|(name, _)| KEEP.iter().any(|k| name.eq_ignore_ascii_case(k)))
        .collect();
    if let Some(etag) = etag {
        result.set_header("ETag", etag);
    }
    if compressible {
        add_vary(&mut result);
    }
    result
}

fn range_applicable(request: &Request, response: &Response) -> bool {
    if !matches!(response.body, Body::File { .. }) || response.header("content-encoding").is_some() {
        return false;
    }
    match request.header("if-range") {
        None => true,
        Some(v) if v.starts_with("W/") => false,
        Some(v) if v.starts_with('"') => response.header("etag") == Some(v),
        Some(v) => response.header("last-modified") == Some(v),
    }
}

enum RangeSpec {
    Ignore,
    Unsatisfiable,
    Bytes(u64, u64),
}

fn apply_range(header: &str, mut response: Response) -> Response {
    let total = match &response.body {
        Body::File { len, .. } => *len,
        _ => return response,
    };

    match parse_range(header, total) {
        RangeSpec::Ignore => response,
        RangeSpec::Unsatisfiable => Response::with_text(416, "Range Not Satisfiable")
            .with_header("Content-Range", format!("bytes */{total}")),
        RangeSpec::Bytes(start, end) => {
            if let Body::File { offset, len, .. } = &mut response.body {
                *offset += start;
                *len = end - start + 1;
            }
            response.status = 206;
            response.set_header("Content-Range", format!("bytes {start}-{end}/{total}"));
            response
        }
    }
}

fn parse_range(header: &str, total: u64) -> RangeSpec {
    let header = header.trim();
    let Some(spec) = header
        .get(..6)
        .filter(|unit| unit.eq_ignore_ascii_case("bytes="))
        .map(|_| &header[6..])
    else {
        return RangeSpec::Ignore;
    };
    if spec.contains(',') {
        return RangeSpec::Ignore;
    }
    let Some((first, last)) = spec.split_once('-') else {
        return RangeSpec::Ignore;
    };

    let number = |s: &str| -> Option<u64> {
        let s = s.trim();
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    };

    match (first.trim(), last.trim()) {
        ("", suffix) => match number(suffix) {
            None => RangeSpec::Ignore,
            Some(0) => RangeSpec::Unsatisfiable,
            Some(_) if total == 0 => RangeSpec::Unsatisfiable,
            Some(n) => RangeSpec::Bytes(total.saturating_sub(n), total - 1),
        },
        (start, "") => match number(start) {
            None => RangeSpec::Ignore,
            Some(s) if s >= total => RangeSpec::Unsatisfiable,
            Some(s) => RangeSpec::Bytes(s, total - 1),
        },
        (start, end) => match (number(start), number(end)) {
            (Some(s), Some(e)) if s > e => RangeSpec::Ignore,
            (Some(s), Some(_)) if s >= total => RangeSpec::Unsatisfiable,
            (Some(s), Some(e)) => RangeSpec::Bytes(s, e.min(total - 1)),
            _ => RangeSpec::Ignore,
        },
    }
}

fn compress(request: &Request, response: &mut Response) {
    if response.status != 200 || response.header("content-encoding").is_some() {
        return;
    }
    let Some(content_type) = response.content_type.as_deref() else {
        return;
    };
    if !is_compressible(content_type) {
        return;
    }
    add_vary(response);
    if !accepts_gzip(request) {
        return;
    }

    let data = match &mut response.body {
        Body::Bytes(bytes) if (MIN_COMPRESS_SIZE..=MAX_COMPRESS_BYTES).contains(&bytes.len()) => mem::take(bytes),
        Body::File { file, offset: 0, len }
            if (MIN_COMPRESS_SIZE as u64..=MAX_COMPRESS_FILE).contains(len) =>
        {
            let mut data = Vec::with_capacity(*len as usize);
            if file.read_to_end(&mut data).is_err() || data.len() as u64 != *len {
                let _ = file.seek(SeekFrom::Start(0));
                return;
            }
            data
        }
        _ => return,
    };

    let packed = gzip::gzip(&data);
    if packed.len() >= data.len() {
        response.body = Body::Bytes(data);
        return;
    }

    response.body = Body::Bytes(packed);
    response.set_header("Content-Encoding", "gzip");
    response.remove_header("Accept-Ranges");
    if let Some(etag) = response.header("etag").and_then(gzip_etag) {
        response.set_header("ETag", etag);
    }
}

fn gzip_etag(etag: &str) -> Option<String> {
    let inner = etag.strip_suffix('"')?;
    Some(format!("{inner}-gzip\""))
}

fn is_compressible(content_type: &str) -> bool {
    content_type.starts_with("text/")
        || ["json", "javascript", "xml", "svg"].iter().any(|t| content_type.contains(t))
}

fn accepts_gzip(request: &Request) -> bool {
    let Some(header) = request.header("accept-encoding") else {
        return false;
    };
    header.split(',').any(|item| {
        let mut parts = item.split(';');
        let coding = parts.next().unwrap_or("").trim();
        let q = parts
            .find_map(|p| p.trim().strip_prefix("q="))
            .and_then(|q| q.trim().parse::<f32>().ok())
            .unwrap_or(1.0);
        q > 0.0 && ["gzip", "x-gzip", "*"].iter().any(|c| coding.eq_ignore_ascii_case(c))
    })
}

fn add_vary(response: &mut Response) {
    match response.header("vary") {
        Some(vary) if vary.to_ascii_lowercase().contains("accept-encoding") => {}
        Some(vary) => {
            let value = format!("{vary}, Accept-Encoding");
            response.set_header("Vary", value);
        }
        None => response.headers.push(("Vary".to_owned(), "Accept-Encoding".to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(header: &str, total: u64) -> Option<(u64, u64)> {
        match parse_range(header, total) {
            RangeSpec::Bytes(a, b) => Some((a, b)),
            RangeSpec::Unsatisfiable => Some((u64::MAX, u64::MAX)),
            RangeSpec::Ignore => None,
        }
    }

    #[test]
    fn not_modified_keeps_session_cookie() {
        let response = Response::with_text(200, "body")
            .with_header("Set-Cookie", "SID=abc")
            .with_header("Content-Disposition", "inline");
        let result = into_not_modified(response, Some("\"a\"".to_owned()));
        assert_eq!(result.status, 304);
        assert_eq!(result.header("set-cookie"), Some("SID=abc"));
        assert_eq!(result.header("content-disposition"), None);
    }

    #[test]
    fn ranges() {
        const UNSAT: Option<(u64, u64)> = Some((u64::MAX, u64::MAX));
        assert_eq!(range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(range("bytes=900-", 1000), Some((900, 999)));
        assert_eq!(range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(range("bytes=-5000", 1000), Some((0, 999)));
        assert_eq!(range("bytes=990-5000", 1000), Some((990, 999)));
        assert_eq!(range("BYTES=1-1", 1000), Some((1, 1)));
        assert_eq!(range("bytes=1000-", 1000), UNSAT);
        assert_eq!(range("bytes=-0", 1000), UNSAT);
        assert_eq!(range("bytes=5-1", 1000), None);
        assert_eq!(range("bytes=0-1,5-6", 1000), None);
        assert_eq!(range("items=0-1", 1000), None);
        assert_eq!(range("bytes=a-b", 1000), None);
    }

    #[test]
    fn etags() {
        assert_eq!(matching_etag("\"a\"", "\"a\"").as_deref(), Some("\"a\""));
        assert_eq!(matching_etag("W/\"a\", \"b\"", "\"a\"").as_deref(), Some("\"a\""));
        assert_eq!(matching_etag("\"a-gzip\"", "\"a\"").as_deref(), Some("\"a-gzip\""));
        assert_eq!(matching_etag("*", "\"a\"").as_deref(), Some("\"a\""));
        assert_eq!(matching_etag("\"b\"", "\"a\""), None);
    }
}
