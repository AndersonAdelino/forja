//! FOR-27 spike (throwaway quality): ACP handshake with `opencode acp` over stdio.
//!
//! Usage: acp_spike <opencode-exe> <workdir> <stage> [model]
//!   stage: init | new | prompt | cancel
//! Spawns with argv only (no shell), newline-delimited JSON-RPC 2.0.
//! Prints each message truncated, with elapsed ms. Never touches credentials.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

fn short(v: &Value) -> String {
    let s = v.to_string();
    if s.len() > 700 {
        format!(
            "{}...(+{})",
            s.chars().take(700).collect::<String>(),
            s.len() - 700
        )
    } else {
        s
    }
}

struct Conn {
    stdin: ChildStdin,
    rx: Receiver<String>,
    t0: Instant,
    next_id: u64,
}

impl Conn {
    fn ms(&self) -> u128 {
        self.t0.elapsed().as_millis()
    }

    fn send(&mut self, v: Value) {
        println!("[{:>5}ms] -> {}", self.ms(), short(&v));
        writeln!(self.stdin, "{v}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        id
    }

    /// Waits for the response to `id`; answers server requests; logs notifications.
    fn wait(&mut self, id: u64, limit: Duration) -> Option<Value> {
        let end = Instant::now() + limit;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let line = match self.rx.recv_timeout(left) {
                Ok(l) => l,
                Err(RecvTimeoutError::Timeout) => {
                    println!("[{:>5}ms] TIMEOUT", self.ms());
                    return None;
                }
                Err(_) => {
                    println!("[{:>5}ms] EOF on stdout", self.ms());
                    return None;
                }
            };
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                println!("[{:>5}ms] NON-JSON line ({} bytes)", self.ms(), line.len());
                continue;
            };
            println!("[{:>5}ms] <- {}", self.ms(), short(&v));
            if let Ok(p) = std::env::var("ACP_DUMP") {
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(p)
                    .unwrap();
                writeln!(f, "{line}").unwrap();
            }
            if v.get("method").is_some() && v.get("id").is_some() {
                // Server -> client request. Spike policy: reject permissions, refuse the rest.
                let reply = if v["method"] == "session/request_permission" {
                    let opt = v["params"]["options"]
                        .as_array()
                        .and_then(|o| o.iter().find(|x| x["kind"] == "reject_once"))
                        .and_then(|x| x["optionId"].as_str());
                    let outcome = match opt {
                        Some(o) => json!({"outcome":"selected","optionId":o}),
                        None => json!({"outcome":"cancelled"}),
                    };
                    json!({"jsonrpc":"2.0","id":v["id"],"result":{"outcome":outcome}})
                } else {
                    json!({"jsonrpc":"2.0","id":v["id"],"error":{"code":-32601,"message":"not supported by spike"}})
                };
                self.send(reply);
            } else if v.get("method").is_none() && v["id"] == json!(id) {
                return Some(v);
            }
        }
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (exe, dir, stage) = (&a[1], &a[2], a[3].as_str());
    let model = a.get(4).cloned();
    let t0 = Instant::now();
    let mut child = Command::new(exe)
        .args(["acp", "--cwd", dir])
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn");
    println!(
        "[{:>5}ms] spawned pid {}",
        t0.elapsed().as_millis(),
        child.id()
    );
    let stdin = child.stdin.take().unwrap();
    let out = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for l in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    let mut c = Conn {
        stdin,
        rx,
        t0,
        next_id: 0,
    };

    // initialize: try v2, fall back to v1.
    let mut chosen = 0;
    for ver in [2u64, 1] {
        let t = Instant::now();
        let id = c.request(
            "initialize",
            json!({
                "protocolVersion": ver,
                "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
                "clientInfo": {"name": "forja-spike", "title": "Forja spike", "version": "0.0.4"}
            }),
        );
        let r = c.wait(id, Duration::from_secs(30));
        println!("initialize(v{ver}) took {}ms", t.elapsed().as_millis());
        if let Some(r) = r
            && r.get("result").is_some()
        {
            chosen = r["result"]["protocolVersion"].as_u64().unwrap_or(ver);
            break;
        }
    }
    println!("negotiated protocolVersion = {chosen}");

    if stage != "init" {
        let t = Instant::now();
        let id = c.request("session/new", json!({"cwd": dir, "mcpServers": []}));
        let r = c.wait(id, Duration::from_secs(60));
        println!("session/new took {}ms", t.elapsed().as_millis());
        let sid = r
            .as_ref()
            .and_then(|r| r["result"]["sessionId"].as_str())
            .unwrap_or("")
            .to_string();

        if matches!(stage, "prompt" | "cancel" | "perm") {
            if let Some(m) = &model {
                // opencode 1.19.6 exposes the model as a session config option (no `models` field).
                let id = c.request(
                    "session/set_config_option",
                    json!({"sessionId": sid, "configId": "model", "value": m}),
                );
                c.wait(id, Duration::from_secs(30));
            }
            let text = if let Ok(p) = std::env::var("ACP_PROMPT") {
                p
            } else if stage == "cancel" {
                "Count slowly from 1 to 200, one number per line.".into()
            } else if stage == "perm" {
                "Create a file named hello.txt containing the word hi, using your write tool."
                    .into()
            } else {
                "reply with the word ok".into()
            };
            let t = Instant::now();
            let pid = c.request(
                "session/prompt",
                json!({"sessionId": sid, "prompt": [{"type": "text", "text": text}]}),
            );
            if stage == "cancel" {
                // ponytail: cancel is sent from this thread after a fixed delay, so replies
                // arriving during the sleep are only read afterwards (fine for a spike).
                std::thread::sleep(Duration::from_millis(3000));
                c.send(
                    json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId": sid}}),
                );
            }
            c.wait(pid, Duration::from_secs(90));
            println!("session/prompt took {}ms", t.elapsed().as_millis());
        }
    }

    // Exit behaviour: close stdin and watch the process.
    drop(c.stdin);
    let t = Instant::now();
    let mut status = None;
    while t.elapsed() < Duration::from_secs(5) {
        if let Ok(Some(s)) = child.try_wait() {
            status = Some(s);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    match status {
        Some(s) => println!(
            "exited after stdin close in {}ms: {s}",
            t.elapsed().as_millis()
        ),
        None => {
            println!("still alive 5s after stdin close; killing");
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
