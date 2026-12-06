use std::{borrow::Cow, collections::HashMap, sync::Arc};

use super::form;
use crate::session::{self, CookieUpdate, SESSION_COOKIE, Session, SessionHandle, Sessions, StoreError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    Http10,
    Http11,
}

pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub version: Version,
    pub(crate) headers: HashMap<String, String>,
    pub body: Vec<u8>,
    pub locals: HashMap<String, String>,
    pub(crate) sessions: Option<Arc<Sessions>>,
    pub(crate) session: Option<Session>,
    pub(crate) session_loaded: bool,
    pub(crate) cookie_update: CookieUpdate,
    pub(crate) worker: usize,
}

impl Request {
    pub fn worker(&self) -> usize {
        self.worker
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn header_has_token(&self, name: &str, token: &str) -> bool {
        self.header(name).is_some_and(|value| {
            value
                .split(',')
                .any(|t| t.trim().eq_ignore_ascii_case(token))
        })
    }

    pub fn query_param(&self, name: &str) -> Option<String> {
        form::pairs(&self.query).find(|(key, _)| key == name).map(|(_, value)| value)
    }

    pub fn form(&self) -> HashMap<String, String> {
        form::pairs(&self.body_str()).collect()
    }

    pub fn body_str(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }

    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.header("cookie")?
            .split(';')
            .filter_map(|pair| pair.trim().split_once('='))
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value)
    }

    pub fn session(&mut self) -> Result<SessionHandle<'_>, StoreError> {
        let sessions = self.load_session()?;
        let session = self.session.get_or_insert_with(Session::new);
        Ok(SessionHandle::new(session, sessions, &mut self.cookie_update))
    }

    pub fn existing_session(&mut self) -> Result<Option<SessionHandle<'_>>, StoreError> {
        let sessions = self.load_session()?;
        let cookie = &mut self.cookie_update;
        Ok(self.session.as_mut().map(|session| SessionHandle::new(session, sessions, cookie)))
    }

    fn load_session(&mut self) -> Result<Arc<Sessions>, StoreError> {
        let sessions = self.sessions.clone().ok_or("sessions are not enabled")?;
        if self.session_loaded {
            return Ok(sessions);
        }
        let id = self
            .cookie(SESSION_COOKIE)
            .filter(|id| session::is_valid_id(id))
            .map(str::to_owned);
        if let Some(id) = id
            && let Some((loaded, refreshed)) = sessions.load(&id, session::now_secs())?
        {
            self.session = Some(loaded);
            if refreshed {
                self.cookie_update = CookieUpdate::Set;
            }
        }
        self.session_loaded = true;
        Ok(sessions)
    }

    pub fn keep_alive(&self) -> bool {
        match self.version {
            Version::Http11 => !self.header_has_token("connection", "close"),
            Version::Http10 => self.header_has_token("connection", "keep-alive"),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::http::{Parse, RequestParser};

    #[test]
    fn query_and_form_are_parsed() {
        let raw = b"POST /login?next=%2Faccount&tab=a+b HTTP/1.1\r\nHost: h\r\nContent-Length: 26\r\n\r\nlogin=alice&password=x%26y";
        let Parse::Complete(req, _) = RequestParser::default().advance(raw, 1024) else {
            unreachable!()
        };
        assert_eq!(req.query_param("next").as_deref(), Some("/account"));
        assert_eq!(req.query_param("tab").as_deref(), Some("a b"));
        assert_eq!(req.query_param("missing"), None);

        let form = req.form();
        assert_eq!((form["login"].as_str(), form["password"].as_str()), ("alice", "x&y"));
    }
}
