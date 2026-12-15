use scenechime::import;
use serde_json::json;
use std::fs;

#[test]
fn explicit_role_notes_are_matched_to_real_lines_and_keep_their_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("episode.json");
    let cues: Vec<_> = ["024", "026", "038", "042", "059", "060"]
        .iter()
        .enumerate()
        .map(|(i, id)| {
            json!({
                "id": format!("line:{id}"), "line_id": format!("line:{id}"), "kind": "speech",
                "start": {"type":"absolute", "at_ms":i*1000}, "duration_ms": 800,
                "speaker": "A", "text": "Hallo"
            })
        })
        .collect();
    let note = "- Sprecherzuordnung im Skript: Zeilen 024, 026, 038, 042 und 059 sind vermutlich falsch zugeordnet (siehe Bericht).";
    fs::write(&path, serde_json::to_vec(&json!({"schema_version":2, "episode_id":"test", "metadata":{"image_brief_markdown":note}, "cues":cues})).unwrap()).unwrap();
    let result = import::run(&[
        "check".into(),
        "roles".into(),
        path.to_str().unwrap().into(),
    ])
    .unwrap();
    let notes: Vec<_> = result["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["code"] == "role_note_in_brief")
        .collect();
    assert_eq!(
        notes
            .iter()
            .map(|v| v["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["line:024", "line:026", "line:038", "line:042", "line:059"]
    );
    assert!(
        notes
            .iter()
            .all(|v| v["source"] == "metadata.image_brief_markdown" && v["note"] == note)
    );
}

#[test]
fn unrelated_line_numbers_do_not_create_role_notes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("episode.json");
    fs::write(&path, serde_json::to_vec(&json!({"schema_version":2,"episode_id":"test","metadata":{"image_brief_markdown":"Zeilen 024 und 026 sind fertig. Bild 024 ist vermutlich zu groß."},"cues":[{"id":"line:024","line_id":"024","kind":"speech","start":{"type":"absolute","at_ms":0},"duration_ms":100,"speaker":"A","text":"Hallo"}]})).unwrap()).unwrap();
    let result = import::run(&[
        "check".into(),
        "roles".into(),
        path.to_str().unwrap().into(),
    ])
    .unwrap();
    assert!(
        !result["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["code"] == "role_note_in_brief")
    );
}
