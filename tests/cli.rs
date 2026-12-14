use std::{path::Path, process::Command};

use scenechime::{load_project, timeline};
use serde_json::Value;

fn episode_path() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/episode.yaml")
}

#[test]
fn example_plans_as_structured_json() {
    let output = Command::new(env!("CARGO_BIN_EXE_scenechime"))
        .arg("plan")
        .arg(episode_path())
        .output()
        .unwrap();
    assert!(output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["timeline"]["episode_id"], "first-night");
    let cues = result["timeline"]["cues"].as_array().unwrap();
    let door = cues.iter().find(|cue| cue["id"] == "fx.door.slam").unwrap();
    assert_eq!(door["start_ms"], 1120);
}

#[test]
fn cli_reports_invalid_arguments_as_json() {
    let output = Command::new(env!("CARGO_BIN_EXE_scenechime"))
        .arg("plan")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["ok"], false);
    assert_eq!(result["error"]["code"], "invalid_arguments");
}

#[test]
fn song_replacement_shifts_closing_audio_image_and_subtitle() {
    let mut project = load_project(&episode_path()).unwrap();
    let before = timeline::resolve(&project).unwrap();

    let song = project
        .cues
        .iter_mut()
        .find(|cue| cue.id == "song.placeholder")
        .unwrap();
    song.duration_ms = 101_000;
    song.placeholder = false;
    let after = timeline::resolve(&project).unwrap();

    for (old, new) in before.cues.iter().map(|old| {
        let new = after.cues.iter().find(|cue| cue.id == old.id).unwrap();
        (old, new)
    }) {
        match old.id.as_str() {
            "image.04" | "voice.ada.closing" | "subtitle.closing" => {
                assert_eq!(new.start_ms - old.start_ms, 98_000, "{}", old.id);
                assert_eq!(new.end_ms - old.end_ms, 98_000, "{}", old.id);
            }
            "song.placeholder" => {
                assert_eq!(new.start_ms, old.start_ms);
                assert_eq!(new.end_ms - old.end_ms, 98_000);
            }
            _ => assert_eq!(new.start_ms, old.start_ms, "{}", old.id),
        }
    }
    assert_eq!(after.audio_duration_ms - before.audio_duration_ms, 98_000);
}
