use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use rexpress::{
    HttpServer,
    json::{self, Value},
    websocket::{Event, Message},
};

const STATIC_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/static");
const PAGE: &str = include_str!("../pages/index.html");

const MAX_NAME_LEN: usize = 24;
const MAX_TEXT_LEN: usize = 500;

fn main() {
    let mut server = HttpServer::new("127.0.0.1:7881");
    server.set_workers(HttpServer::available_cores());
    server.set_static_directory(STATIC_DIR);

    server.register_handler("GET", "/", |_req, res| res.html(PAGE));

    let online = Arc::new(AtomicUsize::new(0));
    server.register_websocket("/chat", move |ws, event| match event {
        Event::Open => {
            let count = online.fetch_add(1, Ordering::Relaxed) + 1;
            ws.send(system(&format!("Welcome, you are guest #{}", ws.id())));
            ws.broadcast(presence(count));
        }
        Event::Message(Message::Text(text)) => match parse_chat(&text) {
            Some((name, text)) => ws.broadcast(chat(&name, &text)),
            None => ws.send(system(&format!(
                "Send JSON like {{\"name\":\"Ann\",\"text\":\"Hi\"}}, name up to {MAX_NAME_LEN} and text up to {MAX_TEXT_LEN} characters"
            ))),
        },
        Event::Message(Message::Binary(_)) => ws.send(system("Binary messages are not supported")),
        Event::Close => {
            let count = online.fetch_sub(1, Ordering::Relaxed) - 1;
            ws.broadcast(presence(count));
        }
    });

    server.handle_incoming_connections();
}

fn parse_chat(text: &str) -> Option<(String, String)> {
    let message = json::parse(text).ok()?;
    let field = |key: &str, max: usize| {
        let value = message.get(key)?.as_str()?.trim();
        (!value.is_empty() && value.chars().count() <= max).then(|| value.to_owned())
    };
    Some((field("name", MAX_NAME_LEN)?, field("text", MAX_TEXT_LEN)?))
}

fn chat(name: &str, text: &str) -> String {
    envelope("chat", [("name", Value::String(name.to_owned())), ("text", Value::String(text.to_owned()))])
}

fn system(text: &str) -> String {
    envelope("system", [("text", Value::String(text.to_owned()))])
}

fn presence(count: usize) -> String {
    envelope("online", [("count", Value::Number(count as f64))])
}

fn envelope<const N: usize>(kind: &str, fields: [(&str, Value); N]) -> String {
    let mut object: BTreeMap<String, Value> = fields.into_iter().map(|(key, value)| (key.to_owned(), value)).collect();
    object.insert("type".to_owned(), Value::String(kind.to_owned()));
    Value::Object(object).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_messages_are_validated() {
        assert_eq!(
            parse_chat(r#"{"name":" Ann ","text":"Hi there"}"#),
            Some(("Ann".to_owned(), "Hi there".to_owned()))
        );
        assert_eq!(parse_chat(r#"{"name":"Ann","text":"   "}"#), None);
        assert_eq!(parse_chat(&format!(r#"{{"name":"{}","text":"x"}}"#, "n".repeat(25))), None);
        assert_eq!(parse_chat(r#"{"name":"Ann"}"#), None);
        assert_eq!(parse_chat("not json"), None);
    }

    #[test]
    fn envelopes_are_json() {
        assert_eq!(chat("Ann", "a \"quote\""), r#"{"name":"Ann","text":"a \"quote\"","type":"chat"}"#);
        assert_eq!(presence(3), r#"{"count":3,"type":"online"}"#);
    }
}
