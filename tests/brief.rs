use scenechime::brief;
use serde_json::json;
use std::{fs, path::Path};
fn call(parts: &[&str]) -> Result<serde_json::Value, serde_json::Value> {
    brief::run(&parts.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}
fn ppm(path: &Path, color: [u8; 3]) {
    let mut data = b"P6\n320 180\n255\n".to_vec();
    for _ in 0..(320 * 180) {
        data.extend_from_slice(&color);
    }
    fs::write(path, data).unwrap();
}
#[test]
fn briefing_produces_lints_without_overwriting_by_default() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("project.json");
    ppm(&d.path().join("a.ppm"), [255, 0, 0]);
    ppm(&d.path().join("b.ppm"), [0, 255, 0]);
    fs::write(&p,serde_json::to_vec(&json!({"schema_version":2,"episode_id":"test","metadata":{"image_brief_markdown":"Use watercolour"},"cues":[{"id":"voice","kind":"speech","start":{"type":"absolute","at_ms":0},"duration_ms":50000,"speaker":"Ada","text":"Hallo"}],"cast":{"Ada":{"look":"blue coat","rules":["no words"]}},"scenes":[{"id":"a","at":"start","image":"a.ppm","characters":["Ada"]},{"id":"b","at":{"type":"absolute","at_ms":10000},"image":"b.ppm"}]})).unwrap()).unwrap();
    let file = p.to_str().unwrap();
    let result = call(&["brief", file, "--details"]).unwrap();
    assert_eq!(result["scenes"], 2);
    assert!(!d.path().join("scenechime-brief").exists());
    assert!(
        result["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "image_hold_under_15s")
    );
    call(&["brief", file, "--apply"]).unwrap();
    let folder = d.path().join("scenechime-brief");
    assert!(
        fs::read_to_string(folder.join("bildauftrag.md"))
            .unwrap()
            .contains("blue coat")
    );
    assert!(
        fs::read_to_string(folder.join("bildauftrag.md"))
            .unwrap()
            .contains("Use watercolour")
    );
    assert!(folder.join("redo.json").exists());
    assert!(folder.join("scenes.json").exists());
    call(&["contact-sheet", file, "--apply"]).unwrap();
    assert!(folder.join("contact-sheet.jpg").is_file());
    let repeated = call(&["brief", file, "--apply"]).unwrap();
    assert!(
        repeated["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["changed"] == false)
    );
}
#[test]
fn single_image_contact_sheet_is_generated_and_missing_is_reported() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("project.json");
    ppm(&d.path().join("a.ppm"), [255, 0, 0]);
    fs::write(&p,serde_json::to_vec(&json!({"schema_version":2,"episode_id":"test","cues":[],"scenes":[{"id":"a","at":"start","image":"a.ppm"}]})).unwrap()).unwrap();
    let file = p.to_str().unwrap();
    let plan = call(&["contact-sheet", file]).unwrap();
    assert_eq!(plan["output"]["dry_run"], true);
    assert!(!d.path().join("scenechime-brief").exists());
    call(&["contact-sheet", file, "--apply"]).unwrap();
    let sheet = d.path().join("scenechime-brief/contact-sheet.jpg");
    assert_eq!(&fs::read(&sheet).unwrap()[..2], &[0xff, 0xd8]);
    fs::remove_file(d.path().join("a.ppm")).unwrap();
    assert_eq!(
        call(&["contact-sheet", file]).unwrap_err()["code"],
        "images_incomplete"
    );
}

#[test]
fn refuses_collisions_before_writing_any_brief_output() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let p = root.join("project.json");
    fs::write(
        &p,
        serde_json::to_vec(&json!({"schema_version":2,"episode_id":"test","cues":[],"scenes":[]}))
            .unwrap(),
    )
    .unwrap();
    let legacy = root.join("scenes.json");
    fs::write(&legacy, b"{\"scenes\":[]}").unwrap();
    let before = fs::read(&legacy).unwrap();
    let result = call(&[
        "brief",
        p.to_str().unwrap(),
        "--output-dir",
        root.to_str().unwrap(),
        "--apply",
    ])
    .unwrap_err();
    assert_eq!(result["code"], "output_conflict");
    assert_eq!(fs::read(&legacy).unwrap(), before);
    assert!(!root.join("bildauftrag.md").exists());
    assert!(!root.join("redo.json").exists());
}
#[test]
fn refuses_output_that_is_referenced_as_an_image() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let p = root.join("project.json");
    let image = root.join("contact-sheet.jpg");
    ppm(&image, [1, 2, 3]);
    fs::write(&p,serde_json::to_vec(&json!({"schema_version":2,"episode_id":"test","cues":[],"scenes":[{"id":"img","at":"start","image":"contact-sheet.jpg"}]})).unwrap()).unwrap();
    let original = fs::read(&image).unwrap();
    let result = call(&[
        "contact-sheet",
        p.to_str().unwrap(),
        "--output-dir",
        root.to_str().unwrap(),
        "--apply",
    ])
    .unwrap_err();
    assert_eq!(result["code"], "output_conflict");
    assert_eq!(fs::read(&image).unwrap(), original);
}
