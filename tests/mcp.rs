use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn stdio_server_lists_tools_invokes_cli_and_reports_errors() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_scenechime"))
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"validate","arguments":{"project":"examples/episode.yaml"}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"validate","arguments":{"project":"missing-project.yaml"}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"replace-song","arguments":{"project":"examples/episode.yaml","song_id":"song","audio":"missing.wav","apply":"true"}}}),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"replace-song","arguments":{"project":"examples/episode.yaml","song_id":"song","audio":"missing.wav","applly":true}}}),
    ];
    {
        let stdin = child.stdin.as_mut().unwrap();
        for request in requests {
            writeln!(stdin, "{request}").unwrap();
        }
    }
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 6);
    assert_eq!(lines[0]["result"]["protocolVersion"], "2024-11-05");
    let names: Vec<_> = lines[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    for name in [
        "validate",
        "plan",
        "probe",
        "status",
        "plan-replace-song",
        "replace-song",
    ] {
        assert!(names.contains(&name));
    }
    assert_eq!(lines[2]["result"]["isError"], false);
    let validate: Value =
        serde_json::from_str(lines[2]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(validate["ok"], true);
    for error in &lines[3..] {
        assert_eq!(error["result"]["isError"], true);
    }
    let invalid: Value =
        serde_json::from_str(lines[4]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(invalid["error"]["code"], "invalid_arguments");
}

#[test]
fn status_includes_scene_images_and_reports_series_directory() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("episode.json");
    std::fs::write(&project, json!({
        "schema_version":2,"episode_id":"ep",
        "cues":[{"id":"pause","kind":"pause","start":{"type":"absolute","at_ms":0},"duration_ms":1000}],
        "scenes":[{"id":"scene-a","at":"start","image":"missing.png"}]
    }).to_string()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_scenechime"))
        .arg("status")
        .arg(&project)
        .output()
        .unwrap();
    assert!(output.status.success());
    let status: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        status["counts"],
        json!({"total":2,"done":1,"missing":1,"errors":0})
    );
    assert_eq!(status["missing"][0]["id"], "scene-a");
    assert_eq!(status["stages"]["images"]["state"], "missing");
    assert_eq!(status["stages"]["mix"]["state"], "missing");
    std::fs::write(
        dir.path().join("ep-mix-report.json"),
        json!({"schema_version":1,"episode_id":"ep","variants":[],"timeline":{"cues":[]}})
            .to_string(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_scenechime"))
        .arg("status")
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    let series: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(series["count"], 1);
    assert_eq!(series["episodes"][0]["status"]["episode_id"], "ep");
}

#[test]
fn modern_mcp_negotiates_schema_and_structured_content() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_scenechime"))
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let inputs = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"validate","arguments":{"project":"examples/episode.yaml"}}}),
    ];
    for input in inputs {
        writeln!(child.stdin.as_mut().unwrap(), "{input}").unwrap();
    }
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(
        lines[1]["result"]["tools"][0]["outputSchema"]["type"],
        "object"
    );
    assert_eq!(lines[2]["result"]["structuredContent"]["ok"], true);
}

#[test]
fn status_rejects_network_project_paths_without_access() {
    let output = Command::new(env!("CARGO_BIN_EXE_scenechime"))
        .arg("status")
        .arg(r"\\server\share\episode.json")
        .output()
        .unwrap();
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["error"]["code"], "invalid_project_path");
}
