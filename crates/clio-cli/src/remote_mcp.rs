use std::borrow::Cow;
use std::collections::HashSet;
use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

use clio_core::settings::RemoteConfig;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader, Stdout};
use tokio::process::{Child, ChildStdout, Command as AsyncCommand};
use tokio::time::{Duration, Instant, sleep_until, timeout};

/// MCP requests may contain the 1 MiB memory payload plus JSON framing, but a
/// malformed client must not make the SSH bridge buffer an unbounded line.
///
/// The limit is sized for the worst-case *encoded* payload, not the decoded
/// one: JSON string escaping can expand a byte to six (`\u0000`-style), so a
/// legitimate 1 MiB payload can arrive as ~6 MiB of encoded line plus
/// envelope. The previous 2 MiB cap rejected such requests as malformed.
const MAX_MCP_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

// Responses may contain multiple records. Buffer one frame so that an
// interrupted reply can never corrupt the next JSON-RPC message.
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const MAX_PENDING: usize = 128;
const SSH_TIMEOUT: Duration = Duration::from_secs(12);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) fn run(
    host: &str,
    remote_binary: &str,
    remote_db: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    tracing::info!(
        target: "clio_remote_mcp",
        host,
        remote_binary,
        remote_db_override = remote_db.is_some(),
        "starting SSH bridge"
    );
    let mut command = ssh_command(host, false);
    command
        .arg(remote_command(
            remote_binary,
            remote_db,
            std::env::var("CLIO_MCP_TOOLS").ok().as_deref(),
        )?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());

    // The desktop app owns its own reconnect policy and needs transport EOF.
    let reconnect = std::env::var("CLIO_MCP_RECONNECT").as_deref() != Ok("0");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(bridge(command.into(), reconnect));
    // An outstanding stdin read runs on a blocking thread. Do not wait for
    // another keystroke when SSH has failed or the client output has closed.
    runtime.shutdown_background();
    result.map_err(|err| format!("SSH bridge to {host}: {err}").into())
}

struct Frames<R> {
    reader: BufReader<R>,
    line: Vec<u8>,
    limit: usize,
}

impl<R: AsyncRead + Unpin> Frames<R> {
    fn new(reader: R, limit: usize) -> Self {
        Self {
            reader: BufReader::new(reader),
            line: Vec::new(),
            limit,
        }
    }

    async fn next(&mut self) -> io::Result<Option<Vec<u8>>> {
        // select! can cancel this read after part of a frame. Retain the
        // bytes already read and count them towards the same limit.
        let remaining = self.limit + 1 - self.line.len();
        (&mut self.reader)
            .take(remaining as u64)
            .read_until(b'\n', &mut self.line)
            .await?;
        if self.line.len() > self.limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "MCP message exceeds the {} MiB bridge limit",
                    self.limit / (1024 * 1024)
                ),
            ));
        }
        Ok((!self.line.is_empty()).then(|| std::mem::take(&mut self.line)))
    }
}

// Ignore potentially large result bodies. A server request can use the
// same ID as a client request, so only a response retires a pending ID.
#[derive(Deserialize, Default)]
struct Header {
    id: Option<Value>,
    method: Option<String>,
}

struct Handshake {
    id: Value,
    request: Vec<u8>,
    protocol: Option<String>,
    initialized: Option<Vec<u8>>,
}

impl Handshake {
    fn complete(&self) -> bool {
        self.protocol.is_some() && self.initialized.is_some()
    }

    fn protocol_from(&self, reply: &[u8]) -> io::Result<String> {
        let message: Value = serde_json::from_slice(reply)?;
        message
            .pointer("/result/protocolVersion")
            .and_then(Value::as_str)
            .filter(|version| {
                !version.is_empty()
                    && message.get("id") == Some(&self.id)
                    && message.get("error").is_none()
                    && message.get("method").is_none()
            })
            .map(String::from)
            .ok_or_else(|| io::Error::other("MCP initialisation failed"))
    }
}

struct Connection {
    child: Child,
    output: Frames<ChildStdout>,
}

impl Connection {
    fn open(command: &mut AsyncCommand) -> io::Result<Self> {
        let mut child = command.kill_on_drop(true).spawn()?;
        let output = Frames::new(
            child.stdout.take().expect("piped SSH stdout"),
            MAX_RESPONSE_BYTES,
        );
        Ok(Self { child, output })
    }

    async fn send(&mut self, line: &[u8]) -> io::Result<()> {
        let stdin = self.child.stdin.as_mut().expect("open SSH stdin");
        timeout(SSH_TIMEOUT, stdin.write_all(line)).await?
    }

    async fn receive(&mut self) -> io::Result<(Header, Vec<u8>)> {
        let line = self
            .output
            .next()
            .await?
            .filter(|line| line.ends_with(b"\n"))
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "SSH connection closed"))?;
        let header = serde_json::from_slice(&line)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid MCP response"))?;
        Ok((header, line))
    }

    async fn restore(command: &mut AsyncCommand, handshake: &Handshake) -> io::Result<Self> {
        let mut connection = Self::open(command)?;
        connection.send(&handshake.request).await?;
        let (_, reply) = connection.receive().await?;
        let protocol = handshake.protocol_from(&reply)?;
        if handshake.protocol.as_ref() != Some(&protocol) {
            return Err(io::Error::other("MCP protocol changed"));
        }
        let initialized = handshake
            .initialized
            .as_deref()
            .expect("completed handshake");
        connection.send(initialized).await?;
        Ok(connection)
    }
}

async fn rpc_error(output: &mut Stdout, id: &Value, message: &str) -> io::Result<()> {
    let reply = json!({"jsonrpc":"2.0", "id":id, "error":{"code":-32000, "message":message}});
    output.write_all(format!("{reply}\n").as_bytes()).await?;
    output.flush().await
}

fn at_capacity(pending: &HashSet<Value>, id: &Value) -> bool {
    // Count retained ID bytes too, since a string ID can fill a whole frame.
    pending.len() >= MAX_PENDING
        || pending
            .iter()
            .chain([id])
            .filter_map(Value::as_str)
            .map(str::len)
            .sum::<usize>()
            > MAX_MCP_MESSAGE_BYTES
}

enum Event {
    Client(Option<Vec<u8>>),
    Server(io::Result<(Header, Vec<u8>)>),
    Timeout,
}

async fn bridge(mut command: AsyncCommand, reconnect: bool) -> io::Result<()> {
    let mut client = Frames::new(tokio::io::stdin(), MAX_MCP_MESSAGE_BYTES);
    let mut output = tokio::io::stdout();
    let mut server = Some(Connection::open(&mut command)?);
    let mut handshake: Option<Handshake> = None;
    let mut pending = HashSet::<Value>::new();
    let mut closing = false;
    let mut deadline = Instant::now();

    loop {
        let initialising = handshake.as_ref().is_some_and(|h| h.protocol.is_none());
        let event = tokio::select! {
            // Observe EOF and completed replies before sending another call.
            biased;
            _ = sleep_until(deadline), if closing || initialising => Event::Timeout,
            reply = async { server.as_mut().unwrap().receive().await }, if server.is_some() => Event::Server(reply),
            request = client.next(), if !closing => Event::Client(request?),
        };
        let failure = match event {
            Event::Timeout => io::Error::new(io::ErrorKind::TimedOut, "timed out waiting for SSH"),
            Event::Server(Err(error)) => error,
            Event::Server(Ok((header, reply))) => {
                output.write_all(&reply).await?;
                output.flush().await?;
                if let (None, Some(id)) = (header.method, header.id) {
                    pending.remove(&id);
                    if let Some(h) = handshake.as_mut().filter(|h| initialising && h.id == id) {
                        h.protocol = Some(h.protocol_from(&reply)?);
                    }
                }
                continue;
            }
            Event::Client(None) => {
                let Some(active) = &mut server else {
                    return Ok(());
                };
                drop(active.child.stdin.take());
                closing = true;
                deadline = Instant::now() + DRAIN_TIMEOUT;
                continue;
            }
            Event::Client(Some(line)) => {
                let header = serde_json::from_slice::<Header>(&line).unwrap_or_default();
                let method = header.method.as_deref();
                let id = header
                    .id
                    .as_ref()
                    .filter(|id| method.is_some() && (id.is_number() || id.is_string()));

                if server.is_none() {
                    // Notifications and replies belong to the dead session.
                    // Only a fresh request can start one bounded attempt.
                    let Some(id) = id else { continue };
                    let restore = Connection::restore(&mut command, handshake.as_ref().unwrap());
                    match timeout(SSH_TIMEOUT, restore).await {
                        Ok(Ok(connection)) => server = Some(connection),
                        _ => {
                            let message = "Could not reconnect to Clio. This request was not sent. Try again when the connection is available.";
                            rpc_error(&mut output, id, message).await?;
                            continue;
                        }
                    }
                }

                if let Some(id) = id {
                    if at_capacity(&pending, id) {
                        rpc_error(
                            &mut output,
                            id,
                            "Too many pending Clio requests. This request was not sent.",
                        )
                        .await?;
                        continue;
                    }
                    pending.insert(id.clone());
                    if method == Some("initialize") && handshake.is_none() {
                        handshake = Some(Handshake {
                            id: id.clone(),
                            request: line.clone(),
                            protocol: None,
                            initialized: None,
                        });
                        deadline = Instant::now() + SSH_TIMEOUT;
                    }
                } else if method == Some("notifications/initialized") && header.id.is_none() {
                    if let Some(h) = handshake.as_mut().filter(|h| h.initialized.is_none()) {
                        h.initialized = Some(line.clone());
                    }
                }

                // Even a failed write may have delivered bytes to the remote.
                match server.as_mut().unwrap().send(&rewrite_request(&line)).await {
                    Ok(()) => continue,
                    Err(error) => error,
                }
            }
        };

        let mut old = server.take().unwrap();
        let _ = old.child.kill().await;
        if closing && pending.is_empty() {
            return Ok(());
        }
        if !reconnect || !handshake.as_ref().is_some_and(Handshake::complete) {
            return Err(failure);
        }
        tracing::warn!(target: "clio_remote_mcp", %failure, "SSH disconnected");
        for id in pending.drain() {
            let message = "Clio disconnected. This request's outcome is unknown. Check for changes before retrying.";
            rpc_error(&mut output, &id, message).await?;
        }
        if closing {
            return Ok(());
        }
    }
}

pub(crate) fn run_cli(
    config: &RemoteConfig,
    args: &[OsString],
    namespace: Option<&str>,
    cwd: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let status = ssh_command(&config.host, true)
        .arg(remote_cli_command(config, args, namespace, cwd))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|err| format!("failed to run Clio CLI on {}: {err}", config.host))?;

    if !status.success() {
        return Err(format!("Clio CLI on {} exited with {status}", config.host).into());
    }
    Ok(())
}

fn ssh_command(host: &str, share_connection: bool) -> Command {
    let mut command = Command::new("ssh");
    command.args([
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "ClearAllForwardings=yes",
    ]);
    // Persistent MCP clients would otherwise consume every channel on the
    // multiplexed connection used by short-lived CLI and hook commands.
    if !share_connection {
        command.args([
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
            "-o",
            "ControlPersist=no",
        ]);
    }
    command.args(["--"]).arg(host);
    command
}

fn rewrite_request(line: &[u8]) -> Cow<'_, [u8]> {
    let Ok(mut request) = serde_json::from_slice::<Value>(line) else {
        return Cow::Borrowed(line);
    };
    if request.get("method").and_then(Value::as_str) != Some("tools/call") {
        return Cow::Borrowed(line);
    }
    let tool = request
        .get("params")
        .and_then(|params| params.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();

    let Some(arguments) = request
        .get_mut("params")
        .and_then(|params| params.get_mut("arguments"))
        .and_then(Value::as_object_mut)
    else {
        return Cow::Borrowed(line);
    };
    let should_detect_namespace = !(arguments
        .get("namespace")
        .is_some_and(|namespace| !namespace.is_null())
        || arguments.get("global").and_then(Value::as_bool) == Some(true));

    let cwd = arguments.get("cwd").and_then(Value::as_str);
    let detected = should_detect_namespace
        .then(|| cwd.and_then(|cwd| clio_core::context::detect_namespace(Path::new(cwd))))
        .flatten();
    let (namespace, scope) = if let Some(namespace) = arguments
        .get("namespace")
        .filter(|namespace| !namespace.is_null())
        .and_then(Value::as_str)
    {
        (namespace, "explicit")
    } else if arguments.get("global").and_then(Value::as_bool) == Some(true) {
        ("global", "global")
    } else if let Some(detected) = detected.as_ref() {
        (detected.namespace.as_str(), "detected")
    } else {
        ("global", "fallback")
    };
    tracing::debug!(
        target: "clio_remote_mcp",
        tool,
        namespace,
        scope,
        "forwarding MCP tool call"
    );

    if cwd.is_none() {
        return Cow::Borrowed(line);
    }

    arguments.remove("cwd");
    arguments.remove("_clio_namespace");
    if let Some(detected) = detected {
        arguments.insert(
            "_clio_namespace".to_string(),
            Value::String(detected.namespace),
        );
    }
    let mut rewritten = serde_json::to_vec(&request).expect("serialising JSON value cannot fail");
    if line.ends_with(b"\r\n") {
        rewritten.extend_from_slice(b"\r\n");
    } else if line.ends_with(b"\n") {
        rewritten.push(b'\n');
    }
    Cow::Owned(rewritten)
}

fn remote_command(remote_binary: &str, remote_db: Option<&str>, profile: Option<&str>) -> Result<String, String> {
    let profile = profile.map(str::trim);
    if !matches!(profile, None | Some("" | "core" | "full")) {
        return Err("CLIO_MCP_TOOLS must be 'core' or 'full'".into());
    }
    let mut parts = Vec::new();
    if remote_db.is_some() || profile.is_some() {
        parts.push("env".to_string());
    }
    if let Some(db) = remote_db {
        parts.push(format!("CLIO_DB_PATH={}", shell_quote(db)));
    }
    if let Some(profile) = profile {
        parts.push(format!("CLIO_MCP_TOOLS={}", shell_quote(profile)));
    }
    parts.push(shell_quote(remote_binary));
    Ok(parts.join(" "))
}

fn remote_cli_command(
    config: &RemoteConfig,
    args: &[OsString],
    namespace: Option<&str>,
    cwd: Option<&str>,
) -> String {
    let mut parts = vec![
        "env".to_string(),
        format!("CLIO_DB_PATH={}", shell_quote(&config.db_path)),
    ];
    if let Some(namespace) = namespace {
        parts.push(format!("CLIO_CONTEXT_NAMESPACE={}", shell_quote(namespace)));
    }
    if let Some(cwd) = cwd {
        parts.push(format!("CLIO_CONTEXT_CWD={}", shell_quote(cwd)));
        if let Some(host) = clio_core::context::local_host() {
            parts.push(format!("CLIO_CONTEXT_HOST={}", shell_quote(&host)));
        }
    }
    parts.push(shell_quote(&config.cli_binary));
    parts.extend(
        args.iter()
            .map(|argument| shell_quote(&argument.to_string_lossy())),
    );
    parts.join(" ")
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    fn namespace_dir() -> std::path::PathBuf {
        let unique = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("clio-remote-mcp-{}-{unique}", std::process::id()));
        fs::create_dir(&path).unwrap();
        fs::write(path.join(".clio-namespace"), "project:bridge-test\n").unwrap();
        path
    }

    #[test]
    fn remote_profile_is_forwarded_and_validated() {
        assert_eq!(remote_command("clio-mcp", None, Some("core")).unwrap(), "env CLIO_MCP_TOOLS='core' 'clio-mcp'");
        assert!(remote_command("clio-mcp", None, Some("core; touch /tmp/no")).is_err());
        assert!(remote_command("clio-mcp", None, Some("full")).is_ok());
    }

    #[test]
    fn long_lived_mcp_bridge_uses_a_dedicated_ssh_connection() {
        let dedicated: Vec<_> = ssh_command("atlas", false)
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let shared: Vec<_> = ssh_command("atlas", true)
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();

        for option in ["ControlMaster=no", "ControlPath=none", "ControlPersist=no"] {
            assert!(dedicated.iter().any(|arg| arg == option));
            assert!(!shared.iter().any(|arg| arg == option));
        }
    }

    #[test]
    fn injects_detected_namespace_when_public_namespace_is_absent_or_null() {
        let cwd = namespace_dir();
        for include_null_namespace in [false, true] {
            let mut request = serde_json::json!({
                "jsonrpc": "2.0",
                "method": "tools/call",
                "params": { "arguments": { "cwd": cwd.to_str().unwrap() } }
            });
            if include_null_namespace {
                request["params"]["arguments"]["namespace"] = Value::Null;
            }
            let mut line = serde_json::to_vec(&request).unwrap();
            line.extend_from_slice(b"\r\n");

            let rewritten = rewrite_request(&line);
            assert!(rewritten.ends_with(b"\r\n"));
            let value: Value = serde_json::from_slice(&rewritten).unwrap();
            let arguments = value["params"]["arguments"].as_object().unwrap();
            assert_eq!(arguments.contains_key("namespace"), include_null_namespace);
            assert!(!arguments.contains_key("cwd"));
            assert_eq!(arguments["_clio_namespace"], "project:bridge-test");
        }

        fs::remove_dir_all(cwd).unwrap();
    }

    #[test]
    fn removes_cwd_for_explicit_scope_and_leaves_other_inputs_untouched() {
        let cwd = namespace_dir();
        let cwd = serde_json::to_string(cwd.to_str().unwrap()).unwrap();
        let non_tool = serde_json::json!({
            "method": "initialize",
            "params": { "arguments": { "cwd": serde_json::from_str::<String>(&cwd).unwrap() } }
        })
        .to_string()
            + "\n";
        let scoped_lines = [
            format!(
                "{{ \"method\": \"tools/call\", \"params\": {{\"arguments\": {{\"cwd\":{cwd},\"namespace\":\"project:explicit\"}}}} }}\n"
            ),
            format!(
                "{{\"method\":\"tools/call\",\"params\":{{\"arguments\":{{\"cwd\":{cwd},\"global\":true}}}}}}\n"
            ),
        ];

        for line in scoped_lines {
            let rewritten = rewrite_request(line.as_bytes());
            assert!(matches!(&rewritten, Cow::Owned(_)));
            let value: Value = serde_json::from_slice(&rewritten).unwrap();
            let arguments = value["params"]["arguments"].as_object().unwrap();
            assert!(!arguments.contains_key("cwd"));
            assert!(!arguments.contains_key("_clio_namespace"));
            assert!(
                arguments.get("namespace").and_then(Value::as_str) == Some("project:explicit")
                    || arguments.get("global").and_then(Value::as_bool) == Some(true)
            );
        }

        for line in [non_tool, "not json at all\n".to_string()] {
            let rewritten = rewrite_request(line.as_bytes());
            assert!(matches!(&rewritten, Cow::Borrowed(_)));
            assert_eq!(rewritten.as_ref(), line.as_bytes());
        }

        fs::remove_dir_all(serde_json::from_str::<String>(&cwd).unwrap()).unwrap();
    }

    #[test]
    fn removes_undetected_local_cwd_before_forwarding() {
        let cwd = namespace_dir();
        fs::remove_file(cwd.join(".clio-namespace")).unwrap();
        let request = serde_json::json!({
            "method": "tools/call",
            "params": { "arguments": { "cwd": cwd.to_str().unwrap() } }
        });

        let line = request.to_string();
        let rewritten = rewrite_request(line.as_bytes());
        let value: Value = serde_json::from_slice(&rewritten).unwrap();
        let arguments = value["params"]["arguments"].as_object().unwrap();
        assert!(!arguments.contains_key("cwd"));
        assert!(!arguments.contains_key("_clio_namespace"));

        fs::remove_dir(cwd).unwrap();
    }

    #[tokio::test]
    async fn rejects_oversized_mcp_request_lines() {
        let input = vec![b'x'; MAX_MCP_MESSAGE_BYTES + 1];
        let mut frames = Frames::new(input.as_slice(), MAX_MCP_MESSAGE_BYTES);

        let error = frames.next().await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn pending_calls_are_bounded_by_count_and_total_id_bytes() {
        let mut requests: HashSet<_> = (1..MAX_PENDING).map(Value::from).collect();
        assert!(!at_capacity(&requests, &json!("last")));
        requests.insert(json!("last"));
        assert!(at_capacity(&requests, &json!("overflow")));

        let large = Value::String("x".repeat(MAX_MCP_MESSAGE_BYTES / 2));
        let mut requests = HashSet::from([large.clone()]);
        assert!(!at_capacity(&requests, &large));
        requests.insert(json!("extra"));
        assert!(at_capacity(&requests, &large));
    }

    #[tokio::test]
    async fn interrupted_reads_keep_partial_frames_and_their_size_limit() {
        let (mut writer, reader) = tokio::io::duplex(16);
        let mut lines = Frames::new(reader, 4);
        writer.write_all(b"abc").await.unwrap();

        tokio::select! {
            biased;
            _ = lines.next() => panic!("a partial frame must wait for its newline"),
            _ = std::future::ready(()) => {}
        }

        writer.write_all(b"d\n").await.unwrap();
        let error = lines.next().await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn quotes_remote_shell_arguments() {
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("/srv/clio's bin"), "'/srv/clio'\\''s bin'");
        assert_eq!(
            remote_command("/srv/clio's bin", Some("/srv/memory db"), None).unwrap(),
            "env CLIO_DB_PATH='/srv/memory db' '/srv/clio'\\''s bin'"
        );
        assert_eq!(remote_command("/srv/clio-mcp", None, None).unwrap(), "'/srv/clio-mcp'");
    }

    #[test]
    fn quotes_remote_cli_arguments_and_namespace() {
        let config = RemoteConfig {
            host: "atlas".into(),
            db_path: "/srv/memory db".into(),
            mcp_binary: "/srv/clio-mcp".into(),
            cli_binary: "/srv/clio's bin".into(),
            bridge_command: "/usr/local/bin/clio".into(),
        };
        let args = [
            OsString::from("recall"),
            OsString::from("--query"),
            OsString::from("Danny's notes"),
        ];

        assert_eq!(
            remote_cli_command(
                &config,
                &args,
                Some("project:clio"),
                Some("/deleted/worktree"),
            ),
            format!(
                "env CLIO_DB_PATH='/srv/memory db' CLIO_CONTEXT_NAMESPACE='project:clio' CLIO_CONTEXT_CWD='/deleted/worktree' CLIO_CONTEXT_HOST='{}' '/srv/clio'\\''s bin' 'recall' '--query' 'Danny'\\''s notes'",
                clio_core::context::local_host().unwrap()
            )
        );
    }
}
