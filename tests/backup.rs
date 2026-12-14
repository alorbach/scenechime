use scenechime::backup;
use std::{fs, path::Path};

#[test]
fn write_is_idempotent_and_restore_preserves_current_version() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("output.json");
    let first = backup::write(&target, b"first", false).unwrap();
    assert_eq!(first["changed"], true);
    assert!(first["backup"].is_null());
    let retry = backup::write(&target, b"first", false).unwrap();
    assert_eq!(retry["changed"], false);
    let preview = backup::write(&target, b"second", true).unwrap();
    assert_eq!(preview["changed"], true);
    assert_eq!(fs::read(&target).unwrap(), b"first");
    let second = backup::write(&target, b"second", false).unwrap();
    let old = Path::new(second["backup"].as_str().unwrap());
    assert_eq!(fs::read(old).unwrap(), b"first");
    let target_arg = target.to_str().unwrap().to_string();
    let old_arg = old.to_str().unwrap().to_string();
    let listed = backup::run(&["list".into(), target_arg.clone()]).unwrap();
    assert_eq!(listed["backups"].as_array().unwrap().len(), 1);
    let preview = backup::run(&["restore".into(), target_arg.clone(), old_arg.clone()]).unwrap();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(fs::read(&target).unwrap(), b"second");
    let explicit = backup::run(&[
        "restore".into(),
        target_arg.clone(),
        old_arg.clone(),
        "--dry-run".into(),
    ])
    .unwrap();
    assert_eq!(explicit["dry_run"], true);
    assert_eq!(fs::read(&target).unwrap(), b"second");
    let restored = backup::run(&["restore".into(), target_arg, old_arg, "--apply".into()]).unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"first");
    assert_eq!(
        fs::read(restored["backup"].as_str().unwrap()).unwrap(),
        b"second"
    );
    assert_eq!(fs::read(old).unwrap(), b"first");
}

#[test]
fn refuses_nested_and_environment_secret_names() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("output.json");
    for data in [
        r#"{"safe":1,"service":{"api_key":"dummy"}}"#,
        "export API_KEY=dummy",
        "OPENAI_API_KEY=dummy",
        "GITHUB_TOKEN=dummy",
        r#"{"services":[{"access_token":"dummy"}]}"#,
    ] {
        assert_eq!(
            backup::write(&target, data.as_bytes(), false).unwrap_err()["code"],
            "secret_refused",
            "input: {data}"
        );
    }
    assert!(!target.exists());
    assert!(
        backup::write(
            &target,
            br#"{"monkey":"safe","tokenization":"fine"}"#,
            false
        )
        .is_ok()
    );
}

#[test]
fn create_or_same_never_overwrites_different_content() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("generated.json");
    assert_eq!(
        backup::create_or_same(&target, b"first", true).unwrap()["changed"],
        true
    );
    assert!(!target.exists());
    backup::create_or_same(&target, b"first", false).unwrap();
    assert_eq!(
        backup::create_or_same(&target, b"first", false).unwrap()["changed"],
        false
    );
    assert_eq!(
        backup::create_or_same(&target, b"other", false).unwrap_err()["code"],
        "target_exists"
    );
    assert_eq!(fs::read(target).unwrap(), b"first");
}

#[test]
fn streaming_mp4_write_is_idempotent_and_preserves_backup() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("video.mp4");
    let prepared = dir.path().join("prepared.tmp");
    let first = b"\x00\x00\x00\x0cftypisomfirst";
    let second = b"\x00\x00\x00\x0cftypisomsecond";
    fs::write(&prepared, first).unwrap();
    assert_eq!(
        backup::write_from_file(&target, &prepared).unwrap()["changed"],
        true
    );
    assert_eq!(
        backup::write_from_file(&target, &prepared).unwrap()["changed"],
        false
    );
    fs::write(&prepared, second).unwrap();
    let result = backup::write_from_file(&target, &prepared).unwrap();
    assert_eq!(fs::read(result["backup"].as_str().unwrap()).unwrap(), first);
    assert_eq!(fs::read(&target).unwrap(), second);
    fs::write(&prepared, b"not an mp4").unwrap();
    assert_eq!(
        backup::write_from_file(&target, &prepared).unwrap_err()["code"],
        "file_invalid"
    );
    assert_eq!(fs::read(&target).unwrap(), second);
    assert!(backup::write_from_file(&dir.path().join("output.txt"), &prepared).is_err());
}

#[test]
fn refuses_dummy_secrets_and_unrelated_restore_sources() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("output.json");
    let secret = dir.path().join(".env");
    assert_eq!(
        backup::write(&secret, b"hello", false).unwrap_err()["code"],
        "secret_refused"
    );
    assert_eq!(
        backup::write(&target, b"api_key = dummy_example", false).unwrap_err()["code"],
        "secret_refused"
    );
    assert!(!target.exists());
    fs::write(&target, b"password: dummy_example").unwrap();
    assert_eq!(
        backup::write(&target, b"safe", false).unwrap_err()["code"],
        "secret_refused"
    );
    assert_eq!(fs::read(&target).unwrap(), b"password: dummy_example");
    let unrelated = dir.path().join("unrelated.bak");
    fs::write(&unrelated, b"other").unwrap();
    assert_eq!(
        backup::run(&[
            "restore".into(),
            target.to_str().unwrap().into(),
            unrelated.to_str().unwrap().into()
        ])
        .unwrap_err()["code"],
        "backup_invalid"
    );
}

#[test]
fn existing_symlink_is_never_overwritten() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original");
        let link = dir.path().join("generated");
        fs::write(&original, b"original").unwrap();
        symlink(&original, &link).unwrap();
        assert_eq!(
            backup::write(&link, b"replacement", false).unwrap_err()["code"],
            "file_invalid"
        );
        assert_eq!(fs::read(&original).unwrap(), b"original");
    }
}
