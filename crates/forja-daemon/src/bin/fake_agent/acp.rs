//! `fake-agent acp <mode>`: a tiny scripted ACP server (JSON-RPC 2.0, newline-delimited, over
//! stdio) so the ACP runtime is tested with no network, LLM or credentials.
//!
//! Modes (the prompt phase): ok, echo, perm, permnone, tools, cancelled, promptfail, big,
//! toolsfail (message, tool call with a secret, tool update, then an error).
//! Other modes: v2err (refuses protocolVersion 2), crash (exit 7 at initialize), tree
//! (descendants, never answers).
use std::io::{self, BufRead, Write};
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

pub fn run(mode: &str) -> ExitCode {
    // The daemon starts `acp --cwd <dir>`; tests pick the scenario through the environment.
    let from_env = std::env::var("FORJA_FAKE_ACP_MODE").ok();
    let mode = from_env
        .as_deref()
        .filter(|_| mode == "--cwd")
        .unwrap_or(mode);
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
                    "crash" => return ExitCode::from(7),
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
                        &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"boom"}}),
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
        // "--cwd" is argv[2] when the daemon starts this binary as if it were `opencode acp --cwd`.
        "echo" | "--cwd" => chunk(&format!("model={model};prompt={prompt};cwd={cwd}")),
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
        "big" => chunk(&"x".repeat(100_000)),
        _ => {}
    }
    "end_turn"
}
