use std::{
    collections::{BTreeMap, HashMap},
    error::Error,
    ffi::{c_uint, c_void},
    hash::BuildHasher,
    io,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

pub type StoreError = Box<dyn Error + Send + Sync>;

pub(crate) const SESSION_COOKIE: &str = "SID";

#[derive(Clone, Debug)]
pub struct Session {
    id: String,
    data: HashMap<String, String>,
    expires_at: u64,
    stored: bool,
}

impl Session {
    pub(crate) fn new() -> Self {
        Self::from_parts(generate_id(), HashMap::new(), 0)
    }

    pub fn from_parts(id: String, data: HashMap<String, String>, expires_at: u64) -> Self {
        Self { id, data, expires_at, stored: false }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn data(&self) -> &HashMap<String, String> {
        &self.data
    }

    pub fn expires_at(&self) -> u64 {
        self.expires_at
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.data.get(key).map(String::as_str)
    }

    pub fn is_expired(&self, now: u64) -> bool {
        self.expires_at <= now
    }
}

pub trait SessionValues {
    fn into_pairs(self) -> Vec<(String, String)>;
}

impl<K: Into<String>, V: Into<String>> SessionValues for (K, V) {
    fn into_pairs(self) -> Vec<(String, String)> {
        vec![(self.0.into(), self.1.into())]
    }
}

impl<K: Into<String>, V: Into<String>, const N: usize> SessionValues for [(K, V); N] {
    fn into_pairs(self) -> Vec<(String, String)> {
        self.into_iter().map(|(k, v)| (k.into(), v.into())).collect()
    }
}

impl<K: Into<String>, V: Into<String>> SessionValues for Vec<(K, V)> {
    fn into_pairs(self) -> Vec<(String, String)> {
        self.into_iter().map(|(k, v)| (k.into(), v.into())).collect()
    }
}

impl<K: Into<String>, V: Into<String>, S: BuildHasher> SessionValues for HashMap<K, V, S> {
    fn into_pairs(self) -> Vec<(String, String)> {
        self.into_iter().map(|(k, v)| (k.into(), v.into())).collect()
    }
}

impl<K: Into<String>, V: Into<String>> SessionValues for BTreeMap<K, V> {
    fn into_pairs(self) -> Vec<(String, String)> {
        self.into_iter().map(|(k, v)| (k.into(), v.into())).collect()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CookieUpdate {
    #[default]
    Keep,
    Set,
    Clear,
}

pub(crate) struct Sessions {
    pub(crate) store: Box<dyn SessionStore>,
    pub(crate) ttl_secs: u64,
}

impl Sessions {
    pub(crate) fn load(&self, id: &str, now: u64) -> Result<Option<(Session, bool)>, StoreError> {
        let Some(mut session) = self.store.load(id)? else {
            return Ok(None);
        };
        if session.is_expired(now) {
            self.store.remove(id)?;
            return Ok(None);
        }
        session.stored = true;
        let refresh = session.expires_at.saturating_sub(now) < self.ttl_secs / 2;
        if refresh {
            session.expires_at = now + self.ttl_secs;
            self.store.touch(&session)?;
        }
        Ok(Some((session, refresh)))
    }
}

pub struct SessionHandle<'a> {
    session: &'a mut Session,
    sessions: Arc<Sessions>,
    cookie: &'a mut CookieUpdate,
}

impl<'a> SessionHandle<'a> {
    pub(crate) fn new(session: &'a mut Session, sessions: Arc<Sessions>, cookie: &'a mut CookieUpdate) -> Self {
        Self { session, sessions, cookie }
    }

    pub fn id(&self) -> &str {
        self.session.id()
    }

    pub fn data(&self) -> &HashMap<String, String> {
        self.session.data()
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.session.get(key)
    }

    pub fn set(&mut self, values: impl SessionValues) -> Result<(), StoreError> {
        let mut next = self.session.clone();
        next.data.extend(values.into_pairs());
        self.save(next)
    }

    pub fn remove(&mut self, key: &str) -> Result<Option<String>, StoreError> {
        if !self.session.data.contains_key(key) {
            return Ok(None);
        }
        let mut next = self.session.clone();
        let removed = next.data.remove(key);
        self.save(next)?;
        Ok(removed)
    }

    pub fn regenerate_id(&mut self) -> Result<(), StoreError> {
        let old_id = self.session.stored.then(|| self.session.id.clone());
        let mut next = self.session.clone();
        next.id = generate_id();
        self.save(next)?;
        if let Some(old_id) = old_id {
            self.sessions.store.remove(&old_id)?;
        }
        Ok(())
    }

    pub fn destroy(&mut self) -> Result<(), StoreError> {
        if self.session.stored {
            self.sessions.store.remove(&self.session.id)?;
            *self.cookie = CookieUpdate::Clear;
        }
        *self.session = Session::new();
        Ok(())
    }

    fn save(&mut self, mut next: Session) -> Result<(), StoreError> {
        next.expires_at = now_secs() + self.sessions.ttl_secs;
        self.sessions.store.save(&next)?;
        next.stored = true;
        *self.session = next;
        *self.cookie = CookieUpdate::Set;
        Ok(())
    }
}

pub trait SessionStore: Send + Sync {
    fn load(&self, id: &str) -> Result<Option<Session>, StoreError>;
    fn save(&self, session: &Session) -> Result<(), StoreError>;
    fn touch(&self, session: &Session) -> Result<(), StoreError> {
        self.save(session)
    }
    fn remove(&self, id: &str) -> Result<(), StoreError>;
    fn cleanup_expired(&self, now: u64) -> Result<(), StoreError>;
}

#[derive(Default)]
pub struct MemorySessionStore {
    sessions: Mutex<HashMap<String, Session>>,
}

impl MemorySessionStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn sessions(&self) -> MutexGuard<'_, HashMap<String, Session>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl SessionStore for MemorySessionStore {
    fn load(&self, id: &str) -> Result<Option<Session>, StoreError> {
        Ok(self.sessions().get(id).cloned())
    }

    fn save(&self, session: &Session) -> Result<(), StoreError> {
        self.sessions().insert(session.id.clone(), session.clone());
        Ok(())
    }

    fn touch(&self, session: &Session) -> Result<(), StoreError> {
        self.sessions()
            .entry(session.id.clone())
            .and_modify(|stored| stored.expires_at = session.expires_at)
            .or_insert_with(|| session.clone());
        Ok(())
    }

    fn remove(&self, id: &str) -> Result<(), StoreError> {
        self.sessions().remove(id);
        Ok(())
    }

    fn cleanup_expired(&self, now: u64) -> Result<(), StoreError> {
        self.sessions().retain(|_, s| !s.is_expired(now));
        Ok(())
    }
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

unsafe extern "C" {
    fn getrandom(buf: *mut c_void, buflen: usize, flags: c_uint) -> isize;
}

fn generate_id() -> String {
    let mut bytes = [0u8; 16];
    let mut filled = 0;
    while filled < bytes.len() {
        let rest = &mut bytes[filled..];
        let ret = unsafe { getrandom(rest.as_mut_ptr().cast(), rest.len(), 0) };
        if ret >= 0 {
            filled += ret as usize;
            continue;
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            panic!("getrandom(2) failed: {err}");
        }
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn is_valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_random_hex() {
        let a = generate_id();
        let b = generate_id();
        assert!(is_valid_id(&a) && is_valid_id(&b));
        assert_ne!(a, b);
    }

    #[test]
    fn values_come_as_one_pair_or_many() {
        assert_eq!(("a", "1").into_pairs(), [("a".to_owned(), "1".to_owned())]);
        assert_eq!([("a", "1"), ("b", "2")].into_pairs().len(), 2);
        assert_eq!(vec![("a", String::from("1"))].into_pairs().len(), 1);
        assert_eq!(HashMap::from([("a", "1"), ("b", "2")]).into_pairs().len(), 2);
        assert_eq!(BTreeMap::from([("a", "1")]).into_pairs().len(), 1);
    }

    #[test]
    fn memory_store_roundtrip() {
        let store = MemorySessionStore::new();
        let mut s = Session::from_parts("a".repeat(32), HashMap::from([("k".to_owned(), "v".to_owned())]), 100);
        store.save(&s).unwrap();
        assert_eq!(store.load(s.id()).unwrap().unwrap().get("k"), Some("v"));

        s.expires_at = 200;
        store.touch(&s).unwrap();
        assert_eq!(store.load(s.id()).unwrap().unwrap().expires_at(), 200);

        store.cleanup_expired(150).unwrap();
        assert!(store.load(s.id()).unwrap().is_some());
        store.cleanup_expired(250).unwrap();
        assert!(store.load(s.id()).unwrap().is_none());
    }
}
