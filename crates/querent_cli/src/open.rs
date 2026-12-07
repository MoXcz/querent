//! `open`: hand the running Querent window SQL or files, or read what it shows.

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

use serde_json::Value as Json;
use sql_config::handoff::{self, Request};

use crate::error::{CliError, ErrorKind};

/// A window that listens accepts at once; this is for one that is gone.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// The window answers from its UI thread, which waits at most 10 s itself.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);

pub fn send(request: &Request) -> Result<String, CliError> {
    let config_dir = crate::run::config_dir()?;
    let endpoint = handoff::read_endpoint(&config_dir).map_err(|_| not_running())?;
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port));
    let stream =
        TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).map_err(|_| not_running())?;
    stream.set_read_timeout(Some(ANSWER_TIMEOUT))?;
    let line =
        serde_json::to_string(request).map_err(|error| CliError::new(ErrorKind::Io, error))?;
    let reply = exchange(stream, &endpoint.token, &line).map_err(|error| {
        if matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ) {
            CliError::new(ErrorKind::Timeout, "the Querent window did not answer")
        } else if matches!(
            error.kind(),
            std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::BrokenPipe
        ) {
            busy()
        } else {
            CliError::from(error)
        }
    })?;
    // The window hangs up without answering when it already serves many clients.
    if reply.is_empty() {
        return Err(busy());
    }
    let reply: Json = serde_json::from_str(&reply).map_err(|_| {
        CliError::new(
            ErrorKind::Io,
            "the Querent window sent an answer this version cannot read",
        )
        .with_hint("Update querent-cli to the version of the Querent app")
    })?;
    match reply.get("error") {
        Some(error) => Err(window_error(error)),
        None => Ok(reply.to_string()),
    }
}

/// Sends the token and the request, and reads the answer line.
fn exchange(mut stream: TcpStream, token: &str, line: &str) -> std::io::Result<String> {
    write!(stream, "{token}\n{line}\n")?;
    stream.flush()?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply)?;
    Ok(reply)
}

fn busy() -> CliError {
    CliError::new(
        ErrorKind::Timeout,
        "the Querent window hung up without answering",
    )
    .with_hint("It serves a few commands at once; try again in a moment")
}

fn not_running() -> CliError {
    CliError::new(ErrorKind::NotRunning, "no Querent window is running")
        .with_hint("Ask the user to start Querent, then try again")
}

/// The window's refusal, in this command's kinds.
fn window_error(error: &Json) -> CliError {
    let text = |key: &str| error.get(key).and_then(Json::as_str);
    let kind = text("kind")
        .and_then(ErrorKind::from_name)
        .unwrap_or(ErrorKind::Io);
    let refused = CliError::new(kind, text("message").unwrap_or("the window refused"));
    match text("hint") {
        Some(hint) => refused.with_hint(hint),
        None => refused,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_window_refusal_keeps_its_kind_and_hint() {
        let refused = window_error(&json!({
            "kind": "agent_access_off",
            "message": "no",
            "hint": "tick Agents",
        }));
        assert_eq!(refused.kind, ErrorKind::AgentAccessOff);
        assert_eq!(refused.hint.as_deref(), Some("tick Agents"));
        assert_eq!(
            window_error(&json!({ "kind": "nonsense" })).kind,
            ErrorKind::Io
        );
    }
}
