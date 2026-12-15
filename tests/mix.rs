use std::{fs, path::Path, process::Command};

use serde_json::{Value, json};

const MAIN: &str = "tiny-show";

fn wav(path: &Path, milliseconds: u32, hz: f64) {
    const RATE: u32 = 48_000;
    let frames = RATE / 1000 * milliseconds;
    let data_size = frames * 2;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_size).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&RATE.to_le_bytes());
    wav.extend_from_slice(&(RATE * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_size.to_le_bytes());
    for i in 0..frames {
        let sample =
            (6000.0 * (std::f64::consts::TAU * hz * f64::from(i) / f64::from(RATE)).sin()) as i16;
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    fs::write(path, wav).unwrap();
}

fn fixture(dir: &Path) {
    wav(&dir.join("speech.wav"), 800, 700.0);
    wav(&dir.join("song.wav"), 900, 1100.0);
    wav(&dir.join("bed.wav"), 500, 300.0);
    let doc = json!({
        "schema_version":2, "episode_id":MAIN,
        "cues":[
            {"id":"bed","kind":"music_bed","asset":"bed.wav","loop":true,"gain_db":-9.0,
             "start":{"type":"absolute","at_ms":0},"duration_ms":2300},
            {"id":"line:001","line_id":"001","kind":"speech","speaker":"Narrator","text":"Wie geht es dir?",
             "asset":"speech.wav","start":{"type":"absolute","at_ms":0},"duration_ms":800},
            {"id":"song","kind":"song","asset":"song.wav","start":{"type":"cue_end","cue":"line:001","offset_ms":600},
             "duration_ms":900},
            {"id":"subs","kind":"subtitle","start":{"type":"cue_start","cue":"song","offset_ms":100},
             "text":"Musik.","duration_ms":1100},
        ]
    });
    fs::write(
        dir.join("show.json"),
        serde_json::to_vec_pretty(&doc).unwrap(),
    )
    .unwrap();
}

fn mix(dir: &Path, flags: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_scenechime"))
        .current_dir(dir)
        .env("SCENECHIME_LOCK_DIR", dir.join("render-locks"))
        .args(["mix", "show.json"])
        .args(flags)
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stdout)));
    assert!(output.status.success(), "{value}");
    value
}

#[test]
fn preview_has_no_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let preview = mix(dir.path(), &["--variant", "ohne-musik", "--dry-run"]);
    assert_eq!(preview["duration_ms"], 2300);
    assert_eq!(preview["audio_cues"], 2);
    assert_eq!(preview["estimated_credits"], 0);
    assert_eq!(preview["outputs"].as_array().unwrap().len(), 2);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 4);
}

fn energy(path: &Path, start_ms: usize, end_ms: usize) -> f64 {
    let output = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(path)
        .args(["-f", "s16le", "-ac", "1", "-ar", "48000", "-"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let bytes = &output.stdout[start_ms * 96..end_ms * 96];
    let sum: f64 = bytes
        .chunks_exact(2)
        .map(|pair| f64::from(i16::from_le_bytes([pair[0], pair[1]])).powi(2))
        .sum();
    (sum / (bytes.len() / 2) as f64).sqrt()
}

#[test]
#[ignore = "requires FFmpeg with libmp3lame"]
fn master_keeps_song_and_omits_only_bed_in_second_variant() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let result = mix(dir.path(), &["--timeline"]);
    let music = dir.path().join(format!("{MAIN}-mit-musik.mp3"));
    let no_music = dir.path().join(format!("{MAIN}-ohne-musik.mp3"));
    assert!(energy(&music, 1050, 1200) > 20.0);
    assert!(energy(&no_music, 1050, 1200) < 20.0);
    assert!(energy(&no_music, 1600, 2100) > 200.0);

    let report_path = dir.path().join(format!("{MAIN}-mix-report.json"));
    let report: Value = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    assert_eq!(report["line_starts_ms"]["001"], 0);
    assert_eq!(result["duration_ms"], 2300);
    for variant in report["variants"].as_array().unwrap() {
        assert!(variant["duration_ms"].as_u64().unwrap().abs_diff(2300) <= 10);
        assert!(
            variant["loudness_delta_lu"].as_f64().unwrap().abs() <= 0.15,
            "{variant}"
        );
        assert!(
            variant["true_peak_dbtp"].as_f64().unwrap() <= -1.5,
            "{variant}"
        );
    }
    let old_report = fs::read(&report_path).unwrap();
    let old_mix = fs::read(&no_music).unwrap();
    let retry = mix(dir.path(), &["--timeline"]);
    assert_eq!(fs::read(&report_path).unwrap(), old_report);
    assert_eq!(fs::read(&no_music).unwrap(), old_mix);
    assert!(
        retry["writes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["changed"] == false)
    );
}

#[test]
#[ignore = "requires FFmpeg with libmp3lame"]
fn master_preserves_headroom_for_hot_pcm() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let path = dir.path().join("show.json");
    let mut project: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let cues = project["cues"].as_array_mut().unwrap();
    cues[1]["gain_db"] = json!(18.0);
    cues[2]["gain_db"] = json!(18.0);
    fs::write(path, serde_json::to_vec(&project).unwrap()).unwrap();

    let result = mix(dir.path(), &["--variant", "ohne-musik"]);
    let variant = &result["variants"][0];
    assert!(
        variant["premix_gain_db"].as_f64().unwrap() < -1.0,
        "{variant}"
    );
    assert!(
        variant["loudness_delta_lu"].as_f64().unwrap().abs() <= 0.15,
        "{variant}"
    );
    assert!(
        variant["true_peak_dbtp"].as_f64().unwrap() <= -1.5,
        "{variant}"
    );
    assert!(variant["duration_ms"].as_u64().unwrap().abs_diff(2300) <= 10);
}
