//! The window's end of `querent-cli open`: a loopback listener whose port and
//! token sit in an owner-only file (`sql_config::handoff`). A client sends the
//! token, then one request line; the UI thread answers it and the listener
//! writes the answer back.

use std::io::{BufRead as _, BufReader, Read, Write as _};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value as Json, json};
use sql_config::handoff::{self, Endpoint, Request};

/// The token line: 64 hex digits and a line break, with room to spare.
const MAX_TOKEN_BYTES: u64 = 128;
/// SQL files are small; a line with no end must not grow without bound.
const MAX_REQUEST_BYTES: u64 = 16 * 1024 * 1024;
/// How long a client gets to send everything, however slowly it trickles.
const READ_DEADLINE: Duration = Duration::from_secs(10);
/// How long the window gets to answer; a request past it is dropped unanswered.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
/// What is read and dropped after answering, so closing does not reset the
/// connection before the client reads the answer (Windows does on unread bytes).
const MAX_DRAINED_BYTES: u64 = 64 * 1024;
const DRAIN_DEADLINE: Duration = Duration::from_secs(1);
/// Clients served at once; more are dropped, and the command reports the window busy.
const MAX_CLIENTS: usize = 8;

/// A request for the UI thread, where its answer goes, and when the client stops waiting.
pub(crate) struct Asked {
    pub request: Request,
    pub reply: std::sync::mpsc::Sender<Json>,
    pub deadline: Instant,
}

/// Stops the listener and removes the endpoint file when the window goes.
pub(crate) struct Listening {
    config_dir: PathBuf,
    token: String,
    port: u16,
    stopped: Arc<AtomicBool>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        // Wakes the accept loop so it sees the flag.
        let address = (Ipv4Addr::LOCALHOST, self.port).into();
        if let Err(error) = TcpStream::connect_timeout(&address, Duration::from_millis(200)) {
            tracing::debug!(%error, "could not wake the handoff listener");
        }
        handoff::remove_endpoint(&self.config_dir, &self.token);
    }
}

/// Starts listening and publishes the endpoint. A window that cannot listen
/// still works; the command then says none is running.
pub(crate) fn serve(
    config_dir: PathBuf,
) -> Option<(Listening, tokio::sync::mpsc::UnboundedReceiver<Asked>)> {
    let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) {
        Ok(listener) => listener,
        Err(error) => {
            tracing::warn!(%error, "could not listen for querent-cli open");
            return None;
        }
    };
    let token = new_token()?;
    let port = listener.local_addr().ok()?.port();
    let endpoint = Endpoint {
        port,
        token: token.clone(),
    };
    if let Err(error) = handoff::write_endpoint(&config_dir, &endpoint) {
        tracing::warn!(%error, "could not write the endpoint file");
        return None;
    }
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let stopped = Arc::new(AtomicBool::new(false));
    let accepting = Accepting {
        token: token.clone(),
        sender,
        stopped: stopped.clone(),
        clients: Arc::new(AtomicUsize::new(0)),
    };
    let spawned = std::thread::Builder::new()
        .name("querent-handoff".into())
        .spawn(move || accepting.run(&listener));
    if let Err(error) = spawned {
        tracing::warn!(%error, "could not start the handoff listener");
        handoff::remove_endpoint(&config_dir, &token);
        return None;
    }
    Some((
        Listening {
            config_dir,
            token,
            port,
            stopped,
        },
        receiver,
    ))
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn new_token() -> Option<String> {
    let mut bytes = [0u8; 32];
    if let Err(error) = getrandom::fill(&mut bytes) {
        tracing::warn!(%error, "no randomness for the handoff token");
        return None;
    }
    Some(
        bytes
            .iter()
            .flat_map(|byte| [HEX[usize::from(byte >> 4)], HEX[usize::from(byte & 15)]])
            .map(char::from)
            .collect(),
    )
}

struct Accepting {
    token: String,
    sender: tokio::sync::mpsc::UnboundedSender<Asked>,
    stopped: Arc<AtomicBool>,
    clients: Arc<AtomicUsize>,
}

impl Accepting {
    fn run(&self, listener: &TcpListener) {
        for stream in listener.incoming() {
            if self.stopped.load(Ordering::SeqCst) {
                return;
            }
            let stream = match stream {
                Ok(stream) => stream,
                Err(error) => {
                    tracing::debug!(%error, "handoff accept failed");
                    continue;
                }
            };
            if self.clients.fetch_add(1, Ordering::SeqCst) >= MAX_CLIENTS {
                self.clients.fetch_sub(1, Ordering::SeqCst);
                continue;
            }
            let token = self.token.clone();
            let sender = self.sender.clone();
            let clients = self.clients.clone();
            let spawned = std::thread::Builder::new()
                .name("querent-handoff-client".into())
                .spawn(move || {
                    if let Err(error) = answer(stream, &token, &sender) {
                        tracing::debug!(%error, "handoff client went away");
                    }
                    clients.fetch_sub(1, Ordering::SeqCst);
                });
            if let Err(error) = spawned {
                self.clients.fetch_sub(1, Ordering::SeqCst);
                tracing::warn!(%error, "could not answer a handoff client");
            }
        }
    }
}

/// Reads from the client until `deadline`, however the bytes are spaced.
struct Deadline<'a> {
    stream: &'a TcpStream,
    deadline: Instant,
}

impl Read for Deadline<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        (&mut self.stream).read(buffer)
    }
}

fn answer(
    mut stream: TcpStream,
    token: &str,
    sender: &tokio::sync::mpsc::UnboundedSender<Asked>,
) -> std::io::Result<()> {
    stream.set_write_timeout(Some(READ_DEADLINE))?;
    let mut reader = BufReader::new(Deadline {
        stream: &stream,
        deadline: Instant::now() + READ_DEADLINE,
    });
    let mut sent_token = String::new();
    (&mut reader)
        .take(MAX_TOKEN_BYTES)
        .read_line(&mut sent_token)?;
    let reply = if handoff::tokens_match(sent_token.trim_end(), token) {
        let mut line = String::new();
        (&mut reader).take(MAX_REQUEST_BYTES).read_line(&mut line)?;
        if line.ends_with('\n') {
            match serde_json::from_str::<Request>(&line) {
                Ok(request) => ask_window(request, sender),
                Err(_) => refusal("argument", "not a querent-cli request", None),
            }
        } else {
            refusal(
                "argument",
                "the request is over 16 MB or cut short",
                Some("Send less SQL at once"),
            )
        }
    } else {
        // A stale endpoint file can point at a port another program took.
        refusal(
            "not_running",
            "the program at the endpoint is not this user's Querent window",
            Some("Ask the user to start Querent, then try again"),
        )
    };
    writeln!(stream, "{reply}")?;
    stream.flush()?;
    stream.shutdown(std::net::Shutdown::Write).ok();
    let mut rest = Deadline {
        stream: &stream,
        deadline: Instant::now() + DRAIN_DEADLINE,
    }
    .take(MAX_DRAINED_BYTES);
    // The client may already have hung up; either way the answer is sent.
    std::io::copy(&mut rest, &mut std::io::sink()).ok();
    Ok(())
}

fn ask_window(request: Request, sender: &tokio::sync::mpsc::UnboundedSender<Asked>) -> Json {
    let (reply, answer) = std::sync::mpsc::channel();
    let asked = Asked {
        request,
        reply,
        deadline: Instant::now() + ANSWER_TIMEOUT,
    };
    if sender.send(asked).is_err() {
        return refusal("not_running", "the Querent window closed", None);
    }
    answer.recv_timeout(ANSWER_TIMEOUT).unwrap_or_else(|_| {
        refusal(
            "timeout",
            "the Querent window did not answer; nothing was opened",
            Some("It may be busy or showing a dialog; try again"),
        )
    })
}

/// An answer the command reports as an error of `kind`.
pub(crate) fn refusal(kind: &str, message: &str, hint: Option<&str>) -> Json {
    json!({ "error": { "kind": kind, "message": message, "hint": hint } })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(port: u16, lines: &str) -> Json {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        write!(stream, "{lines}").unwrap();
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply).unwrap();
        serde_json::from_str(&reply).unwrap()
    }

    #[test]
    fn answers_only_requests_with_the_token() {
        let folder = std::env::temp_dir().join(format!("querent_handoff_{}", std::process::id()));
        let (listening, mut receiver) = serve(folder.clone()).unwrap();
        let endpoint = handoff::read_endpoint(&folder).unwrap();
        std::thread::spawn(move || {
            while let Some(asked) = receiver.blocking_recv() {
                let state = asked.request == Request::State { active: false };
                asked.reply.send(json!({ "asked": state })).ok();
            }
        });
        let state = r#"{"kind":"state","active":false}"#;
        let wrong = send(endpoint.port, &format!("nope\n{state}\n"));
        assert_eq!(wrong["error"]["kind"], "not_running");
        let http = send(endpoint.port, "GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(http["error"]["kind"], "not_running");
        let garbled = send(endpoint.port, &format!("{}\nnot json\n", endpoint.token));
        assert_eq!(garbled["error"]["kind"], "argument");
        let asked = send(endpoint.port, &format!("{}\n{state}\n", endpoint.token));
        assert_eq!(asked["asked"], true);
        drop(listening);
        assert!(handoff::read_endpoint(&folder).is_err());
        std::fs::remove_dir_all(&folder).ok();
    }
}
