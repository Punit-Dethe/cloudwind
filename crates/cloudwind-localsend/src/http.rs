//! HTTP/1.1 framing over rustls. tiny_http's TLS adapter does not expose the
//! peer certificate, which the acceptance policy needs to authenticate senders.

use crate::{identity, receive::State};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde::Serialize;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAX_HEAD: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 16;
const IO_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy)]
pub(crate) struct Failure(pub u16, pub &'static str);

impl Failure {
    pub const BAD_REQUEST: Self = Self(400, "Invalid request");
    pub const BUSY: Self = Self(409, "Another transfer is active");
    pub const FORBIDDEN: Self = Self(403, "Transfer rejected or credentials invalid");
    pub const LIMIT: Self = Self(413, "Transfer exceeds receiver limits");
    pub const INTERNAL: Self = Self(500, "Receiver could not store the transfer");
}

pub(crate) struct Response {
    status: u16,
    body: Vec<u8>,
}

impl Response {
    pub fn empty(status: u16) -> Self {
        Self {
            status,
            body: Vec::new(),
        }
    }

    pub fn json(status: u16, content: &impl Serialize) -> Self {
        Self {
            status,
            body: serde_json::to_vec(content).expect("serializable LocalSend response"),
        }
    }

    fn send(self, stream: &mut TlsStream) -> io::Result<()> {
        let reason = match self.status {
            200 => "OK",
            204 => "No Content",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            409 => "Conflict",
            413 => "Content Too Large",
            417 => "Expectation Failed",
            422 => "Unprocessable Content",
            429 => "Too Many Requests",
            _ => "Internal Server Error",
        };
        let mut bytes = Vec::with_capacity(128 + self.body.len());
        write!(
            bytes,
            "HTTP/1.1 {} {reason}\r\nConnection: close\r\n",
            self.status
        )?;
        if self.status != 204 {
            write!(bytes, "Content-Length: {}\r\n", self.body.len())?;
        }
        if !self.body.is_empty() {
            bytes.extend_from_slice(b"Content-Type: application/json\r\n");
        }
        bytes.extend_from_slice(b"\r\n");
        bytes.extend_from_slice(&self.body);
        stream.write_all(&bytes)?;
        stream.conn.send_close_notify();
        stream.flush()?;
        let _ = stream.sock.socket.shutdown(Shutdown::Write);
        if self.status >= 400 {
            // On Windows, closing with already-sent request bytes unread can reset
            // the connection before the sender gets the error response.
            stream.sock.deadline = Instant::now() + Duration::from_millis(250);
            let _ = io::copy(&mut (&mut stream.sock).take(1024 * 1024), &mut io::sink());
        }
        Ok(())
    }
}

impl From<Failure> for Response {
    fn from(error: Failure) -> Self {
        Self::json(error.0, &serde_json::json!({"message": error.1}))
    }
}

pub(crate) fn start(
    listener: TcpListener,
    tls: Arc<ServerConfig>,
    state: Arc<State>,
    stop: Arc<AtomicBool>,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("localsend-https".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let active = Arc::new(AtomicUsize::new(0));
            while !stop.load(Relaxed) {
                match listener.accept() {
                    Ok((stream, addr)) if active.load(Relaxed) < MAX_CONNECTIONS => {
                        active.fetch_add(1, Relaxed);
                        let slot = ConnectionSlot(active.clone());
                        let (tls, state, stop) = (tls.clone(), state.clone(), stop.clone());
                        let _ = thread::Builder::new()
                            .name("localsend-request".into())
                            .stack_size(512 * 1024)
                            .spawn(move || {
                                let _slot = slot;
                                let _ = serve(stream, addr, tls, &state, stop);
                            });
                    }
                    Ok(_) => {}
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => thread::sleep(Duration::from_millis(25)),
                }
            }
        })
}

struct ConnectionSlot(Arc<AtomicUsize>);

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

type TlsStream = StreamOwned<ServerConnection, DeadlineTcp>;

struct DeadlineTcp {
    socket: TcpStream,
    deadline: Instant,
    stop: Arc<AtomicBool>,
}

impl DeadlineTcp {
    fn timeout(&self) -> io::Result<Duration> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || self.stop.load(Relaxed) {
            return Err(io::Error::from(io::ErrorKind::TimedOut));
        }
        Ok(remaining.min(IO_TIMEOUT))
    }
}

impl Read for DeadlineTcp {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.socket.set_read_timeout(Some(self.timeout()?))?;
        self.socket.read(buf)
    }
}

impl Write for DeadlineTcp {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.socket.set_write_timeout(Some(self.timeout()?))?;
        self.socket.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

fn serve(
    socket: TcpStream,
    addr: SocketAddr,
    tls: Arc<ServerConfig>,
    state: &State,
    stop: Arc<AtomicBool>,
) -> io::Result<()> {
    socket.set_nonblocking(false)?;
    let socket = DeadlineTcp {
        socket,
        deadline: Instant::now() + IO_TIMEOUT,
        stop,
    };
    let connection = ServerConnection::new(tls).map_err(io::Error::other)?;
    let mut reader = BufReader::new(StreamOwned::new(connection, socket));
    let result = Request::parse(&mut reader).and_then(|mut req| state.handle(&mut req, addr.ip()));
    let stream = reader.get_mut();
    stream.sock.deadline = Instant::now() + IO_TIMEOUT;
    result.unwrap_or_else(Response::from).send(stream)
}

#[derive(Clone, Copy)]
enum Framing {
    Fixed(u64),
    Chunked,
}

pub(crate) struct Request<'a> {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub fingerprint: Option<String>,
    reader: &'a mut BufReader<TlsStream>,
    framing: Framing,
    expect_continue: bool,
}

impl<'a> Request<'a> {
    fn parse(reader: &'a mut BufReader<TlsStream>) -> Result<Self, Failure> {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let remaining = MAX_HEAD.saturating_sub(head.len());
            if remaining == 0 {
                return Err(Failure::LIMIT);
            }
            if reader
                .take(remaining as u64)
                .read_until(b'\n', &mut head)
                .map_err(|_| Failure::BAD_REQUEST)?
                == 0
            {
                return Err(Failure::BAD_REQUEST);
            }
        }

        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut request = httparse::Request::new(&mut headers);
        if !request
            .parse(&head)
            .is_ok_and(|status| status.is_complete())
        {
            return Err(Failure::BAD_REQUEST);
        }
        let mut length = None;
        let mut chunked = false;
        let mut expect_continue = false;
        for header in request.headers {
            let value = header.value.trim_ascii();
            if header.name.eq_ignore_ascii_case("Content-Length") {
                if length.is_some() || !value.iter().all(u8::is_ascii_digit) {
                    return Err(Failure::BAD_REQUEST);
                }
                length = Some(
                    std::str::from_utf8(value)
                        .ok()
                        .and_then(|string| string.parse().ok())
                        .ok_or(Failure::BAD_REQUEST)?,
                );
            } else if header.name.eq_ignore_ascii_case("Transfer-Encoding") {
                if chunked || !value.eq_ignore_ascii_case(b"chunked") || request.version != Some(1)
                {
                    return Err(Failure::BAD_REQUEST);
                }
                chunked = true;
            } else if header.name.eq_ignore_ascii_case("Expect") {
                if !value.eq_ignore_ascii_case(b"100-continue") {
                    return Err(Failure(417, "Unsupported expectation"));
                }
                expect_continue = true;
            }
        }
        if chunked && length.is_some() {
            return Err(Failure::BAD_REQUEST);
        }
        let target = request.path.ok_or(Failure::BAD_REQUEST)?;
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let fingerprint = reader
            .get_ref()
            .conn
            .peer_certificates()
            .and_then(|certs| certs.first())
            .map(identity::fingerprint);
        Ok(Self {
            method: request.method.ok_or(Failure::BAD_REQUEST)?.into(),
            path: path.into(),
            query: form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect(),
            fingerprint,
            reader,
            framing: if chunked {
                Framing::Chunked
            } else {
                Framing::Fixed(length.unwrap_or(0))
            },
            expect_continue,
        })
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        let mut values = self.query.iter().filter(|(key, _)| key == name);
        let (_, value) = values.next()?;
        values.next().is_none().then_some(value)
    }

    pub fn stopping(&self) -> &AtomicBool {
        &self.reader.get_ref().sock.stop
    }

    pub fn json<T: serde::de::DeserializeOwned>(&mut self, limit: usize) -> Result<T, Failure> {
        if self.content_length().is_some_and(|len| len > limit as u64) {
            return Err(Failure::LIMIT);
        }
        let mut bytes = Vec::new();
        self.body()?
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Failure::BAD_REQUEST)?;
        if bytes.len() > limit {
            return Err(Failure::LIMIT);
        }
        serde_json::from_slice(&bytes).map_err(|_| Failure::BAD_REQUEST)
    }

    pub fn content_length(&self) -> Option<u64> {
        match self.framing {
            Framing::Fixed(length) => Some(length),
            Framing::Chunked => None,
        }
    }

    pub fn body_deadline(&mut self, deadline: Instant) {
        self.reader.get_mut().sock.deadline = deadline;
    }

    pub fn body(&mut self) -> Result<impl Read + '_, Failure> {
        if self.expect_continue {
            let stream = self.reader.get_mut();
            stream
                .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                .and_then(|_| stream.flush())
                .map_err(|_| Failure::BAD_REQUEST)?;
        }
        Ok(match self.framing {
            Framing::Fixed(remaining) => Body::Fixed(self.reader, remaining),
            Framing::Chunked => Body::Chunked(Chunked {
                reader: self.reader,
                remaining: 0,
                separator: false,
                done: false,
                line: Vec::new(),
            }),
        })
    }
}

enum Body<'a, R> {
    Fixed(&'a mut R, u64),
    Chunked(Chunked<'a, R>),
}

impl<R: BufRead> Read for Body<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Fixed(reader, remaining) => read_exact_length(reader, buf, remaining),
            Self::Chunked(chunked) => chunked.read(buf),
        }
    }
}

fn read_exact_length(
    reader: &mut impl Read,
    buf: &mut [u8],
    remaining: &mut u64,
) -> io::Result<usize> {
    let limit = (*remaining).min(buf.len() as u64) as usize;
    if limit == 0 {
        return Ok(0);
    }
    let count = reader.read(&mut buf[..limit])?;
    if count == 0 {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
    }
    *remaining -= count as u64;
    Ok(count)
}

struct Chunked<'a, R> {
    reader: &'a mut R,
    remaining: u64,
    separator: bool,
    done: bool,
    line: Vec<u8>,
}

impl<R: BufRead> Read for Chunked<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid chunk framing");
            if self.separator {
                let mut ending = [0; 2];
                self.reader.read_exact(&mut ending)?;
                if &ending != b"\r\n" {
                    return Err(invalid());
                }
            }
            self.line.clear();
            self.reader.take(1024).read_until(b'\n', &mut self.line)?;
            self.remaining = match httparse::parse_chunk_size(&self.line) {
                Ok(httparse::Status::Complete((end, size))) if end == self.line.len() => size,
                _ => return Err(invalid()),
            };
            if self.remaining == 0 {
                let mut trailers = self.reader.take(MAX_HEAD as u64);
                loop {
                    self.line.clear();
                    trailers.read_until(b'\n', &mut self.line)?;
                    if self.line == b"\r\n" {
                        self.done = true;
                        return Ok(0);
                    }
                    if !self.line.ends_with(b"\r\n") {
                        return Err(invalid());
                    }
                }
            }
            self.separator = true;
        }
        read_exact_length(self.reader, buf, &mut self.remaining)
    }
}
