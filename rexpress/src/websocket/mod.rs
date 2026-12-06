mod accept;

use std::{
    collections::HashMap,
    io::{self, Read, Write},
    mem,
    panic::{self, AssertUnwindSafe},
    sync::Arc,
    time::{Duration, Instant},
};

use tungstenite::{
    Error,
    Message as Frame,
    protocol::{CloseFrame, Role, WebSocket as Protocol, WebSocketConfig, frame::coding::CloseCode},
};

use crate::http::{Request, Response, Version};

const MAX_MESSAGE_SIZE: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
}

impl From<&str> for Message {
    fn from(text: &str) -> Self {
        Message::Text(text.to_owned())
    }
}

impl From<String> for Message {
    fn from(text: String) -> Self {
        Message::Text(text)
    }
}

impl From<&[u8]> for Message {
    fn from(bytes: &[u8]) -> Self {
        Message::Binary(bytes.to_vec())
    }
}

impl From<Vec<u8>> for Message {
    fn from(bytes: Vec<u8>) -> Self {
        Message::Binary(bytes)
    }
}

impl From<Message> for Frame {
    fn from(message: Message) -> Self {
        match message {
            Message::Text(text) => Frame::Text(text.into()),
            Message::Binary(bytes) => Frame::Binary(bytes.into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Open,
    Message(Message),
    Close,
}

pub(crate) type Handler = Arc<dyn Fn(&mut WebSocket<'_>, Event) + Send + Sync>;

pub(crate) type Broadcast<'a> = &'a dyn Fn(&str, &Message);

pub struct WebSocket<'a> {
    socket: &'a mut Socket,
    broadcast: Broadcast<'a>,
}

impl WebSocket<'_> {
    pub fn id(&self) -> u64 {
        self.socket.id
    }

    pub fn path(&self) -> &str {
        &self.socket.path
    }

    pub fn locals(&self) -> &HashMap<String, String> {
        &self.socket.locals
    }

    pub fn send(&mut self, message: impl Into<Message>) {
        self.socket.send(message.into());
    }

    pub fn broadcast(&mut self, message: impl Into<Message>) {
        (self.broadcast)(&self.socket.path, &message.into());
    }

    pub fn close(&mut self) {
        self.socket.close(CloseCode::Normal);
    }
}

pub(crate) struct Upgrade {
    handler: Handler,
    path: String,
    locals: HashMap<String, String>,
}

pub(crate) fn handshake(req: &Request, res: &mut Response, handler: &Handler) {
    let upgrading = req.header_has_token("upgrade", "websocket") && req.header_has_token("connection", "upgrade");
    if !upgrading || req.version != Version::Http11 {
        res.status(426)
            .set_header("Upgrade", "websocket")
            .text("This path only accepts WebSocket connections");
        return;
    }
    if req.header("sec-websocket-version") != Some("13") {
        res.status(426)
            .set_header("Sec-WebSocket-Version", "13")
            .text("Unsupported WebSocket version");
        return;
    }
    let Some(key) = req.header("sec-websocket-key").filter(|key| !key.trim().is_empty()) else {
        res.status(400).text("Missing Sec-WebSocket-Key");
        return;
    };

    res.status(101)
        .set_header("Upgrade", "websocket")
        .set_header("Sec-WebSocket-Accept", accept::accept_key(key));
    res.upgrade = Some(Upgrade {
        handler: Arc::clone(handler),
        path: req.path.clone(),
        locals: req.locals.clone(),
    });
}

#[derive(Default)]
struct Pipe {
    input: Vec<u8>,
    read_pos: usize,
    output: Vec<u8>,
}

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let pending = &self.input[self.read_pos..];
        if pending.is_empty() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let n = pending.len().min(buf.len());
        buf[..n].copy_from_slice(&pending[..n]);
        self.read_pos += n;
        if self.read_pos == self.input.len() {
            self.input.clear();
            self.read_pos = 0;
        }
        Ok(n)
    }
}

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.output.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) struct Socket {
    id: u64,
    path: String,
    locals: HashMap<String, String>,
    handler: Handler,
    protocol: Protocol<Pipe>,
    ping_interval: Duration,
    next_check: Instant,
    awaiting_pong: bool,
    closed: bool,
    finished: bool,
}

impl Socket {
    pub(crate) fn open(id: u64, upgrade: Upgrade, ping_interval: Duration, broadcast: Broadcast<'_>) -> Self {
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_SIZE))
            .max_frame_size(Some(MAX_MESSAGE_SIZE));
        let mut socket = Self {
            id,
            path: upgrade.path,
            locals: upgrade.locals,
            handler: upgrade.handler,
            protocol: Protocol::from_raw_socket(Pipe::default(), Role::Server, Some(config)),
            ping_interval,
            next_check: Instant::now() + ping_interval,
            awaiting_pong: false,
            closed: false,
            finished: false,
        };
        socket.emit(Event::Open, broadcast);
        socket
    }

    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.next_check
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed
    }

    pub(crate) fn receive(&mut self, input: &[u8], broadcast: Broadcast<'_>) {
        if !input.is_empty() {
            self.protocol.get_mut().input.extend_from_slice(input);
            self.next_check = Instant::now() + self.ping_interval;
            self.awaiting_pong = false;
        }
        while !self.closed {
            match self.protocol.read() {
                Ok(Frame::Text(text)) => self.emit(Event::Message(Message::Text(text.as_str().to_owned())), broadcast),
                Ok(Frame::Binary(bytes)) => self.emit(Event::Message(Message::Binary(bytes.to_vec())), broadcast),
                Ok(_) => {}
                Err(Error::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(Error::Capacity(_)) => self.fail(CloseCode::Size),
                Err(Error::Protocol(_) | Error::Utf8(_)) => self.fail(CloseCode::Protocol),
                Err(_) => self.closed = true,
            }
        }
        let _ = self.protocol.flush();
    }

    pub(crate) fn send(&mut self, message: Message) {
        let _ = self.protocol.send(message.into());
    }

    pub(crate) fn close(&mut self, code: CloseCode) {
        let _ = self.protocol.close(Some(CloseFrame { code, reason: "".into() }));
        let _ = self.protocol.flush();
    }

    fn fail(&mut self, code: CloseCode) {
        self.close(code);
        self.closed = true;
    }

    pub(crate) fn going_away(&mut self) {
        self.close(CloseCode::Away);
    }

    pub(crate) fn check_alive(&mut self) -> bool {
        if self.awaiting_pong {
            return false;
        }
        let _ = self.protocol.send(Frame::Ping(Default::default()));
        self.awaiting_pong = true;
        self.next_check = Instant::now() + self.ping_interval;
        true
    }

    pub(crate) fn take_output(&mut self) -> Vec<u8> {
        mem::take(&mut self.protocol.get_mut().output)
    }

    pub(crate) fn finish(&mut self, broadcast: Broadcast<'_>) {
        if !self.finished {
            self.finished = true;
            self.emit(Event::Close, broadcast);
        }
    }

    fn emit(&mut self, event: Event, broadcast: Broadcast<'_>) {
        let handler = Arc::clone(&self.handler);
        let mut ws = WebSocket { socket: self, broadcast };
        if panic::catch_unwind(AssertUnwindSafe(|| handler(&mut ws, event))).is_err() {
            eprintln!("websocket {} handler panicked, closing", self.path);
            self.close(CloseCode::Error);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    fn upgrade(handler: Handler) -> Upgrade {
        let locals = HashMap::from([("login".to_owned(), "alice".to_owned())]);
        Upgrade { handler, path: "/chat".to_owned(), locals }
    }

    fn client() -> Protocol<Pipe> {
        Protocol::from_raw_socket(Pipe::default(), Role::Client, None)
    }

    fn deliver(from: &mut Protocol<Pipe>) -> Vec<u8> {
        let _ = from.flush();
        mem::take(&mut from.get_mut().output)
    }

    fn handler() -> Handler {
        Arc::new(|ws: &mut WebSocket<'_>, event| match event {
            Event::Open => ws.send(format!("hello {}", ws.locals()["login"])),
            Event::Message(Message::Text(text)) if text == "all" => ws.broadcast("to everyone"),
            Event::Message(message) => ws.send(message),
            Event::Close => {}
        })
    }

    #[test]
    fn messages_round_trip_through_the_protocol() {
        let sent = RefCell::new(Vec::new());
        let broadcast = |path: &str, message: &Message| sent.borrow_mut().push((path.to_owned(), message.clone()));

        let mut server = Socket::open(1, upgrade(handler()), Duration::from_secs(30), &broadcast);
        let mut client = client();

        client.get_mut().input = server.take_output();
        assert_eq!(client.read().unwrap(), Frame::text("hello alice"));

        client.send(Frame::text("ping me")).unwrap();
        client.send(Frame::binary(vec![1, 2, 3])).unwrap();
        client.send(Frame::text("all")).unwrap();
        server.receive(&deliver(&mut client), &broadcast);

        client.get_mut().input = server.take_output();
        assert_eq!(client.read().unwrap(), Frame::text("ping me"));
        assert_eq!(client.read().unwrap(), Frame::binary(vec![1, 2, 3]));
        assert_eq!(*sent.borrow(), [("/chat".to_owned(), Message::from("to everyone"))]);
    }

    #[test]
    fn close_from_client_ends_the_socket_once() {
        let closes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&closes);
        let counting: Handler = Arc::new(move |_ws: &mut WebSocket<'_>, event| {
            if event == Event::Close {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        });
        let broadcast = |_: &str, _: &Message| {};

        let mut server = Socket::open(2, upgrade(counting), Duration::from_secs(30), &broadcast);
        let mut client = client();
        client.close(None).unwrap();
        server.receive(&deliver(&mut client), &broadcast);
        assert!(server.is_closed());

        client.get_mut().input = server.take_output();
        assert!(matches!(client.read(), Ok(Frame::Close(_))));

        server.finish(&broadcast);
        server.finish(&broadcast);
        assert_eq!(closes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn missing_pong_is_detected() {
        let broadcast = |_: &str, _: &Message| {};
        let mut server = Socket::open(3, upgrade(handler()), Duration::from_secs(30), &broadcast);
        server.take_output();

        assert!(server.check_alive());
        assert!(!server.take_output().is_empty());
        assert!(!server.check_alive());

        let mut client = client();
        client.send(Frame::text("still here")).unwrap();
        server.receive(&deliver(&mut client), &broadcast);
        assert!(server.check_alive());
    }

    #[test]
    fn panicking_handler_closes_the_socket() {
        let broadcast = |_: &str, _: &Message| {};
        let panicking: Handler = Arc::new(|_ws: &mut WebSocket<'_>, event| {
            if matches!(event, Event::Message(_)) {
                panic!("boom");
            }
        });
        let mut server = Socket::open(4, upgrade(panicking), Duration::from_secs(30), &broadcast);
        let mut client = client();
        client.send(Frame::text("x")).unwrap();
        server.receive(&deliver(&mut client), &broadcast);

        client.get_mut().input = server.take_output();
        assert!(matches!(client.read(), Ok(Frame::Close(Some(frame))) if frame.code == CloseCode::Error));
    }

    #[test]
    fn too_big_message_closes_with_1009() {
        let broadcast = |_: &str, _: &Message| {};
        let mut server = Socket::open(5, upgrade(handler()), Duration::from_secs(30), &broadcast);
        server.take_output();

        let mut client = client();
        client.send(Frame::binary(vec![0; MAX_MESSAGE_SIZE + 1])).unwrap();
        server.receive(&deliver(&mut client), &broadcast);
        assert!(server.is_closed());

        client.get_mut().input = server.take_output();
        assert!(matches!(client.read(), Ok(Frame::Close(Some(frame))) if frame.code == CloseCode::Size));
    }
}
