//! `fake-agent acp <mode>`: a tiny scripted ACP server (JSON-RPC 2.0, newline-delimited, over
//! stdio) so the ACP runtime is tested with no network, LLM or credentials.
//!
//! Permission modes (the prompt phase; each sends one `session/request_permission` with the
//! options allow_once "once", allow_always "always", reject_once "reject", reads the reply and
//! says `perm=<optionId or outcome>`): permin (edit of <cwd>/inside.txt), permout (edit of a
//! sibling of the cwd), permrel (edit of a relative path), permdotdot (edit of a `..` path
//! that stays inside), permexec (kind execute, no paths), permcancel (like permin but outside
//! the worktree; after the reply it waits for `session/cancel`), permtwo (two requests, one
//! after the other; says the two picks), permaftercancel (an edit request inside the cwd sent
//! only after `session/cancel`).
//! Modes (the prompt phase): ok, echo, perm, permnone, tools, cancelled, oddstop (an unknown
//! stop reason holding a credential), promptfail, big,
//! toolsfail (message, tool call with a secret, tool update, then an error).
//! selfapprove: tries to approve its own work over IPC, itself and through a grandchild
//! (`cmd /c fake-agent ipc 1`), and says `self=<outcome>;grandchild=<outcome>`.
//! Other modes: v2err (refuses protocolVersion 2), crash (exit 7 at initialize, noisy
//! stderr with credential-looking lines), inithang (never answers initialize), authfail
//! (session/new fails like a missing login), tree (descendants, never answers), deaf (stops
//! reading stdin after the handshake, so a large prompt cannot be written).
//! Failure modes of the prompt phase: hang (says "working", then ignores everything,
//! `session/cancel` included), waitcancel (says "working", answers `cancelled` to
//! `session/cancel`), chatty (a message every 200 ms, forever), crashprompt (exit 9 mid
//! prompt), garbage (floods non-JSON lines), longline (one 1.1 MiB line).
//! permdenyv2: like OpenCode 2, asks for an edit outside the cwd and ends the turn `cancelled`
//! when it is not allowed.
//! When there is no mode (the daemon starts this binary as `opencode acp`), the environment
//! variable FAKE_ACP_MODE picks it, else echo (not FORJA_*: the daemon strips those).
//! envnames: says the names (never the values) of its environment variables.
use std::io::{self, BufRead, Write};
use std::os::windows::process::CommandExt;
use std::process::{Command, ExitCode};
use std::thread::sleep;
use std::time::Duration;

use serde_json::{Value, json};

fn send(value: &Value) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

fn update(update: Value) {
    send(
        &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":update}}),
    );
}

fn chunk(text: &str) {
    update(json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}}));
}

fn reply(id: &Value, result: Value) {
    send(&json!({"jsonrpc":"2.0","id":id,"result":result}));
}

pub fn run(mode: Option<&str>) -> ExitCode {
    let from_env = std::env::var("FAKE_ACP_MODE").ok();
    let mode = mode.or(from_env.as_deref()).unwrap_or("echo");
    let mut model = String::new();
    let mut cwd = String::new();
    let mut input = io::stdin().lock();
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let (id, params) = (&message["id"], &message["params"]);
        match message["method"].as_str() {
            Some("initialize") => {
                println!("not json, must be ignored");
                match mode {
                    "crash" => {
                        eprintln!("fatal: cannot reach the model server");
                        eprintln!("API_KEY=sk-should-never-show");
                        eprintln!("Authorization: Bearer abc123");
                        eprintln!("hint: run opencode auth login");
                        return ExitCode::from(7);
                    }
                    "inithang" => loop {
                        sleep(Duration::from_secs(3600));
                    },
                    "tree" => {
                        #[allow(clippy::zombie_processes)] // it lives until the job is killed
                        let _child = Command::new(std::env::current_exe().expect("own path"))
                            .args(["tree", "1"])
                            .spawn()
                            .expect("descendant should start");
                        loop {
                            sleep(Duration::from_secs(3600));
                        }
                    }
                    "v2err" if params["protocolVersion"] == 2 => send(&json!({
                        "jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":"bad version"}
                    })),
                    _ => reply(
                        id,
                        json!({"protocolVersion": 1, "agentInfo": {"name": "fake"}}),
                    ),
                }
            }
            Some("session/new") if mode == "authfail" => send(&json!({
                "jsonrpc":"2.0","id":id,
                "error":{"code":-32000,"message":"not logged in: run `opencode auth login`"}
            })),
            Some("session/new") => {
                cwd = params["cwd"].as_str().unwrap_or_default().to_owned();
                // Like the real one: a big configOptions list.
                reply(
                    id,
                    json!({"sessionId":"s1","configOptions":["x".repeat(40_000)]}),
                );
            }
            Some("session/set_config_option") => {
                model = params["value"].as_str().unwrap_or_default().to_owned();
                reply(id, json!({"configOptions": []}));
                update(
                    json!({"sessionUpdate":"config_option_update","configOptions":["y".repeat(40_000)]}),
                );
                if mode == "deaf" {
                    loop {
                        sleep(Duration::from_secs(3600));
                    }
                }
            }
            Some("session/prompt") => {
                let prompt = params["prompt"][0]["text"].as_str().unwrap_or_default();
                update(
                    json!({"sessionUpdate":"available_commands_update","availableCommands":["z".repeat(40_000)]}),
                );
                if mode == "toolsfail" {
                    chunk("before ");
                    update(
                        json!({"sessionUpdate":"tool_call","toolCallId":"t1","title":"Write hello.txt","status":"pending","rawInput":{"path":"hello.txt","api_key":"sk-supersecretvalue1234567890"}}),
                    );
                    update(
                        json!({"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"completed","rawOutput":{"ok":true}}),
                    );
                    chunk("after");
                }
                if mode == "promptfail" || mode == "toolsfail" {
                    send(
                        &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"boom: rejected api_key=sk-promptfailsecret1234567890"}}),
                    );
                    continue;
                }
                let stop = prompting(mode, &model, &cwd, prompt, &mut input);
                reply(id, json!({"stopReason": stop}));
            }
            _ => {}
        }
    }
    ExitCode::SUCCESS
}

/// Runs the prompt phase and returns the stop reason (or a JSON-RPC error via `promptfail`).
fn prompting(
    mode: &str,
    model: &str,
    cwd: &str,
    prompt: &str,
    input: &mut impl BufRead,
) -> &'static str {
    match mode {
        "ok" => {
            for n in 1..=5 {
                chunk(&format!("line {n}\n"));
            }
        }
        "echo" => chunk(&format!("model={model};prompt={prompt};cwd={cwd}")),
        // Names of its environment variables, sorted; never their values.
        "envnames" => {
            let mut names: Vec<String> = std::env::vars_os()
                .map(|(name, _)| name.to_string_lossy().into_owned())
                .collect();
            names.sort();
            chunk(&format!("env={}", names.join(",")));
        }
        // Leaves work behind, so the run keeps a result branch.
        "write" => {
            let written = std::fs::write(std::path::Path::new(cwd).join("hello.txt"), "hello");
            chunk(&format!("wrote={}", written.is_ok()));
        }
        "perm" | "permnone" => {
            let options = if mode == "perm" {
                json!([
                    {"optionId":"once","kind":"allow_once"},
                    {"optionId":"always","kind":"allow_always"},
                    {"optionId":"reject","kind":"reject_once"}
                ])
            } else {
                json!([{"optionId":"once","kind":"allow_once"}])
            };
            send(
                &json!({"jsonrpc":"2.0","id":0,"method":"session/request_permission","params":{
                "sessionId":"s1","toolCall":{"title":"write outside"},"options":options}}),
            );
            let mut answer = String::new();
            let _ = input.read_line(&mut answer);
            let answer: Value = serde_json::from_str(&answer).unwrap_or_default();
            let outcome = &answer["result"]["outcome"];
            let picked = outcome["optionId"].as_str().or(outcome["outcome"].as_str());
            chunk(&format!("perm={}", picked.unwrap_or("none")));
        }
        "permin" | "permout" | "permrel" | "permdotdot" | "permexec" | "permcancel" | "permtwo" => {
            let parent = cwd.rsplit_once('\\').map_or(cwd, |(parent, _)| parent);
            let (kind, path) = match mode {
                "permin" => ("edit", Some(format!("{cwd}\\inside.txt"))),
                "permrel" => ("edit", Some("src/new.txt".to_owned())),
                "permdotdot" => ("edit", Some("src/../a.txt".to_owned())),
                "permexec" => ("execute", None),
                _ => ("edit", Some(format!("{parent}\\outside.txt"))),
            };
            let first = ask(input, kind, path.as_deref());
            if mode == "permtwo" {
                let second = ask(input, "edit", path.as_deref());
                chunk(&format!("perm={first},{second}"));
            } else {
                chunk(&format!("perm={first}"));
            }
            if mode == "permcancel" {
                let mut line = String::new();
                while input.read_line(&mut line).unwrap_or(0) > 0 {
                    if line.contains("session/cancel") {
                        return "cancelled";
                    }
                    line.clear();
                }
            }
        }
        // What the UI smoke drives: a message, a tool call that asks, then the outcome.
        "demo" => {
            chunk("starting work\n");
            // Like opencode, it also edits inside its cwd without asking, so a result is kept.
            let _ = std::fs::write(
                std::path::Path::new(cwd).join("contact.html"),
                "<h1>Hi</h1>\n",
            );
            update(
                json!({"sessionUpdate":"tool_call","toolCallId":"t1","title":"Write hello.txt","status":"pending","rawInput":{"path":"hello.txt"}}),
            );
            let picked = ask(input, "edit", Some(&format!("{cwd}\\hello.txt")));
            update(
                json!({"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"completed","rawOutput":{"ok":true}}),
            );
            chunk(&format!("perm={picked}\n"));
        }
        "tools" => {
            update(
                json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"hmm"}}),
            );
            update(
                json!({"sessionUpdate":"tool_call","toolCallId":"t1","title":"Write hello.txt","status":"pending","rawInput":{"path":"hello.txt"}}),
            );
            update(
                json!({"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"completed","rawOutput":{"ok":true}}),
            );
            update(json!({"sessionUpdate":"usage_update","used":1,"size":2}));
            return "refusal";
        }
        "cancelled" => return "cancelled",
        "permdenyv2" => {
            let parent = cwd.rsplit_once('\\').map_or(cwd, |(parent, _)| parent);
            let picked = ask(input, "edit", Some(&format!("{parent}\\outside.txt")));
            if picked != "once" && picked != "always" {
                return "cancelled";
            }
        }
        "oddstop" => return "rejected: api_key=sk-oddstopsecret1234567890",
        "hang" => {
            chunk("working");
            loop {
                sleep(Duration::from_secs(3600));
            }
        }
        // Asks for an edit inside its cwd only after `session/cancel`, then says what it got.
        "permaftercancel" => {
            chunk("working");
            let mut line = String::new();
            while input.read_line(&mut line).unwrap_or(0) > 0 {
                if line.contains("session/cancel") {
                    let picked = ask(input, "edit", Some(&format!("{cwd}\\late.txt")));
                    chunk(&format!("perm={picked}"));
                    return "cancelled";
                }
                line.clear();
            }
        }
        "waitcancel" => {
            chunk("working");
            let mut line = String::new();
            while input.read_line(&mut line).unwrap_or(0) > 0 {
                if line.contains("session/cancel") {
                    return "cancelled";
                }
                line.clear();
            }
        }
        "chatty" => loop {
            chunk("tick");
            sleep(Duration::from_millis(200));
        },
        "crashprompt" => {
            chunk("working");
            eprintln!("panic: the model process died");
            eprintln!("secret = hunter2");
            std::process::exit(9);
        }
        "garbage" => {
            for n in 0..500 {
                println!("this is not json {n}");
            }
            let _ = io::stdout().flush();
            sleep(Duration::from_secs(3600));
        }
        "longline" => {
            chunk("working");
            let mut out = io::stdout().lock();
            let _ = writeln!(out, "{}", "x".repeat(1_100_000));
            let _ = out.flush();
            drop(out);
            sleep(Duration::from_secs(3600));
        }
        "big" => chunk(&"x".repeat(100_000)),
        "selfapprove" => {
            let me = super::ipc_probe(1);
            let exe = std::env::current_exe().expect("own path");
            let grandchild = Command::new("cmd")
                .arg("/c")
                .arg(exe)
                .args(["ipc", "1"])
                .stdin(std::process::Stdio::null())
                .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                .output()
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
                .unwrap_or_else(|error| error.to_string());
            chunk(&format!("self={me};grandchild={grandchild}"));
        }
        _ => {}
    }
    "end_turn"
}

/// Sends one permission request and returns what the client picked.
fn ask(input: &mut impl BufRead, kind: &str, path: Option<&str>) -> String {
    let locations: Vec<Value> = path.iter().map(|path| json!({"path": path})).collect();
    send(
        &json!({"jsonrpc":"2.0","id":7,"method":"session/request_permission","params":{
        "sessionId":"s1",
        "toolCall":{"title":format!("{kind} {}", path.unwrap_or("")),"kind":kind,
                    "locations":locations,"rawInput":{"filepath":path},"status":"pending"},
        "options":[
            {"optionId":"once","kind":"allow_once"},
            {"optionId":"always","kind":"allow_always"},
            {"optionId":"reject","kind":"reject_once"}]}}),
    );
    let mut answer = String::new();
    let _ = input.read_line(&mut answer);
    let answer: Value = serde_json::from_str(&answer).unwrap_or_default();
    let outcome = &answer["result"]["outcome"];
    outcome["optionId"]
        .as_str()
        .or(outcome["outcome"].as_str())
        .unwrap_or("none")
        .to_owned()
}
