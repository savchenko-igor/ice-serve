mod ssr;

use std::{collections::BTreeMap, fs, path::Path, sync::Arc, time::SystemTime};

use rexpress::{HttpServer, MemorySessionStore, Request, Response, StoreError, http::format_http_date, json::Value};

const DIST_CLIENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/dist/client");
const PAGE_TEMPLATE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/dist/client/index.html");
const SSR_BUNDLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/dist/server/ssr.js");

fn main() {
    if !Path::new(DIST_CLIENT).is_dir() || !Path::new(SSR_BUNDLE).is_file() {
        eprintln!(
            "Frontend is not built yet. Run:\n  cd {} && npm install && npm run build",
            env!("CARGO_MANIFEST_DIR")
        );
        std::process::exit(1);
    }

    ssr::init_v8();
    let bundle: Arc<str> = fs::read_to_string(SSR_BUNDLE).expect("cannot read SSR bundle").into();
    let template = fs::read_to_string(PAGE_TEMPLATE).expect("cannot read page template");

    let mut server = HttpServer::new("127.0.0.1:7879");
    server.set_workers(HttpServer::available_cores());

    server.enable_sessions(MemorySessionStore::new(), 30 * 60);

    server.set_static_directory(DIST_CLIENT);

    let warm_bundle = Arc::clone(&bundle);
    server.on_worker_start(move |worker| {
        match ssr::warm_up(&warm_bundle, &props_json("/", "ssr", 1)) {
            Ok(ms) => eprintln!("[w{worker}] SSR: V8 warmed up in {ms:.1} ms"),
            Err(error) => eprintln!("[w{worker}] SSR warm-up failed, pages fall back to CSR: {error}"),
        }
    });

    server.register_handler("GET", "/", move |req, res| page(req, res, &bundle, &template));

    server.handle_incoming_connections();
}

fn page(req: &mut Request, res: &mut Response, bundle: &str, template: &str) {
    let visits = count_visit(req).unwrap_or_else(|error| {
        eprintln!("[w{}] session store: {error}", req.worker());
        0
    });
    let props = props_json(&req.path, "ssr", visits);

    let (app_html, props, timing) = match ssr::render(bundle, &props) {
        Ok(rendered) => {
            if let Some(warmup) = rendered.warmup_ms {
                eprintln!("[w{}] SSR: V8 warmed up on request in {warmup:.1} ms", req.worker());
            }
            let timing = rendered.server_timing();
            (rendered.html, props, timing)
        }
        Err(error) => {
            eprintln!("[w{}] SSR error, falling back to CSR: {error}", req.worker());
            (String::new(), props_json(&req.path, "csr", visits), "ssr-failed".to_owned())
        }
    };

    let html = template
        .replace("<!--app-html-->", &app_html)
        .replace("<!--app-props-->", &props);
    res.set_header("Server-Timing", timing).html(html);
}

fn count_visit(req: &mut Request) -> Result<u64, StoreError> {
    let mut session = req.session()?;
    let visits = session
        .get("visits")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    session.set(("visits", visits.to_string()))?;
    Ok(visits)
}

fn props_json(url: &str, rendering: &str, visits: u64) -> String {
    let items = [
        "Rust server: keep-alive, gzip, one thread per core",
        "React bundle built with esbuild",
        "HTML rendered in V8 inside the server",
    ];
    let props = Value::Object(BTreeMap::from([
        ("url".to_owned(), Value::String(url.to_owned())),
        ("serverTime".to_owned(), Value::String(format_http_date(SystemTime::now()))),
        ("rendering".to_owned(), Value::String(rendering.to_owned())),
        ("visits".to_owned(), Value::Number(visits as f64)),
        (
            "items".to_owned(),
            Value::Array(items.iter().map(|s| Value::String((*s).to_owned())).collect()),
        ),
    ]));
    props.to_string().replace('<', "\\u003c")
}
