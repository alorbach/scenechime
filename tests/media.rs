use std::{fs, path::Path, process::Command};

use serde_json::Value;

#[test]
#[ignore = "requires ffmpeg and ffprobe on PATH"]
fn measured_song_shifts_only_dependent_cues_without_writing_the_project() {
    let dir = std::env::temp_dir().join(format!("scenechime-media-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let audio = dir.join("Test Lied.wav");
    let project = dir.join("episode.yaml");
    let original = include_bytes!("../examples/episode.yaml");
    fs::write(&project, original).unwrap();
    let generated = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
        .arg("sine=frequency=440:sample_rate=8000:duration=101")
        .arg(&audio)
        .status()
        .unwrap();
    assert!(generated.success());

    let run = |args: &[&Path]| {
        let output = Command::new(env!("CARGO_BIN_EXE_scenechime"))
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap();
        let response: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(output.status.success(), "{response}");
        response
    };
    let probe = run(&[Path::new("probe"), &audio]);
    assert_eq!(probe["duration_ms"], 101_000);
    let args = [
        Path::new("plan"),
        &project,
        Path::new("--replace-song"),
        Path::new("song.placeholder"),
        Path::new("Test Lied.wav"),
    ];
    let result = run(&args);
    assert_eq!(result, run(&args));
    let diff = &result["replacement"];
    assert_eq!(diff["duration_delta_ms"], 98_000);
    let shifted = diff["shifted"].as_array().unwrap();
    assert_eq!(shifted.len(), 3);
    for id in ["voice.ada.closing", "image.04", "subtitle.closing"] {
        let change = shifted.iter().find(|item| item["id"] == id).unwrap();
        assert_eq!(change["old_start_ms"], 9500);
        assert_eq!(change["new_start_ms"], 107_500);
    }
    assert_eq!(fs::read(&project).unwrap(), original);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    fs::remove_file(audio).unwrap();
    fs::remove_file(project).unwrap();
    fs::remove_dir(dir).unwrap();
}
