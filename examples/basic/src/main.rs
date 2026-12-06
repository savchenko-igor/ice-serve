mod json_session_store;

use std::{error::Error, fs, path::PathBuf, time::SystemTime};

use rexpress::{HttpServer, Request, Response, html_escape, http::format_http_date, json};
use json_session_store::JsonFileSessionStore;

const STATIC_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/static");
const SESSIONS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/sessions");

type HandlerResult = Result<(), Box<dyn Error + Send + Sync>>;

fn main() {
    let mut server = HttpServer::new("127.0.0.1:7878");

    server.set_workers(HttpServer::available_cores());

    server.set_keep_alive_timeout(5);
    server.set_header_timeout(10);
    server.set_request_timeout(30);
    server.set_write_timeout(30);
    server.set_max_connections(1000);
    server.set_shutdown_timeout(10);

    let store = JsonFileSessionStore::new(SESSIONS_DIR).expect("cannot create sessions dir");
    server.enable_sessions(store, 30 * 60);

    server.set_static_directory(STATIC_DIR);

    server.register_handler("GET", "/", checked(|_req, res| Ok(res.send_file(page("index.html"))?)));
    server.register_handler("GET", "/login", checked(login_page));
    server.register_handler("GET", "/account", checked(account_page));

    server.register_handler("GET", "/api/status", |req, res| {
        res.json(format!(r#"{{"status":"ok","server":"rexpress","version":"0.1.0","worker":{}}}"#, req.worker()));
    });

    let users = [(1, "alice"), (2, "bob")];
    server.register_handler("GET", "/api/users", move |_req, res| {
        let items: Vec<String> = users
            .iter()
            .map(|(id, name)| format!(r#"{{"id":{id},"name":"{name}"}}"#))
            .collect();
        res.json(format!("[{}]", items.join(",")));
    });

    server.register_handler("GET", "/api/stream", |_req, res| {
        let lines = (1..=10_000).map(|n| format!("{{\"n\":{n},\"square\":{}}}\n", n * n));
        res.content_type("application/x-ndjson").stream(lines);
    });

    server.register_handler("GET", "/api/visits", checked(visits));
    server.register_handler("POST", "/api/login", checked(login));
    server.register_handler("GET", "/api/me", checked(me));
    server.register_handler("POST", "/api/logout", checked(logout));

    server.handle_incoming_connections();
}

fn checked<F>(handler: F) -> impl Fn(&mut Request, &mut Response) + Send + Sync + 'static
where
    F: Fn(&mut Request, &mut Response) -> HandlerResult + Send + Sync + 'static,
{
    move |req, res| {
        if let Err(error) = handler(req, res) {
            eprintln!("{} {}: {error}", req.method, req.path);
            res.status(500).json(r#"{"error":"something went wrong, try again later"}"#);
        }
    }
}

fn page(name: &str) -> PathBuf {
    PathBuf::from(STATIC_DIR).join(name)
}

fn login_page(req: &mut Request, res: &mut Response) -> HandlerResult {
    let logged_in = req.existing_session()?.is_some_and(|s| s.get("user").is_some());
    if logged_in {
        res.redirect("/account");
        return Ok(());
    }
    res.send_file(page("login.html"))?;
    Ok(())
}

fn account_page(req: &mut Request, res: &mut Response) -> HandlerResult {
    let Some(mut session) = req.existing_session()? else {
        res.redirect("/login");
        return Ok(());
    };
    let Some(user) = session.get("user").map(str::to_owned) else {
        res.redirect("/login");
        return Ok(());
    };

    let views = session
        .get("account_views")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    session.set(("account_views", views.to_string()))?;

    let html = fs::read_to_string(page("account.html"))?
        .replace("{{visits}}", &views.to_string())
        .replace("{{user}}", &html_escape(&user));
    res.html(html);
    Ok(())
}

fn visits(req: &mut Request, res: &mut Response) -> HandlerResult {
    let mut session = req.session()?;
    let visits = session
        .get("visits")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    session.set(("visits", visits.to_string()))?;
    res.json(format!(r#"{{"visits":{visits}}}"#));
    Ok(())
}

fn login(req: &mut Request, res: &mut Response) -> HandlerResult {
    let name = req.body_str().trim().to_owned();
    if name.is_empty() {
        res.status(400).json(r#"{"error":"empty name"}"#);
        return Ok(());
    }
    let mut session = req.session()?;
    session.regenerate_id()?;
    session.set([("user", name.clone()), ("login_time", format_http_date(SystemTime::now()))])?;
    res.json(format!(r#"{{"user":"{}"}}"#, json::escape(&name)));
    Ok(())
}

fn me(req: &mut Request, res: &mut Response) -> HandlerResult {
    let session = req.existing_session()?;
    let Some(user) = session.as_ref().and_then(|s| s.get("user")) else {
        res.status(401).json(r#"{"error":"not logged in"}"#);
        return Ok(());
    };
    let login_time = session.as_ref().and_then(|s| s.get("login_time")).unwrap_or_default();
    res.json(format!(r#"{{"user":"{}","login_time":"{}"}}"#, json::escape(user), json::escape(login_time)));
    Ok(())
}

fn logout(req: &mut Request, res: &mut Response) -> HandlerResult {
    if let Some(mut session) = req.existing_session()? {
        session.destroy()?;
    }
    res.json(r#"{"ok":true}"#);
    Ok(())
}
