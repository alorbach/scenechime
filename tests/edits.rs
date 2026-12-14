use scenechime::edits;
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};
fn call(v: &[&str]) -> Result<Value, Value> {
    edits::run(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}
fn available() -> bool {
    Command::new("ffprobe").arg("-version").output().is_ok()
        && Command::new("ffmpeg").arg("-version").output().is_ok()
}
fn wav(path: &Path, ms: u32) {
    let rate = 16000u32;
    let len = rate * ms / 1000 * 2;
    let mut data = Vec::new();
    data.extend_from_slice(b"RIFF");
    data.extend_from_slice(&(36 + len).to_le_bytes());
    data.extend_from_slice(b"WAVEfmt ");
    data.extend_from_slice(&16u32.to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&rate.to_le_bytes());
    data.extend_from_slice(&(rate * 2).to_le_bytes());
    data.extend_from_slice(&2u16.to_le_bytes());
    data.extend_from_slice(&16u16.to_le_bytes());
    data.extend_from_slice(b"data");
    data.extend_from_slice(&len.to_le_bytes());
    data.resize(44 + len as usize, 0);
    fs::write(path, data).unwrap();
}
fn project(path: &Path, id: &str, audio: &str, text: &str) {
    let doc = json!({"schema_version":2,"episode_id":id,"metadata":{"series":"demo"},"cast":{"alice":{"provider":"test","voice_id":"voice"}},"cues":[{"id":"line","kind":"speech","speaker":"alice","text":text,"asset":audio,"duration_ms":1000,"start":{"type":"absolute","at_ms":0},"word_marks_ms":{"hello":0,"world":500}},{"id":"next","kind":"speech","speaker":"alice","text":"next","duration_ms":200,"start":{"type":"cue_end","cue":"line"}}]});
    fs::write(path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
}
#[test]
fn line_replace_reports_shift_and_only_writes_with_apply() {
    if !available() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("project.json");
    let a = d.path().join("a.wav");
    let b = d.path().join("b.wav");
    wav(&a, 1000);
    wav(&b, 1500);
    project(&p, "e1", "a.wav", "hello world");
    let before = fs::read(&p).unwrap();
    let (p, b) = (p.to_str().unwrap(), b.to_str().unwrap());
    let result = call(&["line", "replace", p, "line", b]).unwrap();
    assert_eq!(result["plan"]["delta_ms"], 500);
    assert_eq!(result["plan"]["shifted"][0]["id"], "next");
    assert_eq!(fs::read(p).unwrap(), before);
    let result = call(&["line", "replace", p, "line", b, "--apply"]).unwrap();
    assert!(result["write"]["backup"].is_string());
    assert_eq!(
        fs::read(result["write"]["backup"].as_str().unwrap()).unwrap(),
        before
    );
}
#[test]
fn compare_and_align_report_real_metadata_and_word_coverage() {
    if !available() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("song.json");
    let a = d.path().join("a.wav");
    let b = d.path().join("b.wav");
    let w = d.path().join("words.json");
    wav(&a, 1000);
    wav(&b, 1500);
    fs::write(&p,serde_json::to_vec(&json!({"schema_version":2,"episode_id":"e","cues":[{"id":"song","kind":"song","text":"hello brave world","duration_ms":1000,"asset":"a.wav","start":{"type":"absolute","at_ms":0}},{"id":"next","kind":"speech","duration_ms":100,"start":{"type":"cue_end","cue":"song"}}]})).unwrap()).unwrap();
    fs::write(&w,br#"{"words":[{"word":"hello","start":0.0,"end":0.2},{"word":"world","start":0.5,"end":0.7}]}"#).unwrap();
    let (p, a, b, w) = (
        p.to_str().unwrap(),
        a.to_str().unwrap(),
        b.to_str().unwrap(),
        w.to_str().unwrap(),
    );
    let output = Command::new(env!("CARGO_BIN_EXE_scenechime"))
        .args(["plan", p, "--compare-songs", a, b])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let compared: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(compared["ok"], true);
    assert_eq!(compared["candidates"].as_array().unwrap().len(), 2);
    assert_eq!(compared["candidates"][1]["audio"]["sample_rate"], 16000);
    assert_eq!(
        compared["candidates"][1]["plan"]["details"]["duration_delta_ms"],
        500
    );
    let aligned = call(&[
        "song",
        "align-words",
        p,
        "song",
        "--words",
        w,
        "--audio",
        b,
        "--apply",
    ])
    .unwrap();
    assert_eq!(aligned["matched_words"], 2);
    assert_eq!(aligned["total_words"], 3);
    assert_eq!(aligned["plan"]["delta_ms"], 500);
    assert_eq!(aligned["word_marks_ms"]["world"], 500);
}
#[test]
fn reuse_cuts_a_new_take_and_records_reason() {
    if !available() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let target = d.path().join("target.json");
    let source = d.path().join("source.json");
    let audio = d.path().join("a.wav");
    wav(&audio, 1000);
    project(&target, "target", "a.wav", "hello");
    project(&source, "source", "a.wav", "hello world");
    let (t, s) = (target.to_str().unwrap(), source.to_str().unwrap());
    let opts = [
        "reuse",
        "apply",
        t,
        "line",
        s,
        "line",
        "--reason",
        "same take",
        "--approved-by",
        "editor",
        "--start-word",
        "hello",
        "--end-word",
        "hello",
    ];
    let before = fs::read(t).unwrap();
    let preview = call(&opts).unwrap();
    assert_eq!(preview["plan"]["delta_ms"], -500);
    assert_eq!(fs::read(t).unwrap(), before);
    let mut args = opts.to_vec();
    args.push("--apply");
    let applied = call(&args).unwrap();
    assert_eq!(applied["source"], "reuse:source/line");
    assert!(applied["asset_write"]["changed"].as_bool().unwrap());
    let doc: Value = serde_json::from_slice(&fs::read(t).unwrap()).unwrap();
    assert_eq!(doc["exceptions"][0]["reason"], "same take");
    assert_eq!(doc["cues"][0]["duration_ms"], 500);
    let saved = fs::read(t).unwrap();
    let retried = call(&args).unwrap();
    assert_eq!(retried["write"]["changed"], false);
    assert!(retried["write"]["backup"].is_null());
    assert_eq!(retried["asset_write"]["changed"], false);
    assert_eq!(fs::read(t).unwrap(), saved);
    let retry_doc: Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(retry_doc["exceptions"].as_array().unwrap().len(), 1);
    assert_eq!(fs::read(&audio).unwrap().len(), 32044);
}

#[test]
fn retarget_retry_does_not_duplicate_exception_or_backup() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("project.json");
    project(&p, "e1", "a.wav", "hello world");
    let mut doc: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
    doc["cast"]["bob"] = json!({"provider":"test","voice_id":"bob"});
    fs::write(&p, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
    let name = p.to_str().unwrap();
    let args = [
        "line",
        "retarget-speaker",
        name,
        "line",
        "bob",
        "--reason",
        "editorial change",
        "--approved-by",
        "editor",
        "--apply",
    ];
    let first = call(&args).unwrap();
    assert!(first["write"]["backup"].is_string());
    let saved = fs::read(&p).unwrap();
    let second = call(&args).unwrap();
    assert_eq!(second["write"]["changed"], false);
    assert!(second["write"]["backup"].is_null());
    assert_eq!(fs::read(&p).unwrap(), saved);
    let final_doc: Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(final_doc["exceptions"].as_array().unwrap().len(), 1);
}

#[cfg(windows)]
#[test]
fn reject_windows_network_and_device_paths_before_io() {
    for path in [
        r"\\nonexistent.invalid\share\episode.json",
        r"\\?\UNC\nonexistent.invalid\share\episode.json",
        r"\\.\device",
    ] {
        let error = call(&["line", "replace", path, "line", "local.wav"]).unwrap_err();
        assert_eq!(error["code"], "project_file_invalid");
    }
    let d = tempfile::tempdir().unwrap();
    let project_path = d.path().join("project.json");
    project(&project_path, "e1", "a.wav", "hello world");
    for path in [
        r"\\nonexistent.invalid\share\a.wav",
        r"\\?\UNC\nonexistent.invalid\share\a.wav",
        r"\\.\device",
    ] {
        let error = call(&[
            "line",
            "replace",
            project_path.to_str().unwrap(),
            "line",
            path,
        ])
        .unwrap_err();
        assert_eq!(error["code"], "audio_file_invalid");
    }
}
