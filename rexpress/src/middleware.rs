use crate::http::{Request, Response};

pub(crate) type MiddlewareFn = Box<dyn for<'a> Fn(&mut Request, &mut Response, Next<'a>) + Send + Sync>;

pub(crate) struct Middleware {
    prefix: String,
    run: MiddlewareFn,
}

impl Middleware {
    pub(crate) fn new(prefix: &str, run: MiddlewareFn) -> Self {
        Self { prefix: prefix.trim_end_matches('/').to_owned(), run }
    }

    fn matches(&self, path: &str) -> bool {
        self.prefix.is_empty()
            || path
                .strip_prefix(self.prefix.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    }
}

pub struct Next<'a> {
    chain: &'a [Middleware],
    terminal: &'a dyn Fn(&mut Request, &mut Response),
}

impl<'a> Next<'a> {
    pub(crate) fn new(chain: &'a [Middleware], terminal: &'a dyn Fn(&mut Request, &mut Response)) -> Self {
        Self { chain, terminal }
    }

    pub fn run(self, req: &mut Request, res: &mut Response) {
        match self.chain.iter().position(|m| m.matches(&req.path)) {
            Some(i) => {
                let rest = Next { chain: &self.chain[i + 1..], terminal: self.terminal };
                (self.chain[i].run)(req, res, rest);
            }
            None => (self.terminal)(req, res),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::http::{Parse, RequestParser};

    fn request(path: &str) -> Request {
        let raw = format!("GET {path} HTTP/1.1\r\nHost: h\r\n\r\n");
        match RequestParser::default().advance(raw.as_bytes(), 1024) {
            Parse::Complete(request, _) => request,
            _ => unreachable!(),
        }
    }

    fn noop(_req: &mut Request, _res: &mut Response, next: Next<'_>) {
        let _ = next;
    }

    #[test]
    fn prefix_matches_whole_segments() {
        let account = Middleware::new("/account/", Box::new(noop));
        assert!(account.matches("/account"));
        assert!(account.matches("/account/settings"));
        assert!(!account.matches("/accounts"));
        assert!(!account.matches("/"));

        let root = Middleware::new("/", Box::new(noop));
        assert!(root.matches("/") && root.matches("/anything/here"));
    }

    #[test]
    fn chain_runs_in_order_and_can_stop() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (a, b) = (Arc::clone(&log), Arc::clone(&log));
        let chain = [
            Middleware::new(
                "/",
                Box::new(move |req, res, next| {
                    a.lock().unwrap().push("logger before");
                    next.run(req, res);
                    a.lock().unwrap().push("logger after");
                }),
            ),
            Middleware::new(
                "/account",
                Box::new(move |req, res, next| {
                    b.lock().unwrap().push("auth");
                    if req.path == "/account/open" {
                        req.locals.insert("user".to_owned(), "alice".to_owned());
                        next.run(req, res);
                    } else {
                        res.status(401).text("login first");
                    }
                }),
            ),
        ];
        let handler_log = Arc::clone(&log);
        let terminal = move |req: &mut Request, res: &mut Response| {
            handler_log.lock().unwrap().push("handler");
            res.text(req.locals.get("user").cloned().unwrap_or_default());
        };

        let mut res = Response::new();
        Next::new(&chain, &terminal).run(&mut request("/account/secret"), &mut res);
        assert_eq!(res.status, 401);
        assert_eq!(*log.lock().unwrap(), ["logger before", "auth", "logger after"]);

        log.lock().unwrap().clear();
        let mut res = Response::new();
        Next::new(&chain, &terminal).run(&mut request("/account/open"), &mut res);
        assert_eq!(res.status, 200);
        assert_eq!(*log.lock().unwrap(), ["logger before", "auth", "handler", "logger after"]);

        log.lock().unwrap().clear();
        let mut res = Response::new();
        Next::new(&chain, &terminal).run(&mut request("/public"), &mut res);
        assert_eq!(*log.lock().unwrap(), ["logger before", "handler", "logger after"]);
    }
}
