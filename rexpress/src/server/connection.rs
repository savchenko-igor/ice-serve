use std::{
    collections::VecDeque,
    fs::File,
    io::{self, IoSlice, Read, Seek, SeekFrom, Write},
    net::Shutdown,
    panic::{self, AssertUnwindSafe},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use mio::net::TcpStream;

use super::{Config, Flow};
use crate::{http::RequestParser, websocket::Socket};

const LOW_WATER: usize = 64 * 1024;
const FILE_CHUNK: usize = 64 * 1024;
const MAX_IOVECS: usize = 8;

pub(super) struct Connection {
    pub stream: TcpStream,
    pub read_buf: Vec<u8>,
    pub parser: RequestParser,
    pub out: OutQueue,
    pub responding: bool,
    pub close_after_write: bool,
    pub peer_closed: bool,
    pub lingering: Option<Instant>,
    pub request_started: Option<Instant>,
    pub idle_since: Instant,
    pub last_write: Instant,
    pub timer_at: Option<Instant>,
    pub websocket: Option<Box<Socket>>,
    _permit: Permit,
}

pub(super) struct Permit(Arc<AtomicUsize>);

impl Permit {
    pub fn acquire(active: &Arc<AtomicUsize>, max: usize) -> Option<Self> {
        if active.fetch_add(1, Ordering::AcqRel) >= max {
            active.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self(Arc::clone(active)))
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Connection {
    pub fn new(stream: TcpStream, permit: Permit) -> Self {
        let now = Instant::now();
        Self {
            _permit: permit,
            stream,
            read_buf: Vec::new(),
            parser: RequestParser::default(),
            out: OutQueue::default(),
            responding: false,
            close_after_write: false,
            peer_closed: false,
            lingering: None,
            request_started: None,
            idle_since: now,
            last_write: now,
            timer_at: None,
            websocket: None,
        }
    }

    pub fn is_idle(&self) -> bool {
        self.out.is_empty()
            && !self.responding
            && self.read_buf.is_empty()
            && self.lingering.is_none()
            && self.websocket.is_none()
    }

    pub fn reset_request(&mut self) {
        self.read_buf.clear();
        self.parser = RequestParser::default();
        self.request_started = None;
    }

    pub fn deadline(&self, config: &Config) -> Instant {
        if let Some(deadline) = self.lingering {
            return deadline;
        }
        if let (Some(socket), true) = (&self.websocket, self.out.is_empty()) {
            return socket.deadline();
        }
        if !self.out.is_empty() {
            return self.last_write + config.write_timeout;
        }
        if let Some(started) = self.request_started {
            let limit = if self.parser.in_head() { config.header_timeout } else { config.request_timeout };
            return started + limit;
        }
        self.idle_since + config.keep_alive_timeout
    }

    pub fn start_linger(&mut self, timeout: Duration) -> Flow {
        if self.peer_closed {
            return Flow::Close;
        }
        let _ = self.stream.shutdown(Shutdown::Write);
        self.read_buf.clear();
        self.lingering = Some(Instant::now() + timeout);
        self.drain_linger()
    }

    pub fn drain_linger(&mut self) -> Flow {
        let mut sink = [0u8; 4096];
        loop {
            match self.stream.read(&mut sink) {
                Ok(0) => return Flow::Close,
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Flow::Keep,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Flow::Close,
            }
        }
    }
}

pub(super) enum Source {
    File { file: File, seek_to: Option<u64>, remaining: u64 },
    Stream { iter: Box<dyn Iterator<Item = Vec<u8>>>, chunked: bool },
}

impl Source {
    pub fn file(file: File, offset: u64, len: u64) -> Self {
        Source::File { file, seek_to: (offset > 0).then_some(offset), remaining: len }
    }

    fn chunked(&self) -> bool {
        matches!(self, Source::Stream { chunked: true, .. })
    }

    fn next_chunk(&mut self) -> io::Result<Option<Vec<u8>>> {
        match self {
            Source::File { file, seek_to, remaining } => {
                if let Some(offset) = seek_to.take() {
                    file.seek(SeekFrom::Start(offset))?;
                }
                if *remaining == 0 {
                    return Ok(None);
                }
                let n = (*remaining).min(FILE_CHUNK as u64) as usize;
                let mut buf = vec![0; n];
                file.read_exact(&mut buf)?;
                *remaining -= n as u64;
                Ok(Some(buf))
            }
            Source::Stream { iter, .. } => loop {
                let next = panic::catch_unwind(AssertUnwindSafe(|| iter.next()))
                    .map_err(|_| io::Error::other("response stream panicked"))?;
                match next {
                    Some(chunk) if chunk.is_empty() => continue,
                    other => return Ok(other),
                }
            },
        }
    }
}

pub(super) enum Flush {
    Done,
    Blocked,
    Error,
}

#[derive(Default)]
pub(super) struct OutQueue {
    segments: VecDeque<Vec<u8>>,
    offset: usize,
    queued: usize,
    source: Option<Source>,
}

impl OutQueue {
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty() && self.source.is_none()
    }

    pub fn queued(&self) -> usize {
        self.queued
    }

    pub fn push(&mut self, data: Vec<u8>) {
        if !data.is_empty() {
            self.queued += data.len();
            self.segments.push_back(data);
        }
    }

    pub fn set_source(&mut self, source: Source) {
        self.source = Some(source);
    }

    fn refill(&mut self) -> io::Result<()> {
        while self.queued < LOW_WATER {
            let Some(source) = self.source.as_mut() else {
                return Ok(());
            };
            let chunked = source.chunked();
            match source.next_chunk()? {
                Some(chunk) if chunked => {
                    self.push(format!("{:x}\r\n", chunk.len()).into_bytes());
                    self.push(chunk);
                    self.push(b"\r\n".to_vec());
                }
                Some(chunk) => self.push(chunk),
                None => {
                    self.source = None;
                    if chunked {
                        self.push(b"0\r\n\r\n".to_vec());
                    }
                }
            }
        }
        Ok(())
    }

    pub fn flush(&mut self, stream: &mut TcpStream, last_write: &mut Instant) -> Flush {
        loop {
            if self.refill().is_err() {
                return Flush::Error;
            }
            if self.segments.is_empty() {
                return Flush::Done;
            }

            let result = {
                let mut slices = [IoSlice::new(&[]); MAX_IOVECS];
                let mut count = 0;
                for (i, segment) in self.segments.iter().take(MAX_IOVECS).enumerate() {
                    slices[i] = IoSlice::new(if i == 0 { &segment[self.offset..] } else { segment });
                    count += 1;
                }
                stream.write_vectored(&slices[..count])
            };

            match result {
                Ok(0) => return Flush::Error,
                Ok(n) => {
                    self.consume(n);
                    *last_write = Instant::now();
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Flush::Blocked,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Flush::Error,
            }
        }
    }

    fn consume(&mut self, mut n: usize) {
        self.queued -= n;
        while n > 0 {
            let front_left = self.segments[0].len() - self.offset;
            if n >= front_left {
                n -= front_left;
                self.segments.pop_front();
                self.offset = 0;
            } else {
                self.offset += n;
                n = 0;
            }
        }
    }
}
