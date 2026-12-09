//! Deterministic fake agent for supervisor tests. No network, no credentials, std only.
//!
//! Usage: fake-agent <scenario> [argument]
//!   stream <lines>   print numbered lines, flushing each one, then exit 0
//!   flood <bytes>    print that many bytes of 'x' in one line, then exit 0
//!   silent <ms>      print nothing for that long, then exit 0
//!   tree <depth>     spawn a descendant chain of that depth, print every pid, then sleep
//!   crash <code>     print one line to stdout and one to stderr, then exit with that code
//!   hang             print "ready" and sleep forever
//!   acp <mode>       scripted ACP server over stdio (see fake_agent/acp.rs)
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

    if scenario == "acp" {
        return acp::run(argument.as_deref().unwrap_or("ok"));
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
