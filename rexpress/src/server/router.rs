use std::path::Path;

use super::{STATIC_URL_PREFIX, Shared, allow_header, method_not_allowed, negotiate, not_found, respond, static_files};
use crate::{
    http::{Request, Response},
    websocket,
};

impl Shared {
    pub(super) fn dispatch(&self, worker: usize, mut request: Request) -> Response {
        request.worker = worker;
        let terminal = |req: &mut Request, res: &mut Response| {
            self.route(req, res);
            negotiate::finalize(req, res);
        };
        let mut response = respond(&self.middleware, &mut request, self.sessions.as_ref(), &terminal);
        negotiate::finalize(&request, &mut response);
        response
    }

    fn route(&self, request: &mut Request, res: &mut Response) {
        if request.method == "OPTIONS" {
            return res.adopt(self.options(request));
        }

        if let Some(handler) = self.websockets.get(request.path.as_str()) {
            return match request.method.as_str() {
                "GET" => websocket::handshake(request, res, handler),
                _ => res.adopt(method_not_allowed("GET, OPTIONS".to_owned())),
            };
        }

        if let Some(methods) = self.routes.get(request.path.as_str()) {
            let handler = methods.get(request.method.as_str()).or_else(|| {
                if request.method == "HEAD" { methods.get("GET") } else { None }
            });
            let Some(handler) = handler else {
                return res.adopt(method_not_allowed(allow_header(methods.keys().map(String::as_str))));
            };
            return handler(request, res);
        }

        if let Some((dir, rest)) = self.static_target(&request.path) {
            return res.adopt(match request.method.as_str() {
                "GET" | "HEAD" => static_files::serve(dir, rest),
                _ => method_not_allowed("GET, HEAD, OPTIONS".to_owned()),
            });
        }

        res.adopt(not_found(self.static_dir.as_deref()));
    }

    fn options(&self, request: &Request) -> Response {
        let allow = if request.path == "*" {
            let all = self.routes.values().flat_map(|m| m.keys().map(String::as_str));
            allow_header(all.chain(["GET"]))
        } else if self.websockets.contains_key(request.path.as_str()) {
            "GET, OPTIONS".to_owned()
        } else if let Some(methods) = self.routes.get(request.path.as_str()) {
            allow_header(methods.keys().map(String::as_str))
        } else if self.static_target(&request.path).is_some() {
            "GET, HEAD, OPTIONS".to_owned()
        } else {
            return not_found(self.static_dir.as_deref());
        };
        Response::with_status(204).with_header("Allow", allow)
    }

    fn static_target<'a>(&'a self, path: &'a str) -> Option<(&'a Path, &'a str)> {
        let dir = self.static_dir.as_deref()?;
        Some((dir, path.strip_prefix(STATIC_URL_PREFIX)?))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use crate::{
        HttpServer,
        http::{Body, Parse, Request, RequestParser, Response},
        test_support::static_fixture,
    };

    use super::Shared;

    type Seen = Arc<Mutex<Vec<(String, String, u16)>>>;

    fn server() -> (Shared, Seen) {
        let seen: Seen = Arc::default();
        let log = Arc::clone(&seen);

        let mut server = HttpServer::new("127.0.0.1:0");
        server.set_static_directory(static_fixture());
        server.use_middleware("/", move |req, res, next| {
            res.set_header("X-Middleware", "yes");
            next.run(req, res);
            log.lock().unwrap().push((req.method.clone(), req.path.clone(), res.status_code()));
        });
        server.use_middleware("/early", |_req, res, _next| res.text("early ".repeat(200)));
        server.use_middleware("/static/private", |_req, res, _next| res.status(403).text("forbidden"));
        server.register_handler("GET", "/hello", |_req, res| res.text("hello"));
        (server.into_shared(Vec::new()), seen)
    }

    fn request(head: &str) -> Request {
        let raw = format!("{head}\r\nHost: h\r\n\r\n");
        match RequestParser::default().advance(raw.as_bytes(), 1024) {
            Parse::Complete(request, _) => request,
            _ => unreachable!(),
        }
    }

    fn get(shared: &Shared, head: &str) -> Response {
        shared.dispatch(0, request(head))
    }

    #[test]
    fn middleware_header_stays_on_404_and_405() {
        let (shared, _) = server();

        let missing = get(&shared, "GET /missing HTTP/1.1");
        assert_eq!((missing.status, missing.header("x-middleware")), (404, Some("yes")));

        let wrong_method = get(&shared, "POST /hello HTTP/1.1");
        assert_eq!(wrong_method.status, 405);
        assert_eq!(wrong_method.header("x-middleware"), Some("yes"));
        assert_eq!(wrong_method.header("allow"), Some("GET, HEAD, OPTIONS"));
    }

    #[test]
    fn middleware_runs_for_static_files_and_options() {
        let (shared, seen) = server();

        let css = get(&shared, "GET /static/style.css HTTP/1.1");
        assert_eq!((css.status, css.content_type.as_deref()), (200, Some("text/css; charset=utf-8")));
        assert_eq!(get(&shared, "OPTIONS /hello HTTP/1.1").status, 204);

        let seen = seen.lock().unwrap();
        assert_eq!(seen[0], ("GET".to_owned(), "/static/style.css".to_owned(), 200));
        assert_eq!(seen[1], ("OPTIONS".to_owned(), "/hello".to_owned(), 204));
    }

    #[test]
    fn middleware_sees_final_status_after_next() {
        let (shared, seen) = server();

        let first = get(&shared, "GET /static/index.html HTTP/1.1");
        let etag = first.header("etag").unwrap().to_owned();
        let cached = get(&shared, &format!("GET /static/index.html HTTP/1.1\r\nIf-None-Match: {etag}"));
        let ranged = get(&shared, "GET /static/index.html HTTP/1.1\r\nRange: bytes=0-4");
        assert_eq!((cached.status, ranged.status), (304, 206));

        let statuses: Vec<u16> = seen.lock().unwrap().iter().map(|(_, _, status)| *status).collect();
        assert_eq!(statuses, [200, 304, 206]);
    }

    #[test]
    fn protected_static_files_cannot_be_reached_by_another_spelling() {
        let (shared, _) = server();

        for path in ["/static/private/plan.txt", "/static/%70rivate/plan.txt", "/static//private//plan.txt"] {
            let response = get(&shared, &format!("GET {path} HTTP/1.1"));
            assert_eq!(response.status, 403, "{path}");
        }
        assert_eq!(get(&shared, "GET /static/%2570rivate/plan.txt HTTP/1.1").status, 404);
    }

    fn websocket_server() -> Shared {
        let mut server = HttpServer::new("127.0.0.1:0");
        server.use_middleware("/private", |req, res, next| match req.header("x-token") {
            Some("secret") => {
                req.locals.insert("user".to_owned(), "alice".to_owned());
                next.run(req, res);
            }
            _ => res.status(401).text("log in first"),
        });
        server.register_websocket("/ws", |_ws, _event| {});
        server.register_websocket("/private/ws", |_ws, _event| {});
        server.into_shared(Vec::new())
    }

    const HANDSHAKE: &str = "Upgrade: websocket\r\nConnection: keep-alive, Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==";

    #[test]
    fn websocket_handshake_is_accepted() {
        let shared = websocket_server();
        let response = get(&shared, &format!("GET /ws HTTP/1.1\r\n{HANDSHAKE}"));
        assert_eq!(response.status, 101);
        assert_eq!(response.header("upgrade"), Some("websocket"));
        assert_eq!(response.header("sec-websocket-accept"), Some("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
        assert!(response.upgrade.is_some());
    }

    #[test]
    fn websocket_path_rejects_plain_requests() {
        let shared = websocket_server();

        let plain = get(&shared, "GET /ws HTTP/1.1");
        assert_eq!((plain.status, plain.upgrade.is_some()), (426, false));

        let old_version = get(&shared, &format!("GET /ws HTTP/1.1\r\n{}", HANDSHAKE.replace(": 13", ": 8")));
        assert_eq!(old_version.header("sec-websocket-version"), Some("13"));

        let post = get(&shared, &format!("POST /ws HTTP/1.1\r\n{HANDSHAKE}"));
        assert_eq!((post.status, post.header("allow")), (405, Some("GET, OPTIONS")));
    }

    #[test]
    fn middleware_guards_the_websocket_handshake() {
        let shared = websocket_server();

        let denied = get(&shared, &format!("GET /private/ws HTTP/1.1\r\n{HANDSHAKE}"));
        assert_eq!((denied.status, denied.upgrade.is_some()), (401, false));

        let allowed = get(&shared, &format!("GET /private/ws HTTP/1.1\r\nX-Token: secret\r\n{HANDSHAKE}"));
        assert_eq!(allowed.status, 101);
        assert!(allowed.upgrade.is_some());
    }

    #[test]
    fn response_from_middleware_is_finalized_too() {
        let (shared, _) = server();

        let response = get(&shared, "GET /early/page HTTP/1.1\r\nAccept-Encoding: gzip");
        assert_eq!(response.status, 200);
        assert_eq!(response.header("content-encoding"), Some("gzip"));
        assert!(matches!(response.body, Body::Bytes(ref b) if b.len() < 1000));
    }
}
