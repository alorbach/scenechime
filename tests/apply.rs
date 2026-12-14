use std::{
    fs,
    path::Path,
    process::{Command, Output, Stdio},
};

use scenechime::load_project;
use serde_json::Value;
use tempfile::TempDir;

fn fixture(format: &str) -> (TempDir, std::path::PathBuf, Vec<u8>) {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join(format!("episode.{format}"));
    let original = if format == "json" {
        let value: Value =
            serde_yaml_ng::from_slice(include_bytes!("../examples/episode.yaml")).unwrap();
        serde_json::to_vec_pretty(&value).unwrap()
    } else {
        include_bytes!("../examples/episode.yaml").to_vec()
    };
    fs::write(&project, &original).unwrap();
    (dir, project, original)
}

fn wav(path: &Path, seconds: u32, frequency: u32) {
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
        .arg(format!(
            "sine=frequency={frequency}:sample_rate=8000:duration={seconds}"
        ))
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success());
}

fn command(dir: &Path, project: &Path, target: &str, audio: &Path, apply: bool) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_scenechime"));
    cmd.current_dir(dir)
        .arg("replace-song")
        .arg(project)
        .arg(target)
        .arg(audio);
    if apply {
        cmd.arg("--apply");
    }
    cmd
}

fn response(output: Output, success: bool) -> Value {
    let value: Value = serde_json::from_slice(&output.stdout).expect("CLI must return JSON");
    assert_eq!(
        output.status.success(),
        success,
        "{value}; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(value["ok"], success);
    value
}

fn backup_path(dir: &Path, response: &Value) -> std::path::PathBuf {
    let path = Path::new(
        response["backup"]
            .as_str()
            .expect("changed operation has a backup"),
    );
    if path.is_absolute() {
        path.to_owned()
    } else {
        dir.join(path)
    }
}

fn backup_count(dir: &Path) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "bak"))
        .count()
}

#[test]
#[ignore = "requires ffmpeg and ffprobe on PATH"]
fn apply_and_retry_for_yaml_and_json() {
    for format in ["yaml", "json"] {
        let (dir, project, original) = fixture(format);
        let audio = dir.path().join("new song.wav");
        wav(&audio, 4, 440);
        let first = response(
            command(dir.path(), &project, "song.placeholder", &audio, true)
                .output()
                .unwrap(),
            true,
        );
        assert_eq!(first["episode_id"], "first-night");
        assert_eq!(first["changed"], true);
        assert_eq!(first["replacement"]["duration_delta_ms"], 1000);
        let shifted = first["replacement"]["shifted"].as_array().unwrap();
        for id in ["voice.ada.closing", "image.04", "subtitle.closing"] {
            let cue = shifted.iter().find(|item| item["id"] == id).unwrap();
            assert_eq!(cue["old_start_ms"], 9500);
            assert_eq!(cue["new_start_ms"], 10500);
        }
        assert_eq!(shifted.len(), 3);
        assert_eq!(fs::read(backup_path(dir.path(), &first)).unwrap(), original);
        assert_eq!(backup_count(dir.path()), 1);
        let updated = load_project(&project).unwrap();
        let song = updated
            .cues
            .iter()
            .find(|cue| cue.id == "song.placeholder")
            .unwrap();
        assert_eq!(song.duration_ms, 4000);
        assert!(!song.placeholder);
        assert_eq!(song.asset.as_deref(), Some("new song.wav"));
        let bytes = fs::read(&project).unwrap();
        let modified = fs::metadata(&project).unwrap().modified().unwrap();
        let retry = response(
            command(dir.path(), &project, "song.placeholder", &audio, true)
                .output()
                .unwrap(),
            true,
        );
        assert_eq!(retry["changed"], false);
        assert!(retry["backup"].is_null());
        assert_eq!(fs::read(&project).unwrap(), bytes);
        assert_eq!(
            fs::metadata(&project).unwrap().modified().unwrap(),
            modified
        );
        assert_eq!(backup_count(dir.path()), 1);
    }
}

#[test]
#[ignore = "requires ffmpeg and ffprobe on PATH"]
fn equal_duration_different_asset_is_a_change() {
    let (dir, project, _) = fixture("yaml");
    let first_audio = dir.path().join("first.wav");
    let second_audio = dir.path().join("second.wav");
    wav(&first_audio, 4, 440);
    wav(&second_audio, 4, 880);
    response(
        command(dir.path(), &project, "song.placeholder", &first_audio, true)
            .output()
            .unwrap(),
        true,
    );
    let before = fs::read(&project).unwrap();
    let result = response(
        command(
            dir.path(),
            &project,
            "song.placeholder",
            &second_audio,
            true,
        )
        .output()
        .unwrap(),
        true,
    );
    assert_eq!(result["changed"], true);
    assert_eq!(result["replacement"]["duration_delta_ms"], 0);
    assert!(
        result["replacement"]["shifted"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(fs::read(backup_path(dir.path(), &result)).unwrap(), before);
    assert_eq!(backup_count(dir.path()), 2);
    let updated = load_project(&project).unwrap();
    assert_eq!(
        updated
            .cues
            .iter()
            .find(|cue| cue.id == "song.placeholder")
            .unwrap()
            .asset
            .as_deref(),
        Some("second.wav")
    );
}

#[test]
#[ignore = "requires ffmpeg and ffprobe on PATH"]
fn invalid_operations_leave_project_and_backups_untouched() {
    let (dir, project, original) = fixture("yaml");
    let audio = dir.path().join("song.wav");
    let invalid = dir.path().join("invalid.wav");
    wav(&audio, 4, 440);
    fs::write(&invalid, b"not audio").unwrap();
    for (target, input, apply) in [
        ("song.placeholder", audio.as_path(), false),
        ("missing", audio.as_path(), true),
        ("voice.ada.warning", audio.as_path(), true),
        ("song.placeholder", invalid.as_path(), true),
    ] {
        response(
            command(dir.path(), &project, target, input, apply)
                .output()
                .unwrap(),
            false,
        );
        assert_eq!(fs::read(&project).unwrap(), original);
        assert_eq!(backup_count(dir.path()), 0);
    }
}

#[test]
#[ignore = "requires ffmpeg and ffprobe on PATH"]
fn simultaneous_identical_requests_apply_once() {
    let (dir, project, original) = fixture("yaml");
    let audio = dir.path().join("song.wav");
    wav(&audio, 4, 440);
    let first = command(dir.path(), &project, "song.placeholder", &audio, true)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let second = command(dir.path(), &project, "song.placeholder", &audio, true)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let results = [
        response(first.wait_with_output().unwrap(), true),
        response(second.wait_with_output().unwrap(), true),
    ];
    let changed: Vec<_> = results
        .iter()
        .filter(|result| result["changed"] == true)
        .collect();
    let unchanged: Vec<_> = results
        .iter()
        .filter(|result| result["changed"] == false)
        .collect();
    assert_eq!(changed.len(), 1, "{results:?}");
    assert_eq!(unchanged.len(), 1, "{results:?}");
    assert!(unchanged[0]["backup"].is_null());
    assert_eq!(
        fs::read(backup_path(dir.path(), changed[0])).unwrap(),
        original
    );
    assert_eq!(backup_count(dir.path()), 1);
}
