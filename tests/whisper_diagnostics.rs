#![cfg(unix)]

use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn fixture(root: &Path) {
    fs::create_dir(root.join("bin")).unwrap();
    fs::create_dir(root.join("model")).unwrap();
    for path in [
        "take.wav",
        "model/model.bin",
        "model/config.json",
        "model/tokenizer.json",
    ] {
        fs::write(root.join(path), []).unwrap();
    }
    let project = json!({
        "schema_version": 2,
        "episode_id": "whisper-diagnostics",
        "cues": [{
            "id": "voice.001",
            "kind": "speech",
            "start": {"type": "absolute", "at_ms": 0},
            "duration_ms": 1000,
            "speaker": "Ada",
            "text": "Hallo.",
            "asset": "take.wav"
        }]
    });
    fs::write(
        root.join("episode.json"),
        serde_json::to_vec(&project).unwrap(),
    )
    .unwrap();
}

fn invoke(root: &Path, expected_reason: &str) {
    let output = Command::new(env!("CARGO_BIN_EXE_scenechime"))
        .current_dir(root)
        .env("PATH", root.join("bin"))
        .args(["align", "episode.json", "voice.001", "--model", "model"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.contains("private-fixture-sentinel"));
    assert!(output.stderr.is_empty());
    let data: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(data["error"]["code"], "qa_whisper_failed", "{data}");
    assert_eq!(data["error"]["reason"], expected_reason, "{data}");
}

#[test]
fn missing_interpreter_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    invoke(dir.path(), "python_not_found");
}

#[test]
fn early_python_failure_is_diagnosed_without_copying_stderr() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let python = dir.path().join("bin/python3");
    for (diagnostic, reason) in [
        (
            "ModuleNotFoundError: No module named 'faster_whisper'",
            "faster_whisper_missing",
        ),
        (
            "ImportError: cannot import name 'metadata_errors' from 'av' (/private-fixture-sentinel)",
            "pyav_incompatible",
        ),
        (
            "RuntimeError: private-fixture-sentinel",
            "python_exit_failed",
        ),
    ] {
        // Fill more than a pipe buffer without reading the request, then fail.
        fs::write(
            &python,
            format!("#!/bin/sh\nprintf '%200000s\\n' '' >&2\nprintf '%s\\n' \"{diagnostic}\" >&2\nexit 1\n"),
        )
        .unwrap();
        fs::set_permissions(&python, fs::Permissions::from_mode(0o700)).unwrap();
        invoke(dir.path(), reason);
    }
}
