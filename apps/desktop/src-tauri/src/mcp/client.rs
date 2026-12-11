//! The MCP client: rmcp over a sandboxed server's stdin and stdout, or over streamable HTTP.

use super::{
    redact::{contains_secret, redact_text},
    McpError, MAX_LINE_BYTES, MAX_RESULT_BYTES,
};
use crate::execution::session::{ServerProcess, SessionSandbox, StderrTail};
use reqwest::header::{HeaderName, HeaderValue};
use rmcp::{
    model::{CallToolRequestParams, CallToolResult, ContentBlock, Tool},
    service::{NotificationContext, RunningService, ServiceError},
    transport::{
        async_rw::AsyncRwTransport, streamable_http_client::StreamableHttpClientTransportConfig,
        StreamableHttpClientTransport,
    },
    ClientHandler, RoleClient, ServiceExt,
};
use serde_json::{Map, Value};
use std::{
    collections::HashMap,
    error::Error,
    future::Future,
    io::{self, BufRead, BufReader, Read, Write},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    runtime::Handle,
};

const BRIDGE_BYTES: usize = 64 * 1024;
const INTERRUPT_POLL: Duration = Duration::from_millis(100);

/// One tool call's result, as Turing passes it on: text only, redacted and bounded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CallOutcome {
    pub text: String,
    pub is_error: bool,
    pub sent_bytes: usize,
    /// The result text's size before redaction and truncation.
    pub result_bytes: usize,
    pub truncated: bool,
}

struct Handler {
    list_changed: Arc<AtomicBool>,
}

impl ClientHandler for Handler {
    fn on_tool_list_changed(
        &self,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + Send + '_ {
        self.list_changed.store(true, SeqCst);
        std::future::ready(())
    }
}

pub(crate) struct Connection {
    service: RunningService<RoleClient, Handler>,
    list_changed: Arc<AtomicBool>,
    /// Set when a stdio server breaks the line protocol (a non-JSON or oversized line).
    broken: Arc<AtomicBool>,
    /// `None` for HTTP, and once stopped.
    process: Mutex<Option<ServerProcess>>,
    sandbox: Option<SessionSandbox>,
    stderr: StderrTail,
    /// Values redacted from results and errors.
    secrets: Vec<String>,
    /// Bounds a tools/list as it bounded initialize.
    list_timeout: Duration,
    /// Each tool's identity as this session last listed it. Calls on this session are checked
    /// against it, never against the cache another workspace's session may have overwritten.
    identities: Mutex<std::collections::BTreeMap<String, String>>,
}

impl Connection {
    /// Speaks MCP over the server's stdin and stdout. A line that is not JSON, or longer than
    /// `MAX_LINE_BYTES`, ends the connection with `ProtocolError`.
    pub(crate) async fn connect_stdio(
        mut process: ServerProcess,
        secrets: Vec<String>,
        init_timeout: Duration,
    ) -> Result<Self, McpError> {
        let (stdin, stdout) = process.take_io();
        let broken = Arc::new(AtomicBool::new(false));
        let runtime = Handle::current();
        let (client_read, from_server) = tokio::io::duplex(BRIDGE_BYTES);
        let (to_server, client_write) = tokio::io::duplex(BRIDGE_BYTES);
        let (stdout_runtime, stdout_broken) = (runtime.clone(), Arc::clone(&broken));
        thread::Builder::new()
            .name("mcp-stdout".into())
            .spawn(move || forward_stdout(stdout, from_server, &stdout_runtime, &stdout_broken))
            .map_err(|_| McpError::StartFailed)?;
        thread::Builder::new()
            .name("mcp-stdin".into())
            .spawn(move || forward_stdin(to_server, stdin, &runtime))
            .map_err(|_| McpError::StartFailed)?;
        let transport = AsyncRwTransport::new_client(client_read, client_write)
            .with_max_line_length(MAX_LINE_BYTES);
        let (sandbox, stderr) = (Some(process.sandbox()), process.stderr());
        let list_changed = Arc::default();
        let service = initialize(transport, init_timeout, &list_changed, &broken).await?;
        Ok(Self {
            service,
            list_changed,
            broken,
            process: Mutex::new(Some(process)),
            sandbox,
            stderr,
            secrets,
            list_timeout: init_timeout,
            identities: Mutex::default(),
        })
    }

    /// Speaks streamable HTTP to `url`, sending `headers` (secret values) with every request
    /// and never following a redirect.
    pub(crate) async fn connect_http(
        url: reqwest::Url,
        headers: Vec<(String, String)>,
        init_timeout: Duration,
    ) -> Result<Self, McpError> {
        Self::connect_http_with(reqwest::Client::builder(), url, headers, init_timeout).await
    }

    /// `builder` is a test seam: whatever proxy it carries is cleared.
    pub(crate) async fn connect_http_with(
        builder: reqwest::ClientBuilder,
        url: reqwest::Url,
        headers: Vec<(String, String)>,
        init_timeout: Duration,
    ) -> Result<Self, McpError> {
        let mut custom = HashMap::new();
        for (name, value) in &headers {
            let name = HeaderName::try_from(name).map_err(|_| McpError::InvalidSecretName)?;
            let mut value =
                HeaderValue::from_str(value).map_err(|_| McpError::InvalidDefinition)?;
            value.set_sensitive(true);
            custom.insert(name, value);
        }
        // Secret headers go only to the server's own URL: never to a proxy or a redirect.
        let client = builder
            .no_proxy()
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| McpError::StartFailed)?;
        let config = StreamableHttpClientTransportConfig::with_uri(url.as_str())
            .custom_headers(custom)
            .max_json_response_size(MAX_LINE_BYTES)
            .max_sse_event_size(MAX_LINE_BYTES);
        let transport = StreamableHttpClientTransport::with_client(client, config);
        let list_changed = Arc::default();
        let broken = Arc::default();
        let service = initialize(transport, init_timeout, &list_changed, &broken).await?;
        Ok(Self {
            service,
            list_changed,
            broken,
            process: Mutex::new(None),
            sandbox: None,
            stderr: StderrTail::default(),
            secrets: headers.into_iter().map(|(_, value)| value).collect(),
            list_timeout: init_timeout,
            identities: Mutex::default(),
        })
    }

    /// Every tool the server lists, sorted by name.
    pub(crate) async fn list_tools(&self) -> Result<Vec<Tool>, McpError> {
        let mut tools = tokio::time::timeout(self.list_timeout, self.service.list_all_tools())
            .await
            .map_err(|_| McpError::CallTimeout)?
            .map_err(|error| self.service_error(&error))?;
        if self
            .secrets
            .iter()
            .any(|secret| secret.len() >= super::redact::MIN_SECRET_LEN)
        {
            // Dropping a tool keeps its invokable name and input schema intact for every
            // tool we do expose. Rewriting those fields would change the call contract.
            tools.retain(|tool| {
                serde_json::to_value(tool)
                    .is_ok_and(|value| !contains_secret(&value, &self.secrets))
            });
        }
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(tools)
    }

    /// Calls `name`, ending early on `timeout` or once `interrupted()` holds; either way the
    /// server is sent `notifications/cancelled`.
    pub(crate) async fn call_tool(
        &self,
        name: &str,
        arguments: Map<String, Value>,
        timeout: Duration,
        interrupted: &(dyn Fn() -> bool + Sync),
    ) -> Result<CallOutcome, McpError> {
        let sent_bytes = serde_json::to_vec(&arguments).map_or(0, |bytes| bytes.len());
        let params = CallToolRequestParams::new(name.to_owned()).with_arguments(arguments);
        // Dropping rmcp's call future sends the cancellation.
        let result = tokio::select! {
            result = self.service.call_tool(params) => result,
            () = tokio::time::sleep(timeout) => return Err(McpError::CallTimeout),
            () = until(interrupted) => return Err(McpError::Cancelled),
        };
        let (text, is_error) = match result {
            Ok(result) => (result_text(&result), result.is_error.unwrap_or(false)),
            // The server's own JSON-RPC error goes back to the model like a failed call.
            Err(ServiceError::McpError(error)) => (error.message.into_owned(), true),
            Err(error) => return Err(self.service_error(&error)),
        };
        let result_bytes = text.len();
        let secrets: Vec<&str> = self.secrets.iter().map(String::as_str).collect();
        let (text, truncated) = bound(redact_text(&text, &secrets));
        Ok(CallOutcome {
            text,
            is_error,
            sent_bytes,
            result_bytes,
            truncated,
        })
    }

    /// Whether the server signalled a changed tool list since the last call; clears the flag.
    /// Records the identities of the tools this session just listed, replacing the last list.
    pub(crate) fn remember_tools<'a>(&self, tools: impl IntoIterator<Item = (&'a str, &'a str)>) {
        let listed = tools
            .into_iter()
            .map(|(name, identity)| (name.to_owned(), identity.to_owned()))
            .collect();
        *self
            .identities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = listed;
    }

    /// Every tool this session last listed, with its identity, sorted by name.
    pub(crate) fn listed_tools(&self) -> Vec<(String, String)> {
        self.identities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(name, identity)| (name.clone(), identity.clone()))
            .collect()
    }

    /// The identity of `tool` as this session last listed it; `None` if it was not listed.
    pub(crate) fn tool_identity(&self, tool: &str) -> Option<String> {
        self.identities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(tool)
            .cloned()
    }

    pub(crate) fn take_list_changed(&self) -> bool {
        self.list_changed.swap(false, SeqCst)
    }

    pub(crate) fn alive(&self) -> bool {
        let process = match self.process.lock() {
            Ok(mut process) => match process.as_mut() {
                Some(process) => !process.exited(),
                None => self.sandbox.is_none(),
            },
            Err(_) => false,
        };
        process
            && !self.broken.load(SeqCst)
            && !self.service.is_closed()
            && !self.service.is_transport_closed()
    }

    /// `None` for HTTP servers.
    pub(crate) fn sandbox(&self) -> Option<SessionSandbox> {
        self.sandbox
    }

    #[cfg(test)]
    pub(crate) fn stderr_tail(&self) -> Vec<String> {
        self.stderr.lines()
    }

    pub(super) fn stderr(&self) -> StderrTail {
        self.stderr.clone()
    }

    /// Ends the connection and kills the server's process tree, then revokes `grants`.
    pub(super) fn terminate(&self, grants: &[String]) -> io::Result<()> {
        self.service.cancellation_token().cancel();
        let process = self
            .process
            .lock()
            .ok()
            .and_then(|mut process| process.take());
        process.map_or(Ok(()), |process| process.stop(grants))
    }

    #[cfg(test)]
    pub(crate) async fn close(self) {
        let _ = self.terminate(&[]);
        let _ = self.service.cancel().await;
    }

    fn service_error(&self, error: &ServiceError) -> McpError {
        match error {
            _ if self.broken.load(SeqCst) => McpError::ProtocolError,
            ServiceError::TransportClosed | ServiceError::TransportSend(_) => {
                McpError::ServerFailed
            }
            _ => McpError::ProtocolError,
        }
    }
}

async fn initialize<T, E, A>(
    transport: T,
    timeout: Duration,
    list_changed: &Arc<AtomicBool>,
    broken: &AtomicBool,
) -> Result<RunningService<RoleClient, Handler>, McpError>
where
    T: rmcp::transport::IntoTransport<RoleClient, E, A>,
    E: Error + Send + Sync + 'static,
{
    let handler = Handler {
        list_changed: Arc::clone(list_changed),
    };
    match tokio::time::timeout(timeout, handler.serve(transport)).await {
        Ok(Ok(service)) => Ok(service),
        Err(_) => Err(McpError::InitTimeout),
        Ok(Err(_)) if broken.load(SeqCst) => Err(McpError::ProtocolError),
        Ok(Err(error)) => Err(init_error(&error)),
    }
}

/// A server that closed or could not be reached failed; anything else broke the protocol.
fn init_error(error: &rmcp::service::ClientInitializeError) -> McpError {
    use rmcp::service::ClientInitializeError::{ConnectionClosed, TransportError};
    fn unreachable(error: &(dyn Error + 'static)) -> bool {
        std::iter::successors(Some(error), |error| (*error).source()).any(|error| {
            error.is::<io::Error>()
                || error
                    .downcast_ref::<reqwest::Error>()
                    .is_some_and(|error| error.is_connect() || error.is_timeout())
        })
    }
    match error {
        ConnectionClosed(_) => McpError::ServerFailed,
        TransportError { error, .. } if unreachable(&*error.error) => McpError::ServerFailed,
        _ => McpError::ProtocolError,
    }
}

async fn until(interrupted: &(dyn Fn() -> bool + Sync)) {
    while !interrupted() {
        tokio::time::sleep(INTERRUPT_POLL).await;
    }
}

fn result_text(result: &CallToolResult) -> String {
    let parts: Vec<&str> = result
        .content
        .iter()
        .map(|content| match content {
            ContentBlock::Text(text) => text.text.as_str(),
            ContentBlock::Image(_) => "[image omitted]",
            ContentBlock::Audio(_) => "[audio omitted]",
            _ => "[resource omitted]",
        })
        .collect();
    parts.join("\n")
}

pub(crate) fn bound(text: String) -> (String, bool) {
    if text.len() <= MAX_RESULT_BYTES {
        return (text, false);
    }
    let cut = text.floor_char_boundary(MAX_RESULT_BYTES);
    let omitted = text.len() - cut;
    (
        format!(
            "{}\n[Turing truncated this result: {omitted} bytes omitted]",
            &text[..cut]
        ),
        true,
    )
}

/// Copies whole JSON lines from the server to rmcp. Anything else marks the connection broken
/// and closes rmcp's side, so a banner or an endless line fails fast instead of hanging.
fn forward_stdout(
    stdout: Box<dyn Read + Send>,
    mut to_client: DuplexStream,
    runtime: &Handle,
    broken: &AtomicBool,
) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        let limit = MAX_LINE_BYTES as u64 + 1;
        match (&mut reader).take(limit).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let oversized = line.len() > MAX_LINE_BYTES && line.last() != Some(&b'\n');
        let body = line.trim_ascii();
        if oversized
            || !body.is_empty() && serde_json::from_slice::<serde::de::IgnoredAny>(body).is_err()
        {
            broken.store(true, SeqCst);
            return;
        }
        if runtime.block_on(to_client.write_all(&line)).is_err() {
            return;
        }
    }
}

/// Copies rmcp's messages to the server's stdin until either side closes.
fn forward_stdin(
    mut from_client: DuplexStream,
    mut stdin: Box<dyn Write + Send>,
    runtime: &Handle,
) {
    let mut buffer = vec![0; BRIDGE_BYTES];
    loop {
        let read = match runtime.block_on(from_client.read(&mut buffer)) {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        if stdin
            .write_all(&buffer[..read])
            .and_then(|()| stdin.flush())
            .is_err()
        {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_oversized_line_breaks_the_connection_even_when_it_is_json() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let huge = format!("\"{}\"", "x".repeat(MAX_LINE_BYTES));
        let stdout = format!("{{\"a\":1}}\n{huge}\n{{\"b\":2}}\n");
        let (mut client, server) = tokio::io::duplex(BRIDGE_BYTES);
        let broken = AtomicBool::new(false);
        forward_stdout(
            Box::new(io::Cursor::new(stdout)),
            server,
            runtime.handle(),
            &broken,
        );
        assert!(broken.load(SeqCst));
        let mut forwarded = Vec::new();
        runtime
            .block_on(client.read_to_end(&mut forwarded))
            .unwrap();
        assert_eq!(forwarded, b"{\"a\":1}\n");
    }

    #[test]
    fn results_are_cut_on_a_character_boundary_with_the_marker() {
        let (short, cut) = bound("ok".into());
        assert_eq!((short.as_str(), cut), ("ok", false));
        let text = format!("{}é", "x".repeat(MAX_RESULT_BYTES - 1));
        let (bounded, cut) = bound(text);
        assert!(cut);
        assert_eq!(
            bounded,
            format!(
                "{}\n[Turing truncated this result: 2 bytes omitted]",
                "x".repeat(MAX_RESULT_BYTES - 1)
            )
        );
    }
}
