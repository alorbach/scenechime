use std::{fs, path::Path, process::Command};

use serde_json::{Value, json};
use tempfile::TempDir;

fn cue(id: &str, kind: &str) -> Value {
    json!({"id": id, "kind": kind, "start": {"type": "absolute", "at_ms": 0}, "duration_ms": 1000})
}

fn issue_pairs(issues: &Value) -> Value {
    Value::Array(
        issues
            .as_array()
            .unwrap()
            .iter()
            .map(|issue| json!({"id":issue["id"], "code":issue["code"]}))
            .collect(),
    )
}

fn project(dir: &Path, cues: Vec<Value>) -> std::path::PathBuf {
    let path = dir.join("episode.json");
    fs::write(
        &path,
        serde_json::to_vec(&json!({"schema_version": 1, "episode_id": "test", "cues": cues}))
            .unwrap(),
    )
    .unwrap();
    path
}

fn status(cwd: &Path, path: &Path, details: bool) -> (bool, Value) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_scenechime"));
    command.current_dir(cwd).arg("status").arg(path);
    if details {
        command.arg("--details");
    }
    let output = command.output().unwrap();
    (
        output.status.success(),
        serde_json::from_slice(&output.stdout).unwrap(),
    )
}

#[test]
fn ambiguous_imported_assets_remain_actionable_until_assigned() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("episode.json");
    let mut doc = json!({
        "schema_version": 2, "episode_id": "test",
        "metadata": {"unresolved_assets": {
            "sound": ["one/sound.wav", "two/sound.wav"],
            "picture": ["one/image.png", "two/image.png"]
        }},
        "cues": [{"id":"sound", "kind":"sfx", "start":{"type":"absolute","at_ms":0}, "duration_ms":100}],
        "scenes": [{"id":"picture", "at":{"type":"absolute","at_ms":0}}]
    });
    fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    let (ok, result) = status(dir.path(), &path, true);
    assert!(ok, "{result}");
    let missing = result["missing"].as_array().unwrap();
    assert_eq!(missing.len(), 2);
    assert_eq!(missing[0]["code"], "asset_ambiguous");
    assert_eq!(
        missing[0]["candidates"],
        json!(["one/sound.wav", "two/sound.wav"])
    );
    assert_eq!(missing[1]["code"], "asset_ambiguous");
    assert_eq!(
        missing[1]["candidates"],
        json!(["one/image.png", "two/image.png"])
    );
    assert_eq!(result["next"]["action"], "resolve_asset");

    doc["cues"][0]["asset"] = json!("fixed.wav");
    doc["scenes"][0]["image"] = json!("fixed.png");
    fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    let (ok, result) = status(dir.path(), &path, true);
    assert!(ok, "{result}");
    assert!(
        result["missing"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["code"] == "missing_file")
    );
}

#[test]
fn example_has_compact_and_detailed_status_without_changing_project() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("episode.yaml");
    let original = include_bytes!("../examples/episode.yaml");
    fs::write(&path, original).unwrap();
    let (success, compact) = status(dir.path(), Path::new("episode.yaml"), false);
    assert!(success, "{compact}");
    assert_eq!(compact["ok"], true);
    assert_eq!(compact["episode_id"], "first-night");
    assert_eq!(compact["ready"], false);
    assert_eq!(
        compact["counts"],
        json!({"total": 13, "done": 2, "missing": 11, "errors": 0})
    );
    assert_eq!(compact["missing"].as_array().unwrap().len(), 5);
    assert_eq!(compact["truncated"], true);
    assert!(compact.get("done").is_none());
    assert_eq!(
        compact,
        status(dir.path(), Path::new("episode.yaml"), false).1
    );
    let (success, details) = status(dir.path(), Path::new("episode.yaml"), true);
    assert!(success, "{details}");
    assert_eq!(details["missing"].as_array().unwrap().len(), 11);
    assert_eq!(details["truncated"], false);
    assert_eq!(
        details["done"],
        json!(["subtitle.warning", "subtitle.closing"])
    );
    assert!(
        details["missing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["id"] == "song.placeholder" && issue["code"] == "placeholder")
    );
    assert_eq!(fs::read(path).unwrap(), original);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn cue_classification_and_error_priority_are_deterministic() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("empty.wav"), []).unwrap();
    fs::create_dir(dir.path().join("directory")).unwrap();
    fs::write(dir.path().join("picture.png"), b"image fixture").unwrap();
    let mut cues = vec![
        cue("pause", "pause"),
        cue("subtitle.ok", "subtitle"),
        cue("subtitle.blank", "subtitle"),
        cue("song.placeholder", "song"),
    ];
    cues[1]["text"] = json!("Hello");
    cues[2]["text"] = json!("  ");
    cues[3]["placeholder"] = json!(true);
    for (id, kind, asset) in [
        ("speech", "speech", ""),
        ("fx", "sfx", "missing.wav"),
        ("music", "music_bed", "empty.wav"),
        ("image.bad", "image", "directory"),
        ("image.ok", "image", "picture.png"),
    ] {
        let mut item = cue(id, kind);
        item["asset"] = json!(asset);
        if kind == "speech" {
            item["speaker"] = json!("Ada");
            item["text"] = json!("Hello");
        }
        cues.push(item);
    }
    let path = project(dir.path(), cues);
    let original = fs::read(&path).unwrap();
    let (success, result) = status(dir.path(), &path, true);
    assert!(success, "{result}");
    assert_eq!(
        result["counts"],
        json!({"total": 9, "done": 3, "missing": 4, "errors": 2})
    );
    assert_eq!(
        issue_pairs(&result["missing"]),
        json!([
            {"id":"subtitle.blank", "code":"missing_text"},
            {"id":"song.placeholder", "code":"placeholder"},
            {"id":"speech", "code":"missing_asset"},
            {"id":"fx", "code":"missing_file"}
        ])
    );
    assert_eq!(
        issue_pairs(&result["errors"]),
        json!([
            {"id":"music", "code":"invalid_asset"},
            {"id":"image.bad", "code":"invalid_asset"}
        ])
    );
    assert_eq!(result["next"]["cue_id"], "music");
    assert_eq!(result["done"], json!(["pause", "subtitle.ok", "image.ok"]));
    assert_eq!(fs::read(path).unwrap(), original);
}

#[test]
fn truncates_each_issue_category_independently() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("empty"), []).unwrap();
    let mut cues = Vec::new();
    for i in 0..7 {
        cues.push(cue(&format!("missing.{i}"), "image"));
        let mut invalid = cue(&format!("error.{i}"), "image");
        invalid["asset"] = json!("empty");
        cues.push(invalid);
    }
    let path = project(dir.path(), cues);
    let (_, compact) = status(dir.path(), &path, false);
    assert_eq!(
        compact["counts"],
        json!({"total": 14, "done": 0, "missing": 7, "errors": 7})
    );
    assert_eq!(compact["missing"].as_array().unwrap().len(), 5);
    assert_eq!(compact["errors"].as_array().unwrap().len(), 5);
    assert_eq!(compact["truncated"], true);
    let (_, details) = status(dir.path(), &path, true);
    assert_eq!(details["missing"].as_array().unwrap().len(), 7);
    assert_eq!(details["errors"].as_array().unwrap().len(), 7);
    assert_eq!(details["truncated"], false);
}

#[test]
fn assets_resolve_relative_to_project_and_ready_suggests_plan() {
    let dir = TempDir::new().unwrap();
    let subdir = dir.path().join("project");
    fs::create_dir(&subdir).unwrap();
    fs::write(subdir.join("picture.png"), b"image fixture").unwrap();
    let mut image = cue("image", "image");
    image["asset"] = json!("picture.png");
    let path = project(&subdir, vec![image, cue("pause", "pause")]);
    let original = fs::read(path).unwrap();
    let (success, result) = status(dir.path(), Path::new("project/episode.json"), true);
    assert!(success, "{result}");
    assert_eq!(result["ready"], true);
    assert_eq!(result["next"]["action"], "plan");
    assert_eq!(
        result["counts"],
        json!({"total": 2, "done": 2, "missing": 0, "errors": 0})
    );
    assert_eq!(fs::read(subdir.join("episode.json")).unwrap(), original);
}

#[test]
fn invalid_load_and_timeline_report_json_errors_with_nonzero_exit() {
    let dir = TempDir::new().unwrap();
    let (success, result) = status(dir.path(), Path::new("absent.json"), false);
    assert!(!success);
    assert_eq!(result["ok"], false);
    assert!(result["error"]["code"].as_str().is_some());
    let mut a = cue("duplicate", "pause");
    a["start"] = json!({"type":"cue_end", "cue":"unknown"});
    let path = project(dir.path(), vec![a]);
    let (success, result) = status(dir.path(), &path, false);
    assert!(!success);
    assert_eq!(result["ok"], false);
    assert!(result["error"]["code"].as_str().is_some());
}

#[test]
#[ignore = "requires ffmpeg and ffprobe on PATH"]
fn audio_is_probed_and_song_duration_mismatch_is_reported() {
    let dir = TempDir::new().unwrap();
    let audio = dir.path().join("song.wav");
    assert!(
        Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=8000:duration=1"
            ])
            .arg(&audio)
            .status()
            .unwrap()
            .success()
    );
    let mut song = cue("song", "song");
    song["asset"] = json!("song.wav");
    song["duration_ms"] = json!(2000);
    let path = project(dir.path(), vec![song.clone()]);
    let original = fs::read(&path).unwrap();
    let (success, result) = status(dir.path(), &path, true);
    assert!(success, "{result}");
    assert_eq!(
        issue_pairs(&result["errors"]),
        json!([{"id":"song", "code":"duration_mismatch"}])
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    song["duration_ms"] = json!(1000);
    project(dir.path(), vec![song]);
    let (success, result) = status(dir.path(), &path, true);
    assert!(success, "{result}");
    assert_eq!(result["ready"], true);
    assert_eq!(result["next"]["action"], "plan");
}
