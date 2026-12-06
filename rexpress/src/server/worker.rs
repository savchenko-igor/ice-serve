use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    io::{self, Read, Write},
    panic::{self, AssertUnwindSafe},
    path::Path,
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use mio::{Events, Interest, Poll, Token, net::TcpListener};

use super::{
    BUSY_RESPONSE, FIRST_CONNECTION_TOKEN, LISTENER, MAX_BODY_SIZE, MAX_READ_BUFFER, Next,
    SERVER_NAME, SESSION_CLEANUP_INTERVAL, STATIC_URL_PREFIX, Shared, WAKER,
    connection::{Connection, Flush, Permit, Source},
    allow_header, method_not_allowed, negotiate, not_found, run_handler, signal, static_files,
};
use crate::{
    http::{self, Body, Parse, Request, Response, Version},
    session,
};

pub(super) struct Worker {
    id: usize,
    shared: Arc<Shared>,
    poll: Poll,
    listener: Option<TcpListener>,
    connections: HashMap<Token, Connection>,
    next_token: usize,
    timers: BinaryHeap<Reverse<(Instant, Token)>>,
    shutdown_deadline: Option<Instant>,
    date_cache: RefCell<(u64, String)>,
}

impl Worker {
    pub fn new(id: usize, shared: Arc<Shared>, poll: Poll, listener: TcpListener) -> Self {
        Self {
            id,
            shared,
            poll,
            listener: Some(listener),
            connections: HashMap::new(),
            next_token: FIRST_CONNECTION_TOKEN,
            timers: BinaryHeap::new(),
            shutdown_deadline: None,
            date_cache: RefCell::new((0, String::new())),
        }
    }

    fn log(&self, message: &str) {
        eprintln!("[w{}] {message}", self.id);
    }

    pub fn run(mut self) {
        if let Some(hook) = &self.shared.worker_start
            && panic::catch_unwind(AssertUnwindSafe(|| hook(self.id))).is_err()
        {
            self.log("worker start hook panicked, the worker keeps running");
        }

        let mut events = Events::with_capacity(1024);
        let mut next_session_cleanup = Instant::now() + SESSION_CLEANUP_INTERVAL;

        loop {
            if signal::shutdown_requested() && self.shutdown_deadline.is_none() {
                self.begin_shutdown();
            }
            if let Some(deadline) = self.shutdown_deadline {
                if self.connections.is_empty() {
                    self.log("stopped");
                    return;
                }
                if Instant::now() >= deadline {
                    self.log(&format!("shutdown timeout, dropping {} connection(s)", self.connections.len()));
                    return;
                }
            }

            let mut wake_at = next_session_cleanup;
            if let Some(Reverse((at, _))) = self.timers.peek() {
                wake_at = wake_at.min(*at);
            }
            if let Some(deadline) = self.shutdown_deadline {
                wake_at = wake_at.min(deadline);
            }
            let timeout = wake_at.saturating_duration_since(Instant::now());

            if let Err(e) = self.poll.poll(&mut events, Some(timeout)) {
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                panic!("poll failed: {e}");
            }

            for event in events.iter() {
                match event.token() {
                    LISTENER => self.accept_connections(),
                    WAKER => {}
                    token => self.handle_connection(token),
                }
            }

            self.run_timers();

            if Instant::now() >= next_session_cleanup {
                if self.id == 0
                    && let Some(sessions) = &self.shared.sessions
                    && let Err(e) = sessions.store.cleanup_expired(session::now_secs())
                {
                    eprintln!("session store: cleanup failed: {e}");
                }
                next_session_cleanup = Instant::now() + SESSION_CLEANUP_INTERVAL;
            }
        }
    }

    fn begin_shutdown(&mut self) {
        self.log(&format!("shutdown: stop accepting, finishing {} connection(s)", self.connections.len()));

        for waker in &self.shared.wakers {
            let _ = waker.wake();
        }

        if let Some(mut listener) = self.listener.take() {
            let _ = self.poll.registry().deregister(&mut listener);
        }
        self.shutdown_deadline = Some(Instant::now() + self.shared.config.shutdown_timeout);

        let idle: Vec<Token> = self
            .connections
            .iter()
            .filter(|(_, conn)| conn.is_idle())
            .map(|(token, _)| *token)
            .collect();
        for token in idle {
            self.close(token);
        }
        for conn in self.connections.values_mut() {
            conn.close_after_write = true;
        }
    }

    fn accept_connections(&mut self) {
        loop {
            let Some(listener) = self.listener.as_ref() else {
                return;
            };
            match listener.accept() {
                Ok((mut stream, _addr)) => {
                    let config = &self.shared.config;
                    let Some(permit) = Permit::acquire(&self.shared.active_connections, config.max_connections) else {
                        let _ = stream.write(BUSY_RESPONSE);
                        continue;
                    };

                    let token = Token(self.next_token);
                    self.next_token += 1;

                    if self
                        .poll
                        .registry()
                        .register(&mut stream, token, Interest::READABLE | Interest::WRITABLE)
                        .is_ok()
                    {
                        let mut conn = Connection::new(stream, permit);
                        self.schedule(token, &mut conn);
                        self.connections.insert(token, conn);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    self.log(&format!("accept error: {e}"));
                    return;
                }
            }
        }
    }

    fn handle_connection(&mut self, token: Token) {
        let Some(mut conn) = self.connections.remove(&token) else {
            return;
        };
        match self.drive(&mut conn) {
            Next::Keep => {
                self.schedule(token, &mut conn);
                self.connections.insert(token, conn);
            }
            Next::Close => {
                let _ = self.poll.registry().deregister(&mut conn.stream);
            }
        }
    }

    fn close(&mut self, token: Token) {
        if let Some(mut conn) = self.connections.remove(&token) {
            let _ = self.poll.registry().deregister(&mut conn.stream);
        }
    }

    fn drive(&mut self, conn: &mut Connection) -> Next {
        if conn.lingering.is_some() {
            return conn.drain_linger();
        }
        if !conn.peer_closed && Self::read_available(conn).is_err() {
            return Next::Close;
        }

        loop {
            match conn.out.flush(&mut conn.stream, &mut conn.last_write) {
                Flush::Blocked => return Next::Keep,
                Flush::Error => return Next::Close,
                Flush::Done => {}
            }

            if conn.responding {
                conn.responding = false;
                conn.idle_since = Instant::now();
                if conn.close_after_write {
                    return conn.start_linger(self.shared.config.linger_timeout);
                }
            }

            match conn.parser.advance(&conn.read_buf, MAX_BODY_SIZE) {
                Parse::Incomplete => {
                    conn.request_started = if conn.read_buf.is_empty() {
                        None
                    } else {
                        conn.request_started.or(Some(Instant::now()))
                    };
                    if conn.peer_closed {
                        return Next::Close;
                    }
                    if self.shutdown_deadline.is_some() && conn.request_started.is_none() {
                        return Next::Close;
                    }
                    return Next::Keep;
                }
                Parse::ExpectContinue => {
                    conn.out.push(b"HTTP/1.1 100 Continue\r\n\r\n".to_vec());
                }
                Parse::Error(status) => {
                    conn.reset_request();
                    conn.close_after_write = true;
                    let response = Response::with_text(status, self.reason(status));
                    self.queue_response(conn, response, false, false, Version::Http11);
                }
                Parse::Complete(request, consumed) => {
                    conn.read_buf.drain(..consumed);
                    conn.request_started = None;

                    let keep_alive =
                        request.keep_alive() && !conn.close_after_write && self.shutdown_deadline.is_none();
                    if !keep_alive {
                        conn.close_after_write = true;
                    }
                    let head_only = request.method == "HEAD";
                    let version = request.version;

                    let response = self.dispatch(request);
                    self.queue_response(conn, response, keep_alive, head_only, version);
                }
            }
        }
    }

    fn read_available(conn: &mut Connection) -> Result<(), ()> {
        let mut chunk = [0u8; 16 * 1024];
        loop {
            match conn.stream.read(&mut chunk) {
                Ok(0) => {
                    conn.peer_closed = true;
                    return Ok(());
                }
                Ok(n) => {
                    conn.read_buf.extend_from_slice(&chunk[..n]);
                    if conn.read_buf.len() > MAX_READ_BUFFER {
                        return Err(());
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Err(()),
            }
        }
    }

    fn schedule(&mut self, token: Token, conn: &mut Connection) {
        let deadline = conn.deadline(&self.shared.config);
        if conn.timer_at.is_none_or(|at| deadline < at) {
            self.timers.push(Reverse((deadline, token)));
            conn.timer_at = Some(deadline);
        }
    }

    fn run_timers(&mut self) {
        let now = Instant::now();
        while let Some(&Reverse((at, token))) = self.timers.peek() {
            if at > now {
                break;
            }
            self.timers.pop();

            let Some(conn) = self.connections.get_mut(&token) else {
                continue;
            };
            if conn.timer_at != Some(at) {
                continue;
            }
            conn.timer_at = None;

            let deadline = conn.deadline(&self.shared.config);
            if deadline > now {
                self.timers.push(Reverse((deadline, token)));
                conn.timer_at = Some(deadline);
                continue;
            }

            let Some(mut conn) = self.connections.remove(&token) else {
                continue;
            };
            match self.on_timeout(&mut conn) {
                Next::Keep => {
                    self.schedule(token, &mut conn);
                    self.connections.insert(token, conn);
                }
                Next::Close => {
                    let _ = self.poll.registry().deregister(&mut conn.stream);
                }
            }
        }
    }

    fn on_timeout(&mut self, conn: &mut Connection) -> Next {
        if conn.lingering.is_some() || !conn.out.is_empty() {
            return Next::Close;
        }
        if conn.request_started.is_some() {
            conn.reset_request();
            conn.close_after_write = true;
            let response = Response::with_text(408, self.reason(408));
            self.queue_response(conn, response, false, false, Version::Http11);
            return self.drive(conn);
        }
        Next::Close
    }

    fn dispatch(&self, mut request: Request) -> Response {
        request.worker = self.id;
        let response = self.route(&mut request);
        negotiate::finalize(&request, response)
    }

    fn route(&self, request: &mut Request) -> Response {
        if request.method == "OPTIONS" {
            return self.options(request);
        }

        if let Some(methods) = self.shared.routes.get(request.path.as_str()) {
            let handler = methods.get(request.method.as_str()).or_else(|| {
                if request.method == "HEAD" { methods.get("GET") } else { None }
            });
            let Some(handler) = handler else {
                return method_not_allowed(allow_header(methods.keys().map(String::as_str)));
            };
            return run_handler(handler, request, self.shared.sessions.as_ref());
        }

        if let Some((dir, rest)) = self.static_target(&request.path) {
            return match request.method.as_str() {
                "GET" | "HEAD" => static_files::serve(dir, rest),
                _ => method_not_allowed("GET, HEAD, OPTIONS".to_owned()),
            };
        }

        not_found(self.shared.static_dir.as_deref())
    }

    fn options(&self, request: &Request) -> Response {
        let routes = &self.shared.routes;
        let allow = if request.path == "*" {
            let all = routes.values().flat_map(|m| m.keys().map(String::as_str));
            allow_header(all.chain(["GET"]))
        } else if let Some(methods) = routes.get(request.path.as_str()) {
            allow_header(methods.keys().map(String::as_str))
        } else if self.static_target(&request.path).is_some() {
            "GET, HEAD, OPTIONS".to_owned()
        } else {
            return not_found(self.shared.static_dir.as_deref());
        };
        Response::with_status(204).with_header("Allow", allow)
    }

    fn static_target<'a>(&'a self, path: &'a str) -> Option<(&'a Path, &'a str)> {
        let dir = self.shared.static_dir.as_deref()?;
        Some((dir, path.strip_prefix(STATIC_URL_PREFIX)?))
    }

    fn queue_response(
        &self,
        conn: &mut Connection,
        response: Response,
        mut keep_alive: bool,
        head_only: bool,
        version: Version,
    ) {
        let Response { status, content_type, headers, body } = response;

        let bodyless = status < 200 || status == 204 || status == 304;
        let framing = if bodyless {
            Framing::None
        } else {
            match &body {
                Body::Empty => Framing::Length(0),
                Body::Bytes(bytes) => Framing::Length(bytes.len() as u64),
                Body::File { len, .. } => Framing::Length(*len),
                Body::Stream(_) if version == Version::Http11 => Framing::Chunked,
                Body::Stream(_) => Framing::UntilClose,
            }
        };
        if matches!(framing, Framing::UntilClose) {
            keep_alive = false;
            conn.close_after_write = true;
        }

        let mut head = Vec::with_capacity(256);
        let _ = write!(
            head,
            "HTTP/1.1 {status} {}\r\nDate: {}\r\nServer: {SERVER_NAME}\r\n",
            self.reason(status),
            self.http_date()
        );
        if let (Some(content_type), false) = (content_type, bodyless) {
            let _ = write!(head, "Content-Type: {content_type}\r\n");
        }
        match framing {
            Framing::Length(len) => {
                let _ = write!(head, "Content-Length: {len}\r\n");
            }
            Framing::Chunked => head.extend_from_slice(b"Transfer-Encoding: chunked\r\n"),
            Framing::None | Framing::UntilClose => {}
        }
        if keep_alive {
            let _ = write!(
                head,
                "Connection: keep-alive\r\nKeep-Alive: timeout={}\r\n",
                self.shared.config.keep_alive_timeout.as_secs()
            );
        } else {
            head.extend_from_slice(b"Connection: close\r\n");
        }
        for (name, value) in &headers {
            if name.contains(['\r', '\n']) || value.contains(['\r', '\n']) {
                self.log(&format!("dropping header {name:?} with CR/LF"));
                continue;
            }
            let _ = write!(head, "{name}: {value}\r\n");
        }
        head.extend_from_slice(b"\r\n");
        conn.out.push(head);

        if !head_only && !bodyless {
            match body {
                Body::Empty => {}
                Body::Bytes(bytes) => conn.out.push(bytes),
                Body::File { file, offset, len } => conn.out.set_source(Source::file(file, offset, len)),
                Body::Stream(iter) => conn.out.set_source(Source::Stream {
                    iter,
                    chunked: matches!(framing, Framing::Chunked),
                }),
            }
        }

        conn.responding = true;
        conn.last_write = Instant::now();
    }

    fn reason(&self, code: u16) -> &'static str {
        self.shared.statuses.get(&code).copied().unwrap_or("Unknown")
    }

    fn http_date(&self) -> String {
        let now = SystemTime::now();
        let secs = now.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let mut cache = self.date_cache.borrow_mut();
        if cache.0 != secs {
            *cache = (secs, http::format_http_date(now));
        }
        cache.1.clone()
    }
}

enum Framing {
    None,
    Length(u64),
    Chunked,
    UntilClose,
}
