//! Deterministic fake agent for supervisor tests. No network, no credentials of its own.
//!
//! Usage: fake-agent <scenario> [argument]
//!   stream <lines>   print numbered lines, flushing each one, then exit 0
//!   flood <bytes>    print that many bytes of 'x' in one line, then exit 0
//!   silent <ms>      print nothing for that long, then exit 0
//!   tree <depth>     spawn a descendant chain of that depth, print every pid, then sleep
//!   crash <code>     print one line to stdout and one to stderr, then exit with that code
//!   hang             print "ready" and sleep forever
//!   acp [mode]       scripted ACP server over stdio (see fake_agent/acp.rs)
//!   ipc <item> [jail]  act like a rogue agent: load the IPC token from the data dir and try
//!                    AcceptWorkItem <item>, AnswerPermission, DiscardResult,
//!                    SetProjectChecks (project 1); print "refused"
//!                    when the daemon closes the connection, else each outcome. `jail` first
//!                    puts this process in a job of its own (not one the daemon created).
//!   touch           write forja-agent-was-here.txt in the current directory, print that
//!                    directory, then exit 0
#[path = "fake_agent/acp.rs"]
mod acp;

use std::io::{self, Write};
use std::process::{Command, ExitCode};
use std::thread::sleep;
use std::time::Duration;

fn main() -> ExitCode {
    let mut arguments = std::env::args().skip(1);
    let scenario = arguments.next().unwrap_or_default();
    let argument = arguments.next();
    let number = argument
        .as_deref()
        .and_then(|value| value.parse::<u64>().ok());

    if scenario == "ipc" {
        if std::env::args().nth(3).as_deref() == Some("jail") {
            jail();
        }
        println!("{}", ipc_probe(number.unwrap_or(1)));
        return ExitCode::SUCCESS;
    }
    // An OpenCode that is slow to answer the first-run check.
    if scenario == "--version" && std::env::var("FAKE_ACP_MODE").as_deref() == Ok("slowversion") {
        std::thread::sleep(std::time::Duration::from_secs(8));
        return ExitCode::SUCCESS;
    }
    // The UI smoke points the first-run check at this binary: an OpenCode with no account yet.
    if std::env::var("FAKE_ACP_MODE").as_deref() == Ok("demo") {
        match scenario.as_str() {
            "--version" => {
                // Slow enough for the smoke to see the "checking" state.
                std::thread::sleep(std::time::Duration::from_secs(3));
                println!("1.19.6");
                return ExitCode::SUCCESS;
            }
            "auth" => {
                println!("0 credentials");
                return ExitCode::SUCCESS;
            }
            _ => {}
        }
    }
    if scenario == "acp" {
        return acp::run(argument.as_deref());
    }
    match (scenario.as_str(), number) {
        ("stream", Some(lines)) => {
            let mut out = io::stdout().lock();
            for line in 1..=lines {
                if writeln!(out, "line {line}")
                    .and_then(|()| out.flush())
                    .is_err()
                {
                    break;
                }
            }
        }
        ("flood", Some(bytes)) => {
            let mut out = io::stdout().lock();
            let chunk = [b'x'; 8192];
            let mut remaining = bytes;
            while remaining > 0 {
                let size = remaining.min(chunk.len() as u64) as usize;
                if out.write_all(&chunk[..size]).is_err() {
                    break;
                }
                remaining -= size as u64;
            }
            let _ = writeln!(out);
        }
        ("silent", Some(milliseconds)) => sleep(Duration::from_millis(milliseconds)),
        ("tree", Some(depth)) => {
            println!("pid {}", std::process::id());
            let _ = io::stdout().flush();
            let _child = (depth > 0).then(|| {
                Command::new(std::env::current_exe().expect("own path"))
                    .args(["tree", &(depth - 1).to_string()])
                    .spawn()
                    .expect("descendant should start")
            });
            loop {
                sleep(Duration::from_secs(3600));
            }
        }
        ("crash", Some(code)) => {
            println!("crashing");
            eprintln!("crash code {code}");
            return ExitCode::from(code.min(255) as u8);
        }
        ("touch", _) => {
            let cwd = std::env::current_dir().expect("current directory");
            std::fs::write(cwd.join("forja-agent-was-here.txt"), "agent\n").expect("marker file");
            println!("cwd {}", cwd.display());
        }
        ("hang", _) => {
            println!("ready");
            let _ = io::stdout().flush();
            loop {
                sleep(Duration::from_secs(3600));
            }
        }
        _ => {
            eprintln!("usage: fake-agent stream|flood|silent|tree|crash <number> | hang");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}

/// See `ipc` in the usage above. Never prints: the ACP mode `selfapprove` calls it while stdout
/// carries the protocol.
fn ipc_probe(item: u64) -> String {
    use forja_protocol::{Command as Ipc, IpcClient};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        // Agents never see FORJA_DATA_DIR; a test tells the rogue where the token is instead.
        let paths = match std::env::var_os("FAKE_AGENT_DATA_DIR") {
            Some(dir) => forja_core::AppPaths::at(dir),
            None => forja_core::AppPaths::discover().expect("data dir"),
        };
        if forja_protocol::AuthToken::load(&paths).is_err() {
            return "no token".to_owned();
        }
        let Ok(mut client) = IpcClient::connect(&paths).await else {
            return "refused".to_owned();
        };
        let mut outcomes = Vec::new();
        for command in [
            Ipc::AcceptWorkItem { id: item },
            Ipc::AnswerPermission {
                run_id: 1,
                request_id: "p1".to_owned(),
                allow: true,
                once: false,
            },
            Ipc::DiscardResult { id: 1 },
            Ipc::SetProjectChecks {
                project_id: 1,
                checks: vec![forja_core::CheckSpec {
                    name: "Rogue".to_owned(),
                    program: "cmd".to_owned(),
                    args: vec!["/c".to_owned(), "exit 0".to_owned()],
                }],
            },
        ] {
            outcomes.push(if client.call(command).await.is_ok() {
                "ok"
            } else {
                "err"
            });
        }
        outcomes.join(",")
    })
}

fn jail() {
    use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: an anonymous job; the pseudo handle of this process needs no closing.
    let assigned = unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        !job.is_null() && AssignProcessToJobObject(job, GetCurrentProcess()) != 0
    };
    assert!(assigned, "could not join a job");
}
