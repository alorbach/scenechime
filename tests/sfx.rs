use scenechime::{load_project, sfx, timeline};
use serde_json::json;
use std::{fs, path::Path};
fn call(parts: &[&str]) -> Result<serde_json::Value, serde_json::Value> {
    sfx::run(&parts.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}
fn wav(path: &Path) {
    let n = 16000u32;
    let mut data = Vec::new();
    data.extend(b"RIFF");
    data.extend((36 + n).to_le_bytes());
    data.extend(b"WAVEfmt ");
    data.extend(16u32.to_le_bytes());
    data.extend(1u16.to_le_bytes());
    data.extend(1u16.to_le_bytes());
    data.extend(8000u32.to_le_bytes());
    data.extend(16000u32.to_le_bytes());
    data.extend(2u16.to_le_bytes());
    data.extend(16u16.to_le_bytes());
    data.extend(b"data");
    data.extend(n.to_le_bytes());
    data.resize(44 + n as usize, 0);
    fs::write(path, data).unwrap()
}
fn write(path: &Path, v: serde_json::Value) {
    fs::write(path, serde_json::to_vec_pretty(&v).unwrap()).unwrap()
}
#[test]
fn validates_and_resolves_word_anchored_cue_safely() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    wav(&dir.join("bell.wav"));
    let cat = dir.join("catalog.json");
    write(
        &cat,
        json!({"clips":[{"name":"bell","file":"bell.wav","duration_ms":1000,"tags":["glocke"],"license":"CC0-1.0","origin":"fixture","version":"1","gain_db":-2.0}]}),
    );
    let project = dir.join("episode.json");
    write(
        &project,
        json!({"schema_version":2,"episode_id":"test","cues":[{"id":"voice","kind":"speech","start":{"type":"absolute","at_ms":100},"duration_ms":1000,"word_marks_ms":{"run":250}},{"id":"fx","kind":"sfx","start":{"type":"word","cue":"voice","word":"run"},"duration_ms":0,"text":"glocke"}]}),
    );
    let p = project.to_str().unwrap();
    let c = cat.to_str().unwrap();
    assert_eq!(call(&["validate", c]).unwrap()["ok"], true);
    let before = fs::read(&project).unwrap();
    let preview = call(&["resolve", p, c]).unwrap();
    assert_eq!(preview["matched"], 1);
    assert_eq!(fs::read(&project).unwrap(), before);
    let applied = call(&["resolve", p, c, "--apply"]).unwrap();
    assert!(applied["write"]["backup"].is_string());
    let parsed = load_project(&project).unwrap();
    let cue = parsed.cues.iter().find(|c| c.id == "fx").unwrap();
    assert_eq!(cue.asset.as_deref(), Some("bell.wav"));
    assert_eq!(cue.duration_ms, 1000);
    assert_eq!(cue.gain_db, Some(-2.0));
    assert_eq!(
        timeline::resolve(&parsed)
            .unwrap()
            .cues
            .iter()
            .find(|c| c.id == "fx")
            .unwrap()
            .start_ms,
        350
    );
    assert_eq!(
        call(&["resolve", p, c, "--apply"]).unwrap()["changed"],
        false
    );
}
#[test]
fn rejects_ambiguous_names_and_wrong_duration() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    wav(&dir.join("bell.wav"));
    let cat = dir.join("catalog.json");
    write(
        &cat,
        json!({"clips":[{"name":"bell","file":"bell.wav","duration_ms":1001,"tags":["hit"],"license":"CC0","origin":"test","version":"1"},{"name":"bell two","file":"bell.wav","duration_ms":1000,"tags":["hit"],"license":"CC0","origin":"test","version":"1"}]}),
    );
    let c = cat.to_str().unwrap();
    let valid = call(&["validate", c, "--details"]).unwrap();
    assert_eq!(valid["ok"], false);
    assert_eq!(valid["issues"][0]["code"], "duration_mismatch");
    let project = dir.join("episode.json");
    write(
        &project,
        json!({"schema_version":1,"episode_id":"test","cues":[{"id":"fx","kind":"sfx","start":{"type":"absolute","at_ms":0},"duration_ms":0,"text":"hit"}]}),
    );
    let p = project.to_str().unwrap();
    let report = call(&["resolve", p, c, "--apply", "--details"]).unwrap();
    assert_eq!(report["matched"], 0);
    assert_eq!(report["unresolved"][0]["code"], "ambiguous_match");
    assert!(load_project(&project).unwrap().cues[0].asset.is_none());
}

#[test]
fn resolves_direction_label_and_retains_anchor() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    wav(&dir.join("bell.wav"));
    let cat = dir.join("catalog.json");
    write(
        &cat,
        json!({"clips":[{"name":"Glocke","file":"bell.wav","duration_ms":1000,"tags":["bell"],"license":"CC0","origin":"test","version":"1"}]}),
    );
    let project = dir.join("episode.json");
    write(
        &project,
        json!({"schema_version":2,"episode_id":"test","cues":[{"id":"fx","kind":"pause","start":{"type":"absolute","at_ms":321},"duration_ms":0,"direction":"Glocke: leise"}]}),
    );
    let response = call(&[
        "resolve",
        project.to_str().unwrap(),
        cat.to_str().unwrap(),
        "--apply",
    ])
    .unwrap();
    assert_eq!(response["matched"], 1);
    let p = load_project(&project).unwrap();
    assert_eq!(p.cues[0].kind, scenechime::model::CueKind::Sfx);
    assert_eq!(timeline::resolve(&p).unwrap().cues[0].start_ms, 321);
}

#[test]
fn invalid_catalog_gain_is_reported_and_blank_asset_is_resolved() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    wav(&dir.join("bell.wav"));
    let catalog = dir.join("catalog.json");
    write(
        &catalog,
        json!({"clips":[{"name":"bad","file":"bell.wav","duration_ms":1000,"license":"CC0","origin":"test","version":"1","gain_db":25.0},{"name":"bell","file":"bell.wav","duration_ms":1000,"license":"CC0","origin":"test","version":"1","gain_db":-120.0}]}),
    );
    let valid = call(&["validate", catalog.to_str().unwrap(), "--details"]).unwrap();
    assert_eq!(valid["issues"][0]["code"], "invalid_gain");
    let project = dir.join("episode.json");
    write(
        &project,
        json!({"schema_version":1,"episode_id":"test","cues":[{"id":"fx","kind":"sfx","start":{"type":"absolute","at_ms":0},"duration_ms":0,"asset":"  ","text":"bell"}]}),
    );
    let p = project.to_str().unwrap();
    let c = catalog.to_str().unwrap();
    let result = call(&["resolve", p, c, "--apply"]).unwrap();
    assert_eq!(result["matched"], 1);
    assert_eq!(
        load_project(&project).unwrap().cues[0].asset.as_deref(),
        Some("bell.wav")
    );
}
