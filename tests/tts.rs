use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

const KEY: &str = "ELEVENLABS_API_KEY";

fn fixture(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("episode.json");
    fs::write(&path, serde_json::to_vec_pretty(&json!({
        "schema_version":2,"episode_id":"offline-tts",
        "cast":{"Ada":{"provider":"elevenlabs","voice_id":"fake_voice",
            "model":"eleven_v3","tags":["ruhig"],"pronunciation":{"Echo":"Hallo"}}},
        "cues":[{"id":"speech","line_id":"001","kind":"speech","start":{"type":"absolute","at_ms":0},
            "duration_ms":0,"speaker":"Ada","text":"Echo, hörst du mich?","placeholder":true}]
    })).unwrap()).unwrap();
    path
}

fn cli(path: &Path, flags: &[&str], secret: Option<&str>) -> (i32, Value) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_scenechime"));
    command.arg("tts").arg(path).args(flags).env_remove(KEY);
    if let Some(secret) = secret {
        command.env(KEY, secret);
    }
    let output = command.output().unwrap();
    assert!(output.stderr.is_empty());
    if let Some(secret) = secret {
        assert!(!String::from_utf8_lossy(&output.stdout).contains(secret));
    }
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    (output.status.code().unwrap(), result)
}

#[test]
fn tts_preview_is_offline_and_includes_tags_and_pronunciation() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path());
    let original = fs::read(&path).unwrap();
    let (code, response) = cli(
        &path,
        &["--lines", "001", "--dry-run"],
        Some("offline_test_key"),
    );
    assert_eq!(code, 0, "{response}");
    assert_eq!(response["lines"], 1);
    assert_eq!(
        response["estimated_credits"],
        "[ruhig] Hallo, hörst du mich?".len()
    );
    assert_eq!(
        response["by_speaker"]["Ada"]["characters_to_reserve"],
        "[ruhig] Hallo, hörst du mich?".chars().count()
    );
    assert_eq!(fs::read(path).unwrap(), original);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn tts_checks_local_budget_and_auth_before_creating_takes() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path());
    let (_, response) = cli(
        &path,
        &["--apply", "--max-credits", "0"],
        Some("offline_test_key"),
    );
    assert_eq!(response["error"]["code"], "tts_credit_limit");
    let (code, response) = cli(&path, &["--apply"], None);
    assert_eq!(response["error"]["code"], "tts_auth_failed");
    assert_eq!(code, 3);
    assert!(!dir.path().join("takes").exists());
}

#[test]
fn tts_rejects_credentials_embedded_in_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path());
    let key = "dummy_test_3e28b2c7";
    let (_, response) = cli(
        &path,
        &["--retake", "001", "--reason", key, "--dry-run"],
        Some(key),
    );
    assert_eq!(response["error"]["code"], "tts_secret_in_input");
}
