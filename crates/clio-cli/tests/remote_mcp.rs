#![cfg(unix)]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(5);

// The bridge can only find this executable on PATH. Record exactly what the
// server received, including calls that lost their reply.
const SSH: &str = r#"#!/bin/sh
PATH="$ORIGINAL_PATH"
exec python3 -u -c '
import json, os, sys
mode = os.environ["MODE"]
session = len(os.listdir("sessions")) + 1
log = open("sessions/" + str(session), "w", buffering=1)
ready = False
for line in sys.stdin:
    log.write(line)
    msg = json.loads(line)
    method = msg["method"]
    if method == "notifications/initialized":
        ready = True
        continue
    if "id" not in msg:
        continue
    reply = dict(jsonrpc="2.0", id=msg["id"])
    if method == "initialize":
        if mode == "offline":
            sys.exit(255)
        if mode == "reject" and session == 2:
            reply["error"] = dict(code=-32602, message="rejected")
        elif mode == "mismatch" and session == 2:
            reply["result"] = dict(protocolVersion="different")
        else:
            reply["result"] = dict(protocolVersion=msg["params"]["protocolVersion"])
    else:
        assert ready, "a tool reached an uninitialised server"
        name = msg["params"]["name"]
        if name == "pending":
            print(json.dumps(dict(jsonrpc="2.0", id=msg["id"], method="ping")))
            continue
        if name == "memory_remember":
            sys.stdout.write("{")
            sys.exit(255)
        reply["result"] = dict(session=session)
    print(json.dumps(reply))
    if mode == "idle" and method == "tools/call" and session == 1:
        os.close(1)
        open("closed", "w").close()
        sys.exit(0)
'
"#;

struct Chat {
    directory: tempfile::TempDir,
    process: Child,
    replies: Receiver<String>,
}

impl Chat {
    fn start(mode: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let ssh = directory.path().join("ssh");
        fs::write(&ssh, SSH).unwrap();
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(directory.path().join("sessions")).unwrap();
        fs::write(directory.path().join(".clio-namespace"), "project:chat").unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_clio"));
        command
            .current_dir(directory.path())
            .env_clear()
            .env("PATH", directory.path())
            .env("ORIGINAL_PATH", std::env::var_os("PATH").unwrap())
            .env("MODE", mode)
            .env("RUST_LOG", "off")
            .args(["remote-mcp", "fixture", "--remote-binary", "clio-mcp"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if mode == "desktop" {
            command.env("CLIO_MCP_RECONNECT", "0");
        }
        let mut process = command.spawn().unwrap();
        let stdout = process.stdout.take().unwrap();
        let (tx, replies) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if tx.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            directory,
            process,
            replies,
        }
    }

    fn send(&mut self, message: Value) {
        writeln!(self.process.stdin.as_mut().unwrap(), "{message}").unwrap();
    }

    fn reply(&self) -> Value {
        let line = self
            .replies
            .recv_timeout(WAIT)
            .expect("expected a bridge reply");
        serde_json::from_str(&line).unwrap()
    }

    fn initialise(&mut self) {
        self.send(json!({"jsonrpc":"2.0", "method":"initialize", "id":0,
            "params":{"protocolVersion":"2025-06-18", "capabilities":{}}}));
        let reply = self.reply();
        assert_eq!(reply["id"], 0);
        assert_eq!(reply["result"]["protocolVersion"], "2025-06-18");
        self.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    }

    fn call(&mut self, id: Value, tool: &str) {
        self.send(json!({"jsonrpc":"2.0", "method":"tools/call", "id":id,
            "params":{"name":tool,"arguments":{"cwd":self.directory.path()}}}));
    }

    fn session(&self, number: u32) -> Vec<Value> {
        fs::read_to_string(self.directory.path().join(format!("sessions/{number}")))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn expect_exit(&mut self, success: bool) {
        let deadline = Instant::now() + WAIT;
        while self.process.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "bridge did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(self.process.wait().unwrap().success(), success);
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[test]
fn lost_calls_get_one_error_each_and_only_the_handshake_is_replayed() {
    let mut chat = Chat::start("drop");
    chat.initialise();
    chat.call(json!(1), "pending");
    let ping = chat.reply();
    assert_eq!(ping["method"], "ping");
    assert_eq!(ping["id"], 1);
    chat.send(json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"}));
    chat.call(json!(2), "memory_get");
    assert_eq!(chat.reply()["id"], 2);
    chat.call(json!("write"), "memory_remember");

    let mut lost = vec![json!(1), json!("write")];
    for _ in 0..2 {
        let error = chat.reply();
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains("outcome is unknown")
        );
        lost.retain(|id| id != &error["id"]);
    }
    assert!(lost.is_empty());

    chat.call(json!(3), "memory_recall");
    let reply = chat.reply();
    assert_eq!(reply["id"], 3);
    assert_eq!(reply["result"]["session"], 2);
    let original = chat.session(1);
    let restored = chat.session(2);
    assert_eq!(original.len(), 6);
    assert_eq!(original[5]["id"], "write");
    assert_eq!(restored.len(), 3);
    assert_eq!(restored[..2], original[..2]);
    assert_eq!(restored[2]["id"], 3);
    assert_eq!(
        restored[2]["params"]["arguments"],
        json!({"_clio_namespace":"project:chat"})
    );
    drop(chat.process.stdin.take());
    chat.expect_exit(true);
}

#[test]
fn an_idle_disconnect_recovers_on_the_next_call() {
    let mut chat = Chat::start("idle");
    chat.initialise();
    chat.call(json!(1), "memory_get");
    assert_eq!(chat.reply()["result"]["session"], 1);
    let deadline = Instant::now() + WAIT;
    while !chat.directory.path().join("closed").exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    chat.call(json!(2), "memory_get");
    assert_eq!(chat.reply()["result"]["session"], 2);
    drop(chat.process.stdin.take());
    chat.expect_exit(true);
}

#[test]
fn a_failed_handshake_blocks_the_unsent_call_and_allows_a_new_attempt() {
    for mode in ["reject", "mismatch"] {
        let mut chat = Chat::start(mode);
        chat.initialise();
        chat.call(json!(1), "memory_remember");
        assert_eq!(chat.reply()["id"], 1);

        chat.call(json!(2), "memory_remember");
        let error = chat.reply();
        assert_eq!(error["id"], 2);
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains("not sent")
        );
        assert_eq!(chat.session(2).len(), 1);
        chat.call(json!(3), "memory_recall");
        assert_eq!(chat.reply()["result"]["session"], 3);
        assert_eq!(chat.session(3).len(), 3);
        drop(chat.process.stdin.take());
        chat.expect_exit(true);
    }
}

#[test]
fn initial_connection_failure_and_desktop_disconnect_close_the_transport() {
    let mut offline = Chat::start("offline");
    offline.send(json!({"jsonrpc":"2.0", "method":"initialize", "id":1}));
    offline.expect_exit(false);

    let mut desktop = Chat::start("desktop");
    desktop.initialise();
    desktop.call(json!(1), "memory_remember");
    desktop.expect_exit(false);
}

#[test]
fn closing_a_disconnected_chat_never_starts_another_connection() {
    let mut chat = Chat::start("drop");
    chat.initialise();
    chat.call(json!(1), "memory_remember");
    assert_eq!(chat.reply()["id"], 1);
    chat.send(json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}));
    drop(chat.process.stdin.take());
    chat.expect_exit(true);
    assert_eq!(
        fs::read_dir(chat.directory.path().join("sessions"))
            .unwrap()
            .count(),
        1
    );
}
