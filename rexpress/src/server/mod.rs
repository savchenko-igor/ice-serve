mod connection;
mod listener;
mod negotiate;
mod router;
mod signal;
mod static_files;
mod worker;

use std::{
    collections::{BTreeSet, HashMap},
    fs,
    net::SocketAddr,
    num::NonZeroUsize,
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, AtomicUsize},
    },
    thread,
    time::Duration,
};

use mio::{Interest, Poll, Token, Waker};

use crate::{
    http::{Request, Response},
    middleware::{Middleware, Next},
    session::{CookieUpdate, SESSION_COOKIE, SessionStore, Sessions},
    websocket::{self, Event, WebSocket},
};
use worker::Worker;

const STATIC_URL_PREFIX: &str = "/static/";

const LISTENER: Token = Token(0);
const WAKER: Token = Token(1);
const FIRST_CONNECTION_TOKEN: usize = 2;

const MAX_BODY_SIZE: usize = 1024 * 1024;

const MAX_READ_BUFFER: usize = 2 * MAX_BODY_SIZE;

const SESSION_CLEANUP_INTERVAL: Duration = Duration::from_secs(60);

const WEBSOCKET_PING_INTERVAL: Duration = Duration::from_secs(30);

const MAX_WEBSOCKET_BACKLOG: usize = 16 * 1024 * 1024;

const SERVER_NAME: &str = "rexpress";

const BUSY_RESPONSE: &[u8] =
    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nRetry-After: 1\r\nConnection: close\r\n\r\n";

type Handler = Box<dyn Fn(&mut Request, &mut Response) + Send + Sync>;

type Routes = HashMap<String, HashMap<String, Handler>>;

type WorkerHook = Box<dyn Fn(usize) + Send + Sync>;

struct Config {
    keep_alive_timeout: Duration,
    header_timeout: Duration,
    request_timeout: Duration,
    write_timeout: Duration,
    linger_timeout: Duration,
    shutdown_timeout: Duration,
    max_connections: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            keep_alive_timeout: Duration::from_secs(5),
            header_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
            write_timeout: Duration::from_secs(30),
            linger_timeout: Duration::from_secs(2),
            shutdown_timeout: Duration::from_secs(10),
            max_connections: 1000,
        }
    }
}

enum Flow {
    Keep,
    Close,
}

struct Shared {
    config: Config,
    statuses: HashMap<u16, &'static str>,
    routes: Routes,
    websockets: HashMap<String, websocket::Handler>,
    middleware: Vec<Middleware>,
    static_dir: Option<Arc<Path>>,
    sessions: Option<Arc<Sessions>>,
    active_connections: Arc<AtomicUsize>,
    next_socket_id: AtomicU64,
    outboxes: Vec<Mutex<Vec<Outgoing>>>,
    wakers: Vec<Waker>,
    worker_start: Option<WorkerHook>,
}

struct Outgoing {
    path: String,
    message: websocket::Message,
}

impl Shared {
    fn broadcast(&self, path: &str, message: &websocket::Message) {
        for (outbox, waker) in self.outboxes.iter().zip(&self.wakers) {
            outbox
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(Outgoing { path: path.to_owned(), message: message.clone() });
            let _ = waker.wake();
        }
    }
}

pub struct HttpServer {
    addr: SocketAddr,
    workers: usize,
    config: Config,
    statuses: HashMap<u16, &'static str>,
    routes: Routes,
    websockets: HashMap<String, websocket::Handler>,
    middleware: Vec<Middleware>,
    static_dir: Option<PathBuf>,
    sessions: Option<Sessions>,
    worker_start: Option<WorkerHook>,
}

impl HttpServer {
    pub fn new(addr: &str) -> Self {
        let addr = addr
            .parse()
            .unwrap_or_else(|e| panic!("invalid listen address {addr:?}: {e}"));

        let statuses = HashMap::from([
            (100, "Continue"),
            (200, "OK"),
            (204, "No Content"),
            (206, "Partial Content"),
            (303, "See Other"),
            (304, "Not Modified"),
            (400, "Bad Request"),
            (401, "Unauthorized"),
            (404, "Not Found"),
            (405, "Method Not Allowed"),
            (408, "Request Timeout"),
            (413, "Payload Too Large"),
            (416, "Range Not Satisfiable"),
            (417, "Expectation Failed"),
            (431, "Request Header Fields Too Large"),
            (500, "Internal Server Error"),
            (501, "Not Implemented"),
            (503, "Service Unavailable"),
            (505, "HTTP Version Not Supported"),
        ]);

        Self {
            addr,
            workers: 1,
            config: Config::default(),
            statuses,
            routes: HashMap::new(),
            websockets: HashMap::new(),
            middleware: Vec::new(),
            static_dir: None,
            sessions: None,
            worker_start: None,
        }
    }

    pub fn available_cores() -> usize {
        thread::available_parallelism().map(NonZeroUsize::get).unwrap_or(1)
    }

    pub fn set_workers(&mut self, workers: usize) {
        self.workers = workers.max(1);
    }

    pub fn set_keep_alive_timeout(&mut self, secs: u64) {
        self.config.keep_alive_timeout = Duration::from_secs(secs);
    }

    pub fn set_header_timeout(&mut self, secs: u64) {
        self.config.header_timeout = Duration::from_secs(secs);
    }

    pub fn set_request_timeout(&mut self, secs: u64) {
        self.config.request_timeout = Duration::from_secs(secs);
    }

    pub fn set_write_timeout(&mut self, secs: u64) {
        self.config.write_timeout = Duration::from_secs(secs);
    }

    pub fn set_max_connections(&mut self, max: usize) {
        self.config.max_connections = max;
    }

    pub fn set_shutdown_timeout(&mut self, secs: u64) {
        self.config.shutdown_timeout = Duration::from_secs(secs);
    }

    pub fn enable_sessions<S: SessionStore + 'static>(&mut self, store: S, ttl_secs: u64) {
        self.sessions = Some(Sessions { store: Box::new(store), ttl_secs });
    }

    pub fn on_worker_start<F>(&mut self, hook: F)
    where
        F: Fn(usize) + Send + Sync + 'static,
    {
        self.worker_start = Some(Box::new(hook));
    }

    pub fn use_middleware<F>(&mut self, prefix: &str, middleware: F)
    where
        F: Fn(&mut Request, &mut Response, Next<'_>) + Send + Sync + 'static,
    {
        self.middleware.push(Middleware::new(prefix, Box::new(middleware)));
    }

    pub fn register_handler<F>(&mut self, method: &str, path: &str, handler: F)
    where
        F: Fn(&mut Request, &mut Response) + Send + Sync + 'static,
    {
        self.routes
            .entry(path.to_owned())
            .or_default()
            .insert(method.to_owned(), Box::new(handler));
    }

    pub fn register_websocket<F>(&mut self, path: &str, handler: F)
    where
        F: Fn(&mut WebSocket<'_>, Event) + Send + Sync + 'static,
    {
        self.websockets.insert(path.to_owned(), Arc::new(handler));
    }

    pub fn set_static_directory(&mut self, dir: impl AsRef<Path>) {
        let dir = dir.as_ref();
        let resolved = fs::canonicalize(dir).unwrap_or_else(|e| {
            let cwd = std::env::current_dir()
                .map(|d| d.display().to_string())
                .unwrap_or_else(|_| "?".to_owned());
            panic!("static directory {} not found (current directory: {cwd}): {e}", dir.display())
        });
        if !resolved.is_dir() {
            panic!("static directory {} is not a directory", resolved.display());
        }
        self.static_dir = Some(resolved);
    }

    fn into_shared(self, wakers: Vec<Waker>) -> Shared {
        Shared {
            config: self.config,
            statuses: self.statuses,
            routes: self.routes,
            websockets: self.websockets,
            middleware: self.middleware,
            static_dir: self.static_dir.map(Arc::from),
            sessions: self.sessions.map(Arc::new),
            active_connections: Arc::new(AtomicUsize::new(0)),
            next_socket_id: AtomicU64::new(1),
            outboxes: wakers.iter().map(|_| Mutex::default()).collect(),
            wakers,
            worker_start: self.worker_start,
        }
    }

    pub fn handle_incoming_connections(self) {
        signal::install();

        let mut workers = self.workers;
        if workers > 1 && !listener::REUSEPORT_SUPPORTED {
            eprintln!("SO_REUSEPORT is not supported on this platform, running 1 worker");
            workers = 1;
        }

        let mut loops = Vec::with_capacity(workers);
        let mut wakers = Vec::with_capacity(workers);
        for _ in 0..workers {
            let poll = Poll::new().expect("cannot create poll");
            let mut listener = listener::bind(self.addr, workers > 1)
                .unwrap_or_else(|e| panic!("cannot listen on {}: {e}", self.addr));
            poll.registry()
                .register(&mut listener, LISTENER, Interest::READABLE)
                .expect("cannot register listener");
            wakers.push(Waker::new(poll.registry(), WAKER).expect("cannot create waker"));
            loops.push((poll, listener));
        }

        let addr = self.addr;
        let shared = Arc::new(self.into_shared(wakers));

        eprintln!(
            "listening on http://{addr} with {workers} worker(s){}",
            if workers > 1 { " (SO_REUSEPORT)" } else { "" }
        );
        match &shared.static_dir {
            Some(dir) => eprintln!("static files: {} -> {STATIC_URL_PREFIX}", dir.display()),
            None => eprintln!("static files: off (see set_static_directory)"),
        }

        let mut loops = loops.into_iter().enumerate();
        let (_, (main_poll, main_listener)) = loops.next().expect("at least one worker");

        let threads: Vec<_> = loops
            .map(|(id, (poll, listener))| {
                let shared = Arc::clone(&shared);
                thread::Builder::new()
                    .name(format!("worker-{id}"))
                    .spawn(move || Worker::new(id, shared, poll, listener).run())
                    .expect("cannot spawn worker thread")
            })
            .collect();

        Worker::new(0, Arc::clone(&shared), main_poll, main_listener).run();

        for thread in threads {
            if thread.join().is_err() {
                eprintln!("a worker thread panicked");
            }
        }
        eprintln!("all workers stopped, bye");
    }
}

fn respond(
    middleware: &[Middleware],
    request: &mut Request,
    sessions: Option<&Arc<Sessions>>,
    terminal: &dyn Fn(&mut Request, &mut Response),
) -> Response {
    request.sessions = sessions.cloned();

    let mut response = Response::new();
    let chain = AssertUnwindSafe(|| Next::new(middleware, terminal).run(request, &mut response));
    if panic::catch_unwind(chain).is_err() {
        eprintln!("{} {} panicked -> 500", request.method, request.path);
        response = Response::with_json(500, r#"{"error":"internal server error"}"#);
    }

    if let Some(cookie) = session_cookie(request) {
        response.headers.push(("Set-Cookie".to_owned(), cookie));
    }
    response
}

fn session_cookie(request: &Request) -> Option<String> {
    let ttl = request.sessions.as_ref()?.ttl_secs;
    match request.cookie_update {
        CookieUpdate::Keep => None,
        CookieUpdate::Set => {
            let id = request.session.as_ref()?.id();
            Some(format!("{SESSION_COOKIE}={id}; Path=/; Max-Age={ttl}; HttpOnly; SameSite=Lax"))
        }
        CookieUpdate::Clear => Some(format!("{SESSION_COOKIE}=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax")),
    }
}

fn allow_header<'a>(methods: impl Iterator<Item = &'a str>) -> String {
    let mut set: BTreeSet<&str> = methods.collect();
    if set.contains("GET") {
        set.insert("HEAD");
    }
    set.insert("OPTIONS");
    set.into_iter().collect::<Vec<_>>().join(", ")
}

fn method_not_allowed(allow: String) -> Response {
    Response::with_text(405, "Method Not Allowed").with_header("Allow", allow)
}

fn not_found(static_dir: Option<&Path>) -> Response {
    let page = static_dir.and_then(|dir| fs::read_to_string(dir.join("404.html")).ok());
    Response::with_html(404, page.unwrap_or_else(|| "<!doctype html><h1>404 Not Found</h1>".to_owned()))
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, mem, sync::Mutex};

    use super::*;
    use crate::{
        http::{Body, Parse, RequestParser},
        session::{Session, StoreError, now_secs},
    };

    const ID: &str = "0123456789abcdef0123456789abcdef";

    #[derive(Default)]
    struct Log {
        calls: Vec<&'static str>,
        saved: Option<Session>,
    }

    struct Recorder {
        log: Arc<Mutex<Log>>,
        stored: Option<Session>,
        fail_on: Option<&'static str>,
    }

    impl Recorder {
        fn record(&self, call: &'static str) -> Result<(), StoreError> {
            self.log.lock().unwrap().calls.push(call);
            if self.fail_on == Some(call) { Err("store is down".into()) } else { Ok(()) }
        }
    }

    impl SessionStore for Recorder {
        fn load(&self, _id: &str) -> Result<Option<Session>, StoreError> {
            self.record("load")?;
            Ok(self.stored.clone())
        }

        fn save(&self, session: &Session) -> Result<(), StoreError> {
            self.record("save")?;
            self.log.lock().unwrap().saved = Some(session.clone());
            Ok(())
        }

        fn touch(&self, _session: &Session) -> Result<(), StoreError> {
            self.record("touch")
        }

        fn remove(&self, _id: &str) -> Result<(), StoreError> {
            self.record("remove")
        }

        fn cleanup_expired(&self, _now: u64) -> Result<(), StoreError> {
            self.record("cleanup")
        }
    }

    fn stored(expires_in: i64) -> Option<Session> {
        let data = HashMap::from([("user".to_owned(), "alice".to_owned())]);
        Some(Session::from_parts(ID.to_owned(), data, now_secs().saturating_add_signed(expires_in)))
    }

    fn request(raw: &[u8]) -> Request {
        match RequestParser::default().advance(raw, 1024) {
            Parse::Complete(request, _) => request,
            _ => unreachable!(),
        }
    }

    fn run<F>(stored: Option<Session>, fail_on: Option<&'static str>, handler: F) -> (Response, Log)
    where
        F: Fn(&mut Request, &mut Response) + Send + Sync + 'static,
    {
        let mut request = request(format!("GET / HTTP/1.1\r\nHost: h\r\nCookie: SID={ID}\r\n\r\n").as_bytes());
        let log = Arc::new(Mutex::new(Log::default()));
        let store = Recorder { log: Arc::clone(&log), stored, fail_on };
        let sessions = Arc::new(Sessions { store: Box::new(store), ttl_secs: 100 });
        let handler: Handler = Box::new(handler);
        let response = respond(&[], &mut request, Some(&sessions), &handler);
        let log = mem::take(&mut *log.lock().unwrap());
        (response, log)
    }

    #[test]
    fn handler_without_body_sends_empty_200() {
        let (response, _) = run(None, None, |_req, _res| {});
        assert_eq!(response.status, 200);
        assert!(matches!(response.body, Body::Empty));
    }

    #[test]
    fn panicking_handler_gets_500() {
        let (response, _) = run(None, None, |_req, res| {
            res.text("partial");
            panic!("boom");
        });
        assert_eq!(response.status, 500);
    }

    #[test]
    fn store_is_not_called_unless_the_handler_asks() {
        let (response, log) = run(stored(90), None, |_req, res| res.text("ok"));
        assert!(log.calls.is_empty());
        assert_eq!(response.header("set-cookie"), None);
    }

    #[test]
    fn fresh_session_is_loaded_without_writes() {
        let (response, log) = run(stored(90), None, |req, res| {
            let user = req.existing_session().unwrap().unwrap().get("user").unwrap().to_owned();
            res.text(user);
        });
        assert!(matches!(&response.body, Body::Bytes(b) if b == b"alice"));
        assert_eq!(log.calls, ["load"]);
        assert_eq!(response.header("set-cookie"), None);
    }

    #[test]
    fn session_past_half_ttl_is_extended_with_touch() {
        let (response, log) = run(stored(40), None, |req, res| {
            let _ = req.existing_session().unwrap();
            res.text("ok");
        });
        assert_eq!(log.calls, ["load", "touch"]);
        assert!(response.header("set-cookie").unwrap().contains("Max-Age=100"));
    }

    #[test]
    fn set_writes_several_values_in_one_save() {
        let (response, log) = run(None, None, |req, res| {
            req.session().unwrap().set([("theme", "dark"), ("lang", "en")]).unwrap();
            res.text("ok");
        });
        assert_eq!(log.calls, ["load", "save"]);
        let saved = log.saved.unwrap();
        assert_eq!((saved.get("theme"), saved.get("lang")), (Some("dark"), Some("en")));
        assert!(response.header("set-cookie").unwrap().contains(saved.id()));
    }

    #[test]
    fn load_error_reaches_the_handler() {
        let (response, log) = run(stored(90), Some("load"), |req, res| match req.session() {
            Ok(_) => res.text("loaded"),
            Err(e) => res.status(418).text(e.to_string()),
        });
        assert_eq!(response.status, 418);
        assert_eq!(log.calls, ["load"]);
    }

    #[test]
    fn failed_set_keeps_old_values_and_reaches_the_handler() {
        let (response, log) = run(stored(90), Some("save"), |req, res| {
            let mut session = req.session().unwrap();
            let result = session.set(("user", "bob"));
            let user = session.get("user").unwrap_or_default().to_owned();
            res.status(if result.is_ok() { 200 } else { 418 }).text(user);
        });
        assert_eq!(response.status, 418);
        assert!(matches!(&response.body, Body::Bytes(b) if b == b"alice"));
        assert_eq!(log.calls, ["load", "save"]);
        assert_eq!(response.header("set-cookie"), None);
    }

    #[test]
    fn regenerate_saves_new_id_before_removing_old() {
        let (response, log) = run(stored(90), None, |req, res| {
            req.existing_session().unwrap().unwrap().regenerate_id().unwrap();
            res.text("ok");
        });
        assert_eq!(log.calls, ["load", "save", "remove"]);
        let cookie = response.header("set-cookie").unwrap();
        assert!(!cookie.contains(ID) && cookie.contains(log.saved.unwrap().id()));
    }

    #[test]
    fn destroy_removes_session_and_clears_cookie() {
        let (response, log) = run(stored(90), None, |req, res| {
            req.existing_session().unwrap().unwrap().destroy().unwrap();
            res.text("ok");
        });
        assert_eq!(log.calls, ["load", "remove"]);
        assert!(response.header("set-cookie").unwrap().contains("Max-Age=0"));
    }

    #[test]
    fn expired_session_is_removed_on_load() {
        let (response, log) = run(stored(-1), None, |req, res| {
            let found = req.existing_session().unwrap().is_some();
            res.status(if found { 500 } else { 200 }).text("ok");
        });
        assert_eq!(response.status, 200);
        assert_eq!(log.calls, ["load", "remove"]);
    }

    #[test]
    fn session_without_enable_sessions_is_an_error() {
        let mut request = request(b"GET / HTTP/1.1\r\nHost: h\r\n\r\n");
        let handler: Handler = Box::new(|req, res| match req.session() {
            Ok(_) => res.text("session"),
            Err(e) => res.status(418).text(e.to_string()),
        });
        assert_eq!(respond(&[], &mut request, None, &handler).status, 418);
    }
}
