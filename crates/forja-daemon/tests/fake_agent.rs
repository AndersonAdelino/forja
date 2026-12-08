#![cfg(windows)]

use std::process::Command;

fn run(args: &[&str]) -> (i32, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_fake-agent"))
        .args(args)
        .output()
        .expect("fake agent should run");
    (
        output.status.code().unwrap(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

#[test]
fn scenarios_are_deterministic() {
    let (code, out) = run(&["stream", "3"]);
    assert_eq!((code, out.as_str()), (0, "line 1\r\nline 2\r\nline 3\r\n"));

    let (code, out) = run(&["flood", "20000"]);
    assert_eq!(code, 0);
    assert_eq!(out.trim_end().len(), 20000);

    assert_eq!(run(&["silent", "10"]), (0, String::new()));
    assert_eq!(run(&["crash", "7"]), (7, "crashing\r\n".to_owned()));
    assert_eq!(run(&["bogus"]).0, 2);
    assert_eq!(run(&["stream", "x"]).0, 2);
}
