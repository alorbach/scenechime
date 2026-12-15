use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn closed_reader_does_not_panic_on_large_json_response() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("large.yaml");
    let mut yaml = String::from("schema_version: 1\nepisode_id: large\ncues:\n");
    for i in 0..1_500 {
        yaml.push_str(&format!(
            "  - id: line.{i}\n    kind: speech\n    start: {{type: absolute, at_ms: {i}}}\n    duration_ms: 10\n    speaker: Ada\n    text: Hello.\n"
        ));
    }
    fs::write(&project, yaml).unwrap();

    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_scenechime"));
        cmd.arg("plan").arg(&project);
        cmd
    };
    let complete = command().output().unwrap();
    assert!(
        complete.status.success(),
        "{}",
        String::from_utf8_lossy(&complete.stderr)
    );
    assert!(complete.stdout.len() > 65_536);

    let mut child = command()
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    assert!(!String::from_utf8_lossy(&result.stderr).contains("panicked"));
}

#[test]
fn mcp_closed_reader_does_not_panic() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_scenechime"))
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let mut stdin = child.stdin.take().unwrap();
    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\",\"params\":{{}}}}"
    )
    .unwrap();
    drop(stdin);
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    assert!(!String::from_utf8_lossy(&result.stderr).contains("panicked"));
}
