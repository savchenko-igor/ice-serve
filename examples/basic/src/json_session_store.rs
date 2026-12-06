use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use rexpress::{
    StoreError,
    json::{self, Value},
    session::{self, Session, SessionStore},
};

pub struct JsonFileSessionStore {
    dir: PathBuf,
    tmp_seq: AtomicU64,
}

impl JsonFileSessionStore {
    pub fn new(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        Ok(Self { dir, tmp_seq: AtomicU64::new(0) })
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }
}

impl SessionStore for JsonFileSessionStore {
    fn load(&self, id: &str) -> Result<Option<Session>, StoreError> {
        if !session::is_valid_id(id) {
            return Ok(None);
        }
        let text = match fs::read_to_string(self.path(id)) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        match json::parse(&text).ok().and_then(|v| from_json(&v)) {
            Some(session) if session.id() == id => Ok(Some(session)),
            _ => {
                eprintln!("broken session file, removing it");
                self.remove(id)?;
                Ok(None)
            }
        }
    }

    fn save(&self, session: &Session) -> Result<(), StoreError> {
        let path = self.path(session.id());
        let seq = self.tmp_seq.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.{seq}.tmp"));

        if let Err(e) = fs::write(&tmp, to_json(session).to_string()).and_then(|()| fs::rename(&tmp, &path)) {
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }

    fn remove(&self, id: &str) -> Result<(), StoreError> {
        match fs::remove_file(self.path(id)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    fn cleanup_expired(&self, now: u64) -> Result<(), StoreError> {
        for entry in fs::read_dir(&self.dir)?.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let expired = fs::read_to_string(&path)
                .ok()
                .and_then(|text| json::parse(&text).ok())
                .and_then(|v| from_json(&v))
                .is_none_or(|s| s.is_expired(now));
            if expired {
                let _ = fs::remove_file(&path);
            }
        }
        Ok(())
    }
}

fn to_json(session: &Session) -> Value {
    let data = session
        .data()
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();

    Value::Object(BTreeMap::from([
        ("id".to_owned(), Value::String(session.id().to_owned())),
        ("expires_at".to_owned(), Value::Number(session.expires_at() as f64)),
        ("data".to_owned(), Value::Object(data)),
    ]))
}

fn from_json(value: &Value) -> Option<Session> {
    let id = value.get("id")?.as_str()?.to_owned();
    let expires_at = value.get("expires_at")?.as_f64()? as u64;
    let data: HashMap<String, String> = value
        .get("data")?
        .as_object()?
        .iter()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
        .collect();
    Some(Session::from_parts(id, data, expires_at))
}
