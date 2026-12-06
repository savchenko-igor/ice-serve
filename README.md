# rexpress

A lightweight multithreaded HTTP/1.1 and WebSocket server for Rust in the Node.js style, built
on [mio](https://crates.io/crates/mio) and [tungstenite](https://crates.io/crates/tungstenite).
The HTTP parser, gzip, JSON and sessions are part of the library.

## Highlights

- **Node.js-style handlers.** A route is a closure that gets the request and the response,
  `|req, res|`, like `(req, res) => ...` in Express. The response sends text, HTML, JSON, a
  buffer, a byte array, a file by its path or a stream.
- **Monolithic build.** Your handlers and the server with HTTP, WebSocket, static file serving,
  gzip, sessions and JSON compile into one native binary, and the library's only direct
  dependencies are mio and tungstenite, with no async runtime. Static files and the frontend bundle stay on disk and are read from the directory you
  configure. The `react-ssr` example links V8 into the same binary and renders React inside
  the server process: Node.js is used to build the frontend bundle, the running server does
  not need it.

| Express (Node.js) | rexpress |
|---|---|
| `app.get("/", (req, res) => res.send("Hi"))` | `server.register_handler("GET", "/", \|_req, res\| res.send("Hi"))` |
| `res.status(201).json(body)` | `res.status(201).json(body)` |
| `res.sendFile(path)` | `res.send_file(path)` |
| `app.use("/account", (req, res, next) => ...)` | `server.use_middleware("/account", \|req, res, next\| ...)` |
| `app.use("/static", express.static("public"))` | `server.set_static_directory("public")` |
| `req.session` with `express-session` | `req.session()` after `server.enable_sessions(MemorySessionStore::new(), ttl_secs)` |
| `cluster` module, one process per core | `server.set_workers(HttpServer::available_cores())`, one thread per core |
| `app.listen(8080)` | `HttpServer::new("0.0.0.0:8080")`, then `server.handle_incoming_connections()` |

Handlers are synchronous: a handler fills in `res` and returns, and then rexpress sends the
response.

## Features

- Multi-core mode: one worker thread per CPU core, each with its own event loop and
  `SO_REUSEPORT` socket
- Keep-alive, pipelining, chunked bodies in both directions, streaming responses
- Static files with `Content-Type`, `ETag` / `304`, single-range `Range` requests and gzip
- Express-style middleware by path prefix
- WebSocket on the same port, with broadcast to every connected client across all workers
- Server-side sessions in memory or in your own storage
- Slowloris timeouts, a connection limit, graceful shutdown on Ctrl+C and SIGTERM
- A per-worker startup hook for thread-local resources such as a warm V8 isolate

## Quick start

```toml
[dependencies]
rexpress = { git = "https://github.com/savchenko-igor/rexpress" }
```

```rust
use rexpress::HttpServer;

fn main() {
    let mut server = HttpServer::new("127.0.0.1:8080");
    server.set_workers(HttpServer::available_cores());
    server.register_handler("GET", "/", |_req, res| res.text("Hello, world!"));
    server.handle_incoming_connections();
}
```

`handle_incoming_connections` blocks until the server is stopped with Ctrl+C or SIGTERM.

Requires Rust 1.88 or newer (edition 2024) and Linux with kernel 3.17 or newer and glibc 2.25 or
newer (or musl 1.1.20): session IDs come from `getrandom(2)`.

## Examples

| Example | Address | What it shows |
|---|---|---|
| `basic` | http://127.0.0.1:7878 | Pages, login and logout, JSON API, NDJSON streaming, static files, sessions stored as JSON files |
| `react-ssr` | http://127.0.0.1:7879 | React rendered in V8 inside the server, hydration in the browser, sessions in memory |
| `websocket-chat` | http://127.0.0.1:7881 | Chat in the browser over WebSocket, broadcast to every open tab, online counter |
| `auth-middleware` | http://127.0.0.1:7880 | Middleware that sends visitors who are not logged in to a login form, account page, name change over a JSON API, request logging, sessions in memory |

```sh
cargo run -p basic
cargo run -p auth-middleware
cargo run -p websocket-chat
```

The React example needs its frontend built first:

```sh
cd examples/react-ssr
npm install
npm run build
cargo run -p react-ssr
```

The first build of `react-ssr` downloads a prebuilt V8 library.

## Dependencies

| Component | Used by | Purpose |
|---|---|---|
| [mio](https://crates.io/crates/mio) 1.2, with libc and log | rexpress | Non-blocking sockets and the epoll event loop |
| [tungstenite](https://crates.io/crates/tungstenite) 0.30 without default features, with bytes, rand and thiserror | rexpress | WebSocket frames, ping and pong, close handshake |
| [v8](https://crates.io/crates/v8) 135 | `react-ssr` example | V8 JavaScript engine linked into the server |
| [deno_core_icudata](https://crates.io/crates/deno_core_icudata) 0.74 | `react-ssr` example | ICU data for `Intl` and `toLocaleString` in V8 |
| React 19, react-dom 19 | `react-ssr` example | UI rendered on the server and hydrated in the browser |
| esbuild 0.28, Node.js, npm | `react-ssr` example | Frontend build; the server runs without them |

## Routing

```rust
server.register_handler("GET", "/hello", |_req, res| res.text("Hello!"));
```

- A route is an exact path: `/users` matches `/users` and `/users?page=2`. The query string
  is in `req.query` (the raw text after `?`).
- `req.path` is decoded and normalized before middleware and routing: `%xx` escapes are
  decoded and repeated slashes are collapsed, so `/a%20b` is `/a b` and `//a//b` is `/a/b`. A
  path with a `.` or `..` segment, an encoded `/`, a backslash, a NUL byte, a broken escape or
  invalid UTF-8 gets `400`.
- `HEAD` is served by the `GET` handler without a body. `OPTIONS` is answered by rexpress
  itself with `204` and an `Allow` header listing the methods of the path, or `404` for an
  unknown path; handlers are not called for `OPTIONS`.
- A known path with an unregistered method gets `405` with an `Allow` header. An unknown path
  gets `404`, using `404.html` from the static directory if there is one.
- If a handler panics, the client gets a `500` JSON response instead of what the handler put
  into `res`; the server keeps running.

Handlers are shared by all worker threads, so shared state goes into `Arc`, atomics or a `Mutex`:

```rust
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

let hits = Arc::new(AtomicU64::new(0));
server.register_handler("GET", "/hits", move |_req, res| {
    let n = hits.fetch_add(1, Ordering::Relaxed) + 1;
    res.json(format!(r#"{{"hits":{n}}}"#));
});
```

## Request

| Field or method | Description |
|---|---|
| `req.method`, `req.path`, `req.query` | Parts of the request line |
| `req.body`, `req.body_str()` | Body as bytes, or as text (invalid UTF-8 is replaced) |
| `req.header("content-type")` | Header value; the name is case-insensitive |
| `req.cookie("name")` | Cookie value |
| `req.query_param("next")` | Decoded value of a query string parameter, like `req.query.next` in Express |
| `req.form()` | Body decoded as `application/x-www-form-urlencoded` into a `HashMap<String, String>`, like `express.urlencoded()` |
| `req.session()`, `req.existing_session()` | Session of the request, loaded from the store on first use; see [Sessions](#sessions) |
| `req.locals` | `HashMap<String, String>` for passing values from middleware to the handler |
| `req.worker()` | Index of the worker thread that handles the request |

```rust
use rexpress::json;

server.register_handler("POST", "/api/hello", |req, res| match json::parse(&req.body_str()) {
    Ok(body) => {
        let name = body.get("name").and_then(|v| v.as_str()).unwrap_or("stranger");
        res.json(format!(r#"{{"hello":"{}"}}"#, json::escape(name)));
    }
    Err(e) => res.status(400).json(format!(r#"{{"error":"{}"}}"#, json::escape(&e))),
});
```

## Response

The handler gets `res`, a response with status `200` and no body, and fills it in:

| Method | What it does |
|---|---|
| `res.status(code)` | Sets the status |
| `res.status_code()` | Reads the status, for example in a middleware after `next.run` |
| `res.content_type(value)` | Sets `Content-Type` |
| `res.set_header(name, value)`, `res.remove_header(name)`, `res.header(name)` | Set, remove or read a header |
| `res.send(body)` | Sends a string, a `Vec<u8>` buffer, a `&[u8]` slice or a byte array such as `b"..."`; unless a content type is set, strings go as `text/html` and bytes as `application/octet-stream` |
| `res.text(body)`, `res.html(body)`, `res.json(body)` | Send a string as `text/plain`, `text/html` or `application/json` |
| `res.send_file(path)` | Sends the file at `path` with a `Content-Type` from its extension, `ETag`, `Last-Modified`, `Range` support and gzip; returns `io::Result<()>` |
| `res.stream(chunks)` | Sends a body from an iterator of strings or byte vectors |
| `res.redirect(location)` | Sends `303 See Other` with a `Location` header |

`status`, `content_type`, `set_header` and `remove_header` return `res`, so calls chain:
`res.status(201).json(body)`. A handler that sets no body sends the status with an empty body.
rexpress sets `Date`, `Server`, `Connection` (with `Keep-Alive`) and `Content-Length` or
`Transfer-Encoding` itself, so these are not set as headers.

```rust
server.register_handler("GET", "/old", |_req, res| res.redirect("/new"));

server.register_handler("GET", "/users.csv", |_req, res| {
    res.content_type("text/csv; charset=utf-8")
        .set_header("Content-Disposition", "attachment; filename=\"users.csv\"")
        .send("id,name\n1,alice\n2,bob\n");
});

server.register_handler("GET", "/buffer", |_req, res| res.send(vec![0u8, 1, 2, 3]));

server.register_handler("GET", "/array", |_req, res| res.send(b"raw bytes"));

server.register_handler("GET", "/report", |_req, res| {
    if let Err(e) = res.send_file("reports/latest.pdf") {
        res.status(404).text(format!("No report: {e}"));
    }
});
```

A streamed body is produced while the client reads it and is sent with chunked encoding over
HTTP/1.1:

```rust
server.register_handler("GET", "/numbers", |_req, res| {
    let lines = (1..=10_000).map(|n| format!("{{\"n\":{n}}}\n"));
    res.content_type("application/x-ndjson").stream(lines);
});
```

`200` responses with a `text/*`, JSON, JavaScript, XML or SVG content type are compressed with
gzip when the client accepts it and the body is 512 bytes to 16 MiB (files sent with
`res.send_file` or from the static directory: up to 1 MiB), unless the response already has
`Content-Encoding` or gzip does not make it smaller. Streamed bodies are sent as they are.

## Middleware

A middleware is a closure `|req, res, next|` registered for a path prefix, like `app.use` in
Express:

```rust
use rexpress::{Next, Request, Response};

fn require_login(req: &mut Request, res: &mut Response, next: Next<'_>) {
    let login = req
        .existing_session()
        .ok()
        .flatten()
        .and_then(|session| session.get("login").map(str::to_owned));
    match login {
        Some(login) => {
            req.locals.insert("login".to_owned(), login);
            next.run(req, res);
        }
        None => res.redirect("/login"),
    }
}

server.use_middleware("/account", require_login);

server.register_handler("GET", "/account/index", |req, res| {
    let login = req.locals.get("login").cloned().unwrap_or_default();
    res.text(format!("Hello, {login}"));
});
```

- The prefix matches whole path segments: `/account` and `/account/` match `/account` and
  `/account/index`, but not `/accounts`. The prefix `/` matches every request.
- The prefix is matched against the normalized `req.path`, the same path that routing and
  static files use, so `/%61ccount/index` or `//account//index` cannot skip a middleware on
  `/account`.
- Middleware runs in the order of `use_middleware` calls, for every request that matches its
  prefix: handlers, static files, `OPTIONS`, `404` and `405`.
- `next.run(req, res)` passes the request on to the next matching middleware and finally to
  the route. A middleware that does not call it ends the request with what it put into `res`.
- Code after `next.run` runs after the handler, with the final response in `res`: `304`,
  `206` and gzip are already applied, so `res.status_code()` is the status the client gets:

```rust
use std::time::Instant;

server.use_middleware("/", |req, res, next| {
    let started = Instant::now();
    next.run(req, res);
    eprintln!("{} {} -> {} in {:?}", req.method, req.path, res.status_code(), started.elapsed());
});
```

- Headers that a middleware sets before `next.run` stay on the response, including on the
  `404` and `405` responses of rexpress. A panic in a middleware gives a `500` response, like a
  panic in a handler.
- [`examples/auth-middleware`](examples/auth-middleware/src/main.rs) is a complete example: a
  middleware on `/account` lets `/account/login` through, sends other pages to the login form
  and answers `401` to API calls, and the handlers use the login it puts into `req.locals`.

## WebSocket

`register_websocket` opens a WebSocket endpoint on a path of the same server and port:

```rust
use rexpress::websocket::{Event, Message};

server.register_websocket("/ws", |ws, event| match event {
    Event::Open => ws.send("welcome"),
    Event::Message(Message::Text(text)) => ws.broadcast(format!("{}: {text}", ws.id())),
    Event::Message(Message::Binary(bytes)) => ws.send(bytes),
    Event::Close => ws.broadcast(format!("{} left", ws.id())),
});
```

In the browser:

```js
const socket = new WebSocket(`ws://${location.host}/ws`);
socket.addEventListener("message", (event) => console.log(event.data));
socket.send("hello");
```

- The closure gets every event of a connection: `Event::Open`, `Event::Message` with
  `Message::Text(String)` or `Message::Binary(Vec<u8>)`, and `Event::Close` exactly once when
  the connection ends for any reason.
- `ws.send(message)` sends to this connection, `ws.broadcast(message)` to every connection on
  the same path in all workers, including this one. `send` and `broadcast` take a `&str`, a
  `String`, a `Vec<u8>` or a `&[u8]`; messages sent to a closed connection are dropped.
- `ws.close()` closes the connection, `ws.id()` is a number unique within the server, and
  `ws.path()` is the endpoint path.
- A path without `register_websocket` is not a WebSocket endpoint, and nothing runs for
  WebSocket on it.

The connection starts as an HTTP `GET` request, so middleware on the path runs before the
socket opens. It can refuse the request, and the values it puts into `req.locals` are available
as `ws.locals()`:

```rust
use rexpress::websocket::Event;

server.use_middleware("/ws", |req, res, next| {
    let login = req
        .existing_session()
        .ok()
        .flatten()
        .and_then(|session| session.get("login").map(str::to_owned));
    match login {
        Some(login) => {
            req.locals.insert("login".to_owned(), login);
            next.run(req, res);
        }
        None => res.status(401).text("Log in first"),
    }
});

server.register_websocket("/ws", |ws, event| {
    if event == Event::Open {
        let greeting = format!("Hello, {}", ws.locals()["login"]);
        ws.send(greeting);
    }
});
```

- A plain request to a WebSocket path gets `426 Upgrade Required`, a method other than `GET`
  gets `405`.
- Messages and frames are limited to 1 MiB; a larger message closes the connection with code
  `1009`.
- rexpress sends a ping after 30 seconds without data from the client and closes the
  connection if nothing arrives within the next 30 seconds. A client that does not read and
  lets more than 16 MiB of outgoing data pile up is disconnected.
- On Ctrl+C or SIGTERM open connections get a close frame with code `1001` and the server waits
  for the clients to answer, no longer than the shutdown timeout.
- The closure runs on the worker's event loop like an HTTP handler; a panic in it closes the
  connection with code `1011`.
- [`examples/websocket-chat`](examples/websocket-chat/src/main.rs) is a complete chat with a
  browser page.

## JSON

`rexpress::json` is a small JSON module:

- `json::parse(text)` returns `Result<Value, String>`
- `Value` is `Null`, `Bool`, `Number(f64)`, `String`, `Array` or `Object(BTreeMap)`, with the
  helpers `get`, `as_str`, `as_f64` and `as_object`
- `value.to_string()` serializes a value
- `json::escape(text)` escapes text for use inside a JSON string

```rust
use std::collections::BTreeMap;
use rexpress::json::Value;

server.register_handler("GET", "/api/items", |_req, res| {
    let body = Value::Object(BTreeMap::from([
        ("ok".to_owned(), Value::Bool(true)),
        ("items".to_owned(), Value::Array(vec![Value::Number(1.0), Value::Number(2.0)])),
    ]));
    res.json(body.to_string());
});
```

## Static files

```rust
server.set_static_directory(concat!(env!("CARGO_MANIFEST_DIR"), "/static"));
```

- Files are served under `/static/...` with a `Content-Type` based on the extension,
  `ETag` / `304`, single-range `Range` requests and gzip. A directory URL serves its
  `index.html`.
- `..` segments get `400` (see [Routing](#routing)); file names starting with `.` and symbolic
  links that lead out of the directory get `404`.
- A middleware on a part of the static directory, such as `/static/private`, protects every
  file under it.
- `404.html` from this directory is used as the 404 page.
- `set_static_directory` panics if the directory does not exist or is not a directory; the
  message shows the path, and for a missing directory also the current directory. A relative
  path is resolved from the current directory. `CARGO_MANIFEST_DIR` is handy during
  development, but it is the absolute source path on the build machine, so a deployed binary
  takes the path at runtime, for example from an argument or an environment variable.

A handler sends a single file with `res.send_file`. A page template is read like any file, as
with `fs.readFileSync` in Node.js, or compiled into the binary with `include_str!`:

```rust
use std::fs;
use rexpress::html_escape;

server.register_handler("GET", "/hello", |_req, res| match fs::read_to_string("templates/hello.html") {
    Ok(page) => res.html(page.replace("{{name}}", &html_escape("world"))),
    Err(e) => res.status(500).text(format!("Template is missing: {e}")),
});
```

## Sessions

```rust
use rexpress::MemorySessionStore;

server.enable_sessions(MemorySessionStore::new(), 30 * 60);

server.register_handler("POST", "/settings", |req, res| {
    let mut session = match req.session() {
        Ok(session) => session,
        Err(e) => return res.status(500).text(format!("Session store error: {e}")),
    };
    match session.set([("theme", "dark"), ("lang", "en")]) {
        Ok(()) => res.text("Settings saved"),
        Err(e) => res.status(500).text(format!("Settings were not saved: {e}")),
    }
});

server.register_handler("GET", "/settings", |req, res| match req.existing_session() {
    Ok(session) => {
        let theme = session.as_ref().and_then(|s| s.get("theme")).unwrap_or("light");
        res.text(format!("Theme: {theme}"));
    }
    Err(e) => res.status(500).text(format!("Session store error: {e}")),
});
```

- `req.session()` returns the session of the request and starts a new, unsaved one if there is
  none. `req.existing_session()` returns `None` instead. On first use they call the store's
  `load` if the request has a valid `SID` cookie, plus `touch` when the session needs
  extending or `remove` when it has expired. Handlers that do not ask for a session do not
  call the store.
- `session.get(key)` reads a value. `session.set` writes one pair, `session.set(("theme",
  "dark"))`, or several at once from an array of pairs, a `Vec`, a `HashMap` or a `BTreeMap`.
  Every call saves the whole session to the store right away with one write. If the write
  fails, `set` returns the error and the session keeps its previous values.
- `session.remove(key)` saves the session if the key existed.
- `session.regenerate_id()` saves the session under a new ID and then removes the old one;
  call it after login to prevent session fixation. If removing the old ID fails, it returns the
  error, but the session already has the new ID and the new cookie is sent.
- `session.destroy()` removes a stored session from the store and clears the cookie, for
  example on logout. Afterwards the handle holds a new empty session that is saved only if you
  write to it.
- `req.session()`, `req.existing_session()`, `set`, `remove`, `regenerate_id` and `destroy`
  return `Result<_, StoreError>`: every store error comes back to your handler, and the handler
  decides what to answer. Without `enable_sessions`, `req.session()` and
  `req.existing_session()` return an error.
- Session data is a map of strings and stays on the server. The session ID is 128 random bits
  from `getrandom(2)`. rexpress sends it in the `SID` cookie (`Path=/`, `Max-Age=ttl_secs`,
  `HttpOnly`, `SameSite=Lax`) after a successful write or an extension, and clears the cookie
  after `destroy` of a stored session.
- A session lives `ttl_secs` after it was last written or extended. When a handler loads a
  session that is past half of that time, rexpress extends it with the store's `touch` and
  renews the cookie. An active user stays logged in; an idle session ends `ttl_secs / 2` to
  `ttl_secs` after the last request whose handler loaded it.
- Worker 0 calls the store's `cleanup_expired` once a minute on its event loop thread and logs
  the error if it fails.
- Each request works with its own copy of the session, and every write saves the whole copy.
  When two requests of one user write at the same time, the last write wins for the whole
  session, and it can re-create a session that the other request destroyed.
- `MemorySessionStore` keeps sessions in process memory behind its own mutex. It is shared by
  all workers and is cleared when the server restarts.

### Custom session store

To keep sessions somewhere else, for example in a database, implement `SessionStore`:

```rust
use rexpress::{Session, SessionStore, StoreError};

struct MyStore;

impl SessionStore for MyStore {
    fn load(&self, id: &str) -> Result<Option<Session>, StoreError> {
        todo!()
    }

    fn save(&self, session: &Session) -> Result<(), StoreError> {
        todo!()
    }

    fn touch(&self, session: &Session) -> Result<(), StoreError> {
        todo!()
    }

    fn remove(&self, id: &str) -> Result<(), StoreError> {
        todo!()
    }

    fn cleanup_expired(&self, now: u64) -> Result<(), StoreError> {
        todo!()
    }
}
```

- rexpress calls `load`, `save`, `touch` and `remove` inside `req.session()`,
  `req.existing_session()` and the session's `set`, `remove`, `regenerate_id` and `destroy`,
  and returns their errors to your handler. `cleanup_expired` runs once a minute on worker 0's
  event loop thread, so a slow cleanup delays the connections of worker 0.
- `StoreError` is `Box<dyn Error + Send + Sync>`, so driver errors convert with `?`.
- `touch` extends a loaded session that is past half of its lifetime, and
  `session.expires_at()` already holds the new expiry. It only has to save that, such as
  `UPDATE sessions SET expires_at = ...`. Without it, the default `touch` calls `save` and
  writes the whole session.
- Save `session.id()`, `session.data()` and `session.expires_at()` (Unix time in seconds).
  Rebuild a loaded session with `Session::from_parts(id, data, expires_at)`.
- [`examples/basic/src/json_session_store.rs`](examples/basic/src/json_session_store.rs) is a
  complete store that keeps each session in its own JSON file.

### Locking

All workers call the store at the same time, and rexpress does not lock it: the store is
`Send + Sync` and chooses its own synchronization.

| Store | Synchronization |
|---|---|
| `MemorySessionStore` | Built-in `Mutex` around the session map |
| Store with one database connection | Your own `Mutex`, for example `client: Mutex<postgres::Client>` |
| Store with a connection pool or one connection per worker thread | No lock needed |
| `JsonFileSessionStore` from the `basic` example | No lock: every save writes a temporary file and renames it |

## Workers and shutdown

```rust
server.set_workers(HttpServer::available_cores());
server.on_worker_start(|worker| eprintln!("worker {worker} is ready"));
```

- By default the server runs one worker. Each worker is a thread with its own event loop and
  its own listening socket on the same port (`SO_REUSEPORT`), and the kernel spreads new
  connections between them. `SO_REUSEPORT` is used on x86, x86_64, aarch64, arm and riscv64;
  on other architectures the server runs one worker.
- Handlers run on their worker's event loop, like callbacks in Node.js: long blocking work in a
  handler holds up the other connections of that worker.
- `on_worker_start` runs in every worker thread before that worker starts accepting; worker 0
  is the thread that called `handle_incoming_connections`. The port is already open, so
  connections that arrive meanwhile wait until the hook returns. This is the place to create
  `thread_local` resources; the `react-ssr` example warms up V8 there.
- On Ctrl+C or SIGTERM the workers stop accepting connections and finish the responses in
  progress, waiting no longer than the shutdown timeout. A second Ctrl+C or SIGTERM ends the
  process at once with exit code 130.

## Timeouts and limits

| Setter | Default | Meaning |
|---|---|---|
| `set_keep_alive_timeout(secs)` | 5 | Time to wait for the first byte of a request after a connection is accepted or a response is sent; then the connection is closed |
| `set_header_timeout(secs)` | 10 | Time to receive the request line and headers, counted from the first byte; then `408` |
| `set_request_timeout(secs)` | 30 | Time to receive the whole request including the body, counted from the first byte; then `408` |
| `set_write_timeout(secs)` | 30 | Time the client may stall while reading a response; then the connection is closed |
| `set_max_connections(n)` | 1000 | Connections above the limit, counted over all workers, get `503` at once |
| `set_shutdown_timeout(secs)` | 10 | How long a graceful shutdown waits for responses in progress |

The request line and headers are limited to 8 KiB (`431`), and the body to 1 MiB with
`Content-Length` or chunked encoding (`413`). Raw input buffered for one connection is limited
to 2 MiB; above that the connection is closed.

## Project layout

```
rexpress/            the server library
examples/basic/       pages, JSON API, sessions in JSON files
examples/react-ssr/   React SSR in V8, sessions in memory
examples/auth-middleware/  middleware with a login form, sessions in memory
examples/websocket-chat/   chat over WebSocket with a browser page
```

## Tests

```sh
cargo test --workspace
```
