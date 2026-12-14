use std::{fs, process::Command};

#[test]
fn migration_is_previewable_and_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("episode.yaml");
    let input = include_bytes!("../examples/episode.yaml");
    fs::write(&path, input).unwrap();
    let run = |flag: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_scenechime"))
            .arg("migrate")
            .arg(&path)
            .arg(flag)
            .output()
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(output.status.success(), "{json}");
        json
    };
    run("--dry-run");
    assert_eq!(fs::read(&path).unwrap(), input);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    let result = run("--apply");
    assert_eq!(scenechime::load_project(&path).unwrap().schema_version, 2);
    assert_eq!(fs::read(result["backup"].as_str().unwrap()).unwrap(), input);
    assert_eq!(run("--apply")["changed"], false);
}
