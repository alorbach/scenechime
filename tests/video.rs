use std::{fs, path::Path, process::Command};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_scenechime");

fn ffmpeg(args: &[&str], directory: &Path) {
    let output = Command::new("ffmpeg")
        .current_dir(directory)
        .args(["-hide_banner", "-nostdin", "-loglevel", "error"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn cli(directory: &Path, args: &[&str], success: bool) -> Value {
    let output = Command::new(BIN)
        .current_dir(directory)
        .env("SCENECHIME_LOCK_DIR", directory.join("render-locks"))
        .args(args)
        .output()
        .unwrap();
    let result: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stdout)));
    assert_eq!(output.status.success(), success, "{result}");
    result
}

fn fixture(directory: &Path) {
    for (name, color) in [("one.jpg", "coral"), ("two.png", "skyblue")] {
        ffmpeg(
            &[
                "-f",
                "lavfi",
                "-i",
                &format!("color=c={color}:s=320x180"),
                "-frames:v",
                "1",
                "-threads",
                "1",
                name,
            ],
            directory,
        );
    }
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "anoisesrc=c=pink:a=0.25:d=2.4:r=48000:seed=17",
            "-ar",
            "48000",
            "-ac",
            "2",
            "mix.wav",
        ],
        directory,
    );
    let project = json!({
        "schema_version":2, "episode_id":"fixture",
        "metadata":{"title_card":{"lines":["Ein Hörspiel","Folge eins"],"start_ms":100,"end_ms":900}},
        "cues":[{"id":"sub","kind":"subtitle","start":{"type":"absolute","at_ms":150},"duration_ms":800,"text":"Hör genau hin!"}],
        "scenes":[
            {"id":"one","at":"start","image":"one.jpg"},
            {"id":"two","at":{"type":"absolute","at_ms":1200},"image":"two.png"},
        ],
    });
    fs::write(directory.join("episode.json"), project.to_string()).unwrap();
}

#[test]
#[ignore = "requires ffmpeg with libx264 and libass, and ffprobe"]
fn render_and_verify_spotify_profile() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let plan = cli(
        dir.path(),
        &[
            "render-video",
            "episode.json",
            "--profile",
            "spotify",
            "--audio",
            "mix.wav",
            "--dry-run",
        ],
        true,
    );
    assert_eq!(plan["image_count"], 2);
    assert_eq!(plan["expected_video_frames"], 72);
    assert!(!dir.path().join("fixture-spotify.mp4").exists());
    let report = cli(
        dir.path(),
        &[
            "render-video",
            "episode.json",
            "--profile",
            "spotify",
            "--audio",
            "mix.wav",
        ],
        true,
    );
    assert_eq!(report["verification"]["passed"], true, "{report}");
    assert_eq!(
        report["verification"]["checks"]["video_codec"]["pixel_format"],
        "yuv420p"
    );
    assert_eq!(report["verification"]["checks"]["keyframes"]["count"], 3);
    assert!(
        fs::read_to_string(dir.path().join("fixture-spotify.srt"))
            .unwrap()
            .contains("Hör genau hin!")
    );
    assert!(
        fs::read_to_string(dir.path().join("fixture-spotify.ass"))
            .unwrap()
            .contains("Ein Hörspiel")
    );
    assert!(dir.path().join("fixture-spotify.report.json").is_file());
    let verified = cli(
        dir.path(),
        &[
            "verify-video",
            "fixture-spotify.mp4",
            "--profile",
            "spotify",
            "--audio",
            "mix.wav",
        ],
        true,
    );
    assert_eq!(verified, report["verification"]);
}

#[test]
#[ignore = "requires ffmpeg with libx264 and libass, and ffprobe"]
fn imported_scene_transition_is_centered_on_its_anchor() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let path = dir.path().join("episode.json");
    let mut project: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    project["scenes"][0]["id"] = json!("legacy.scene.000");
    project["scenes"][1]["id"] = json!("legacy.scene.001");
    fs::write(&path, project.to_string()).unwrap();
    cli(
        dir.path(),
        &["render-video", "episode.json", "--audio", "mix.wav"],
        true,
    );
    let report: Value =
        serde_json::from_slice(&fs::read(dir.path().join("fixture-spotify.report.json")).unwrap())
            .unwrap();
    assert_eq!(report["scenes"][1]["start_frame"], 36);
    assert_eq!(report["scenes"][1]["transition_start_frame"], 27);
    assert_eq!(report["scenes"][1]["transition_frames"], 18);
    let pixel = |position: &str| {
        let output = Command::new("ffmpeg")
            .current_dir(dir.path())
            .args([
                "-v",
                "error",
                "-ss",
                position,
                "-i",
                "fixture-spotify.mp4",
                "-frames:v",
                "1",
                "-vf",
                "scale=1:1",
                "-threads",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "-",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout.len(), 3);
        output.stdout
    };
    let before = pixel("0.900");
    let middle = pixel("1.200");
    let after = pixel("1.500");
    assert!(
        before[0] > middle[0] && middle[0] > after[0],
        "{before:?} {middle:?} {after:?}"
    );
    assert!(
        before[2] < middle[2] && middle[2] < after[2],
        "{before:?} {middle:?} {after:?}"
    );
}

#[test]
#[ignore = "requires ffmpeg with libx264 and ffprobe"]
fn verify_rejects_black_frames_and_wrong_gop() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:s=320x180:r=30:d=2.4",
            "-i",
            "mix.wav",
            "-c:v",
            "libx264",
            "-g",
            "60",
            "-sc_threshold",
            "0",
            "-c:a",
            "aac",
            "-threads",
            "1",
            "invalid.mp4",
        ],
        dir.path(),
    );
    let result = cli(
        dir.path(),
        &[
            "verify-video",
            "invalid.mp4",
            "--profile",
            "spotify",
            "--audio",
            "mix.wav",
        ],
        false,
    );
    assert_eq!(
        result["error"]["code"], "video_verification_failed",
        "{result}"
    );
    let checks = &result["error"]["report"]["checks"];
    assert_eq!(checks["black_frames"]["passed"], false);
    assert_eq!(checks["keyframes"]["passed"], false);
}
