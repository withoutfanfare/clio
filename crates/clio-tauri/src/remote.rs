use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::model::{CallToolRequestParams, CallToolResult, RawContent};
use rmcp::transport::TokioChildProcess;
use rmcp::{Peer, RoleClient, ServiceExt};
use serde::de::DeserializeOwned;

use crate::CommandError;

const REMOTE_HOST_ENV: &str = "CLIO_REMOTE_HOST";
const REMOTE_DB_ENV: &str = "CLIO_REMOTE_DB_PATH";
const REMOTE_BINARY_ENV: &str = "CLIO_REMOTE_BINARY";
const REMOTE_COMMAND_ENV: &str = "CLIO_REMOTE_COMMAND";
#[cfg(not(test))]
const REMOTE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(not(test))]
const REMOTE_OPERATION_TIMEOUT: Duration = Duration::from_secs(60);
#[cfg(test)]
const REMOTE_CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
#[cfg(test)]
const REMOTE_OPERATION_TIMEOUT: Duration = Duration::from_secs(1);

pub struct RemoteConfig {
    pub host: String,
    pub db_path: String,
    pub remote_binary: String,
    pub command: String,
    pub settings_command: Option<String>,
}

impl RemoteConfig {
    pub fn from_env() -> Result<Self, String> {
        Ok(Self {
            host: required_env(REMOTE_HOST_ENV)?,
            db_path: required_env(REMOTE_DB_ENV)?,
            remote_binary: required_env(REMOTE_BINARY_ENV)?,
            command: std::env::var(REMOTE_COMMAND_ENV).unwrap_or_else(|_| "clio".into()),
            settings_command: None,
        })
    }

    pub fn from_settings(config: &clio_core::settings::RemoteConfig) -> Result<Self, String> {
        config.validate().map_err(|error| error.to_string())?;
        Ok(Self {
            host: config.host.clone(),
            db_path: config.db_path.clone(),
            remote_binary: config.mcp_binary.clone(),
            command: config.bridge_command.clone(),
            settings_command: Some(config.bridge_command.clone()),
        })
    }
}

fn required_env(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("{name} is required when {REMOTE_HOST_ENV} enables remote mode"))
}

pub struct RemoteState {
    host: String,
    db_path: String,
    config: Option<Box<RemoteConfig>>,
    // None means the application is shutting down. Never reopen this route.
    bridge: Mutex<Option<Arc<Bridge>>>,
    reconnect: tokio::sync::Mutex<()>,
    stopped: tokio::sync::watch::Sender<bool>,
}

struct Bridge {
    peer: Option<Peer<RoleClient>>,
    last_error: Mutex<Option<String>>,
    shutdown: Mutex<Option<rmcp::service::RunningServiceCancellationToken>>,
}

impl Bridge {
    async fn open(config: &RemoteConfig) -> Arc<Self> {
        let mut command = tokio::process::Command::new(&config.command);
        // The desktop owns reconnects and only retries fresh reads.
        command.env("CLIO_MCP_RECONNECT", "0");
        command.env_remove("CLIO_MCP_TOOLS").kill_on_drop(true);
        command.args([
            "--db-path",
            &config.db_path,
            "remote-mcp",
            &config.host,
            "--remote-binary",
            &config.remote_binary,
        ]);

        let result = tokio::time::timeout(REMOTE_CONNECT_TIMEOUT, async {
            let transport = TokioChildProcess::new(command)
                .map_err(|e| format!("failed to start {}: {e}", config.command))?;
            let service = ().serve(transport).await.map_err(|e| e.to_string())?;
            let peer = service.peer().clone();
            let shutdown = service.cancellation_token();
            Ok::<_, String>((service, peer, shutdown))
        })
        .await
        .map_err(|_| timeout_error("bridge connection", REMOTE_CONNECT_TIMEOUT))
        .and_then(|result| result);

        match result {
            Ok((service, peer, shutdown)) => {
                let bridge = Arc::new(Self {
                    peer: Some(peer),
                    last_error: Mutex::new(None),
                    shutdown: Mutex::new(Some(shutdown)),
                });
                let weak = Arc::downgrade(&bridge);
                tauri::async_runtime::spawn(async move {
                    let reason = service.waiting().await;
                    if let Some(bridge) = weak.upgrade() {
                        bridge.stop(format!("Atlas bridge stopped: {reason:?}"));
                    }
                });
                bridge
            }
            Err(error) => Self::failed(error),
        }
    }

    fn failed(error: String) -> Arc<Self> {
        Arc::new(Self {
            peer: None,
            last_error: Mutex::new(Some(error)),
            shutdown: Mutex::new(None),
        })
    }

    fn connected(&self) -> bool {
        self.peer
            .as_ref()
            .is_some_and(|peer| !peer.is_transport_closed())
            && self.shutdown.lock().is_ok_and(|token| token.is_some())
    }

    fn stop(&self, error: String) {
        if let Ok(mut last) = self.last_error.lock() {
            last.get_or_insert(error);
        }
        if let Ok(mut token) = self.shutdown.lock() {
            if let Some(token) = token.take() {
                token.cancel();
            }
        }
    }

    fn error(&self) -> String {
        self.last_error
            .lock()
            .ok()
            .and_then(|error| error.clone())
            .unwrap_or_else(|| "Atlas bridge is not connected".into())
    }
}

impl RemoteState {
    pub async fn connect(config: RemoteConfig) -> Self {
        let bridge = Bridge::open(&config).await;
        Self {
            host: config.host.clone(),
            db_path: config.db_path.clone(),
            config: Some(Box::new(config)),
            bridge: Mutex::new(Some(bridge)),
            reconnect: tokio::sync::Mutex::new(()),
            stopped: tokio::sync::watch::channel(false).0,
        }
    }

    pub fn disconnected(host: String, db_path: String, error: String) -> Self {
        Self {
            host,
            db_path,
            config: None,
            bridge: Mutex::new(Some(Bridge::failed(error))),
            reconnect: tokio::sync::Mutex::new(()),
            stopped: tokio::sync::watch::channel(false).0,
        }
    }

    fn current(&self) -> Result<Arc<Bridge>, CommandError> {
        self.bridge
            .lock()
            .ok()
            .and_then(|bridge| bridge.clone())
            .ok_or_else(|| CommandError::Config("Atlas bridge is shut down".into()))
    }

    // Only a new read can reopen a failed route. Concurrent readers share
    // one attempt, including failures. Never hold a lock over a tool call.
    async fn ready(&self, write: bool) -> Result<Arc<Bridge>, CommandError> {
        let old = self.current()?;
        if old.connected() {
            return Ok(old);
        }
        let Some(config) = self.config.as_ref().filter(|_| !write) else {
            return Err(CommandError::Config(old.error()));
        };
        let _guard = tokio::time::timeout(REMOTE_CONNECT_TIMEOUT, self.reconnect.lock())
            .await
            .map_err(|_| {
                CommandError::Core(timeout_error("bridge reconnection", REMOTE_CONNECT_TIMEOUT))
            })?;
        let mut bridge = self.current()?;
        if Arc::ptr_eq(&bridge, &old) {
            let mut stopped = self.stopped.subscribe();
            bridge = tokio::select! {
                biased;
                _ = stopped.wait_for(|shutdown| *shutdown) => {
                    return Err(CommandError::Config("Atlas bridge is shut down".into()));
                }
                opened = Bridge::open(config) => opened,
            };
            let mut current = self
                .bridge
                .lock()
                .map_err(|_| CommandError::Core("Atlas bridge unavailable".into()))?;
            if current.is_none() {
                bridge.stop("Atlas bridge is shut down".into());
            } else {
                *current = Some(bridge.clone());
            }
        }
        if bridge.connected() {
            Ok(bridge)
        } else {
            Err(CommandError::Config(bridge.error()))
        }
    }

    pub async fn capture_preferences(
        &self,
    ) -> Result<clio_core::settings::CapturePreferences, CommandError> {
        self.run_capture_settings(["--json", "settings", "show-capture"])
            .await
    }

    pub async fn set_capture_model(
        &self,
        model: &str,
    ) -> Result<clio_core::settings::CapturePreferences, CommandError> {
        self.run_capture_settings(["--json", "settings", "set-capture-model", model])
            .await
    }

    async fn run_capture_settings<const N: usize>(
        &self,
        args: [&str; N],
    ) -> Result<clio_core::settings::CapturePreferences, CommandError> {
        let command = self.config.as_ref().and_then(|c| c.settings_command.as_ref()).ok_or_else(|| {
            CommandError::Config(
                "Capture settings require a persisted Atlas route; run `clio settings use-remote` first"
                    .into(),
            )
        })?;
        let mut process = tokio::process::Command::new(command);
        process.args(args).kill_on_drop(true);
        let output = tokio::time::timeout(REMOTE_OPERATION_TIMEOUT, process.output())
            .await
            .map_err(|_| {
                CommandError::Core(timeout_error(
                    "capture settings command",
                    REMOTE_OPERATION_TIMEOUT,
                ))
            })?
            .map_err(|error| CommandError::Config(format!("failed to run {command}: {error}")))?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(CommandError::Core(if error.is_empty() {
                format!("Capture settings command exited with {}", output.status)
            } else {
                error
            }));
        }
        serde_json::from_slice(&output.stdout).map_err(CommandError::from)
    }

    pub async fn call_json<T: DeserializeOwned>(
        &self,
        tool: &str,
        arguments: serde_json::Value,
    ) -> Result<T, CommandError> {
        let arguments = arguments.as_object().cloned().ok_or_else(|| {
            CommandError::Config("Remote MCP arguments must be a JSON object".into())
        })?;
        let action = arguments.get("action").and_then(|value| value.as_str());
        let write = is_mutating_tool(tool, action);
        let bridge = self.ready(write).await?;
        let peer = bridge
            .peer
            .as_ref()
            .ok_or_else(|| CommandError::Config(bridge.error()))?;

        tracing::debug!(target: "clio_tauri_remote", tool, host = self.host, "calling Atlas MCP tool");
        let request = peer.call_tool(CallToolRequestParams {
            meta: None,
            name: Cow::Owned(tool.to_string()),
            arguments: Some(arguments),
            task: None,
        });
        let result = match tokio::time::timeout(REMOTE_OPERATION_TIMEOUT, request).await {
            Ok(Ok(result)) => result,
            Ok(Err(rmcp::ServiceError::McpError(error))) => {
                return Err(CommandError::Core(format!("Atlas MCP error: {error}")));
            }
            Ok(Err(error)) => {
                let detail = format!("Atlas bridge error: {error}");
                if matches!(
                    error,
                    rmcp::ServiceError::TransportClosed | rmcp::ServiceError::TransportSend(_)
                ) {
                    bridge.stop(detail.clone());
                }
                return Err(outcome_error(detail, write));
            }
            Err(_) => {
                let detail = timeout_error(&format!("MCP tool {tool}"), REMOTE_OPERATION_TIMEOUT);
                bridge.stop(detail.clone());
                return Err(outcome_error(detail, write));
            }
        };

        let accepted = result.is_error != Some(true);
        decode_tool_result(result).map_err(|error| {
            if write && accepted {
                outcome_error(error.to_string(), true)
            } else {
                error
            }
        })
    }

    pub async fn status(&self) -> ConnectionStatus {
        // Status is transport state. It must never probe or reconnect.
        let bridge = self.current();
        let connected = bridge.as_ref().is_ok_and(|b| b.connected());
        ConnectionStatus {
            backend: "remote".into(),
            label: self.host.clone(),
            connected,
            detail: Some(if connected {
                self.db_path.clone()
            } else {
                bridge.map_or_else(|error| error.to_string(), |b| b.error())
            }),
        }
    }

    pub fn shutdown(&self) {
        self.stopped.send_replace(true);
        if let Ok(mut bridge) = self.bridge.lock() {
            if let Some(bridge) = bridge.take() {
                bridge.stop("Atlas bridge is shut down".into());
            }
        }
    }
}

impl Drop for RemoteState {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Clone, serde::Serialize)]
pub struct ConnectionStatus {
    pub backend: String,
    pub label: String,
    pub connected: bool,
    pub detail: Option<String>,
}

fn timeout_error(operation: &str, timeout: Duration) -> String {
    format!(
        "Atlas {operation} timed out after {} seconds",
        timeout.as_secs()
    )
}

fn outcome_error(mut message: String, write: bool) -> CommandError {
    if write {
        message.push_str(". Its outcome is unknown, so check the memory before retrying");
    }
    CommandError::Core(message)
}

fn is_mutating_tool(tool: &str, action: Option<&str>) -> bool {
    // Unknown operations must not implicitly reconnect before a write.
    match tool {
        "memory_action" => action != Some("overview"),
        "memory_inbox" => !matches!(action, Some("list" | "groups")),
        "memory_stats"
        | "memory_quality"
        | "memory_recall_check"
        | "memory_continuity"
        | "memory_activity"
        | "memory_namespaces"
        | "memory_namespace_details"
        | "memory_get"
        | "memory_get_links"
        | "memory_recall"
        | "memory_search"
        | "memory_suggest_links" => false,
        _ => true,
    }
}

fn decode_tool_result<T: DeserializeOwned>(result: CallToolResult) -> Result<T, CommandError> {
    let text = result
        .content
        .into_iter()
        .find_map(|content| match content.raw {
            RawContent::Text(text) => Some(text.text),
            _ => None,
        })
        .ok_or_else(|| CommandError::Core("Atlas MCP returned no text result".into()))?;

    if result.is_error == Some(true) {
        return Err(CommandError::Core(text));
    }

    serde_json::from_str(&text).map_err(CommandError::from)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(unix)]
    use std::process::{Command, Stdio};
    #[cfg(unix)]
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use rmcp::model::{CallToolResult, Content};

    use super::{RemoteConfig, RemoteState, decode_tool_result, is_mutating_tool};

    #[test]
    fn classifies_unknown_outcome_tool_timeouts() {
        assert!(is_mutating_tool("memory_remember", None));
        assert!(is_mutating_tool("memory_capture", None));
        assert!(is_mutating_tool("memory_namespace_delete", None));
        assert!(!is_mutating_tool("memory_recall", None));
        assert!(!is_mutating_tool("memory_stats", None));
        assert!(is_mutating_tool("memory_quality_feedback", None));
        assert!(is_mutating_tool("memory_report_gap", None));
        assert!(!is_mutating_tool("memory_recall_check", None));
        assert!(is_mutating_tool("memory_feedback", None));
        assert!(is_mutating_tool("memory_action", Some("complete")));
        assert!(!is_mutating_tool("memory_action", Some("overview")));
        assert!(!is_mutating_tool("memory_inbox", Some("list")));
    }

    #[test]
    fn decodes_json_and_surfaces_tool_errors() {
        let value: serde_json::Value =
            decode_tool_result(CallToolResult::success(vec![Content::text(
                r#"{"connected":true}"#,
            )]))
            .unwrap();
        assert_eq!(value["connected"], true);

        let error =
            decode_tool_result::<serde_json::Value>(CallToolResult::error(vec![Content::text(
                "remote failure",
            )]))
            .unwrap_err();
        assert_eq!(error.to_string(), "remote failure");
    }

    #[test]
    fn builds_remote_config_from_persisted_settings() {
        let persisted = clio_core::settings::RemoteConfig {
            host: "atlas".into(),
            db_path: "/srv/memory.db".into(),
            mcp_binary: "/srv/clio-mcp".into(),
            cli_binary: "/srv/clio".into(),
            bridge_command: "/usr/local/bin/clio".into(),
        };
        let config = RemoteConfig::from_settings(&persisted).unwrap();
        assert_eq!(config.host, "atlas");
        assert_eq!(config.command, "/usr/local/bin/clio");
        assert_eq!(
            config.settings_command.as_deref(),
            Some("/usr/local/bin/clio")
        );
    }

    #[cfg(unix)]
    #[test]
    fn capture_settings_command_reads_and_changes_remote_models() {
        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join("settings-command");
        fs::write(
            &script,
            "#!/bin/sh\nmodel=gpt-5.6-terra\nif [ \"$3\" = \"set-capture-model\" ]; then model=$4; fi\nprintf '{\"enabled\":true,\"model\":\"%s\",\"review_threshold\":0.7}\\n' \"$model\"\n",
        )
        .unwrap();
        let mut permissions = fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&script, permissions).unwrap();
        let state = tauri::async_runtime::block_on(RemoteState::connect(RemoteConfig {
            host: "atlas".into(),
            db_path: "/srv/memory.db".into(),
            command: directory
                .path()
                .join("unavailable")
                .to_string_lossy()
                .into_owned(),
            remote_binary: "unused".into(),
            settings_command: Some(script.to_string_lossy().into_owned()),
        }));

        let current = tauri::async_runtime::block_on(state.capture_preferences()).unwrap();
        assert_eq!(current.model, "gpt-5.6-terra");
        assert_eq!(current.review_threshold, Some(0.7));

        for model in ["gpt-4.1", "gpt-5.6-luna", "gpt-5.6-terra"] {
            let changed = tauri::async_runtime::block_on(state.set_capture_model(model)).unwrap();
            assert_eq!(changed.model, model);
            assert!(changed.enabled);
            assert_eq!(changed.review_threshold, Some(0.7));
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_new_reads_reconnect_and_writes_are_never_replayed() {
        async fn call(state: &RemoteState, tool: &str) -> Result<bool, super::CommandError> {
            state.call_json(tool, serde_json::json!({})).await
        }

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("bridge");
        let log = dir.path().join("calls");
        tauri::async_runtime::block_on(async {
            let state = std::sync::Arc::new(
                RemoteState::connect(RemoteConfig {
                    host: "fixture".into(),
                    db_path: log.to_string_lossy().into_owned(),
                    remote_binary: "unused".into(),
                    command: script.to_string_lossy().into_owned(),
                    settings_command: None,
                })
                .await,
            );
            // Simulate a missing bridge at startup, then make it available.
            assert!(!state.status().await.connected);
            fs::write(
                &script,
                r#"#!/usr/bin/env python3
import json, sys
with open(sys.argv[2], 'a', buffering=1) as log:
    print('start', file=log)
    for line in sys.stdin:
        msg = json.loads(line)
        if 'id' not in msg:
            continue
        if msg['method'] == 'initialize':
            result = dict(protocolVersion=msg['params']['protocolVersion'],
                          serverInfo=dict(name='fixture', version='1'), capabilities={'tools': {}})
        else:
            name = msg['params']['name']
            print(name, file=log)
            if name == 'memory_quality_feedback':
                sys.exit(0)
            result = dict(content=[dict(type='text', text='true')], isError=name=='memory_search')
        print(json.dumps(dict(jsonrpc='2.0', id=msg['id'], result=result)), flush=True)
"#,
            )
            .unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
            assert!(call(&state, "memory_feedback").await.is_err());
            assert!(!log.exists());

            let other = state.clone();
            let reader = tokio::spawn(async move { call(&other, "memory_quality").await.unwrap() });
            assert!(call(&state, "memory_stats").await.unwrap());
            assert!(reader.await.unwrap());
            assert!(call(&state, "memory_search").await.is_err());
            assert!(state.status().await.connected);
            let failure = call(&state, "memory_quality_feedback").await.unwrap_err();
            assert!(failure.to_string().contains("outcome is unknown"));
            assert!(!state.status().await.connected);
            assert!(call(&state, "memory_remember").await.is_err());
            assert_eq!(
                fs::read_to_string(&log).unwrap().matches("start").count(),
                1
            );
            assert!(call(&state, "memory_quality").await.unwrap());
            assert!(state.status().await.connected);
            state.shutdown();
            assert!(call(&state, "memory_stats").await.is_err());
            let calls = fs::read_to_string(&log).unwrap();
            assert_eq!(calls.matches("start").count(), 2);
            assert_eq!(calls.matches("memory_quality_feedback").count(), 1);
            assert!(!calls.contains("memory_remember"));
        });
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_interrupts_a_stalled_reconnect() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("bridge");
        let started = dir.path().join("started");
        tauri::async_runtime::block_on(async {
            let state = std::sync::Arc::new(
                RemoteState::connect(RemoteConfig {
                    host: "fixture".into(),
                    db_path: started.to_string_lossy().into_owned(),
                    remote_binary: "unused".into(),
                    command: script.to_string_lossy().into_owned(),
                    settings_command: None,
                })
                .await,
            );
            fs::write(&script, "#!/bin/sh\necho $$ > \"$2\"\nexec sleep 30\n").unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
            let reader = state.clone();
            let task = tokio::spawn(async move { reader.ready(false).await.is_err() });
            tokio::time::timeout(Duration::from_millis(750), async {
                while !started.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                state.shutdown();
                assert!(task.await.unwrap());
            })
            .await
            .unwrap();
        });
    }

    #[cfg(unix)]
    #[test]
    fn connection_timeout_stops_the_bridge_process() {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("clio-timeout-{suffix}"));
        let script = directory.join("bridge");
        let pid_file = directory.join("pid");
        fs::create_dir(&directory).unwrap();
        fs::write(&script, "#!/bin/sh\necho $$ > \"$2\"\nexec sleep 30\n").unwrap();
        let mut permissions = fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&script, permissions).unwrap();

        let state = tauri::async_runtime::block_on(RemoteState::connect(RemoteConfig {
            host: "atlas".into(),
            db_path: pid_file.to_string_lossy().into_owned(),
            remote_binary: "unused".into(),
            command: script.to_string_lossy().into_owned(),
            settings_command: None,
        }));
        assert!(state.current().unwrap().error().contains("timed out"));

        let pid = fs::read_to_string(&pid_file).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let stopped = loop {
            let running = Command::new("kill")
                .args(["-0", pid.trim()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success());
            if !running || Instant::now() >= deadline {
                break !running;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        if !stopped {
            let _ = Command::new("kill")
                .arg(pid.trim())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        fs::remove_dir_all(directory).unwrap();
        assert!(stopped, "timed-out bridge process was still running");
    }
}
