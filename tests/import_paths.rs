use scenechime::{import, load_project, replacement::plan_replacement, timeline};
use std::{fs, path::Path};

fn call(parts: &[&str]) -> Result<serde_json::Value, serde_json::Value> {
    import::run(&parts.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

fn fixture(root: &Path) {
    for (name, data) in [
        ("recordings/manifest.json", r#"{"chapter":17,"events":[]}"#),
        ("mix/mix_meta.json", r#"{"line_starts":{}}"#),
        (
            "video/scenes.json",
            r#"{"scenes":[{"at":"start","image":"a.png"}]}"#,
        ),
        ("video/bildauftrag.md", "Keep the original image brief."),
        ("media/images/a.png", "sample image"),
        (
            "captions/text.srt",
            "1\n00:00:00,000 --> 00:00:01,000\nCaption\n",
        ),
    ] {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
}

#[test]
fn imports_distributed_metadata_and_media_without_copies() {
    let temp = tempfile::tempdir().unwrap();
    fixture(temp.path());
    let paths = [
        "recordings/manifest.json",
        "mix/mix_meta.json",
        "video/scenes.json",
        "captions/text.srt",
        "media",
        "episode.json",
    ]
    .map(|name| temp.path().join(name));
    let [manifest, mix, scenes, srt, assets, output] =
        paths.each_ref().map(|p| p.to_str().unwrap());
    let args = [
        "import-legacy",
        "--manifest",
        manifest,
        "--mix-meta",
        mix,
        "--scenes",
        scenes,
        "--srt",
        srt,
        "--assets-root",
        assets,
        "--episode-id",
        "custom-17",
        "--output",
        output,
        "--apply",
    ];
    let imported = call(&args).unwrap();
    assert_eq!(imported["episode_id"], "custom-17");
    let project = load_project(&paths[5]).unwrap();
    assert_eq!(
        project.scenes[0].image.as_deref(),
        Some("media/images/a.png")
    );
    assert!(
        project
            .cues
            .iter()
            .any(|cue| cue.text.as_deref() == Some("Caption"))
    );
    assert_eq!(
        project.metadata.unwrap().image_brief_markdown.as_deref(),
        Some("Keep the original image brief.")
    );
    assert_eq!(call(&args).unwrap()["output"]["changed"], false);
}

#[test]
fn legacy_scene_leads_clamp_to_zero_and_follow_cue_shifts() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fixture(root);
    fs::write(
        root.join("recordings/manifest.json"),
        r#"{"events":[{"type":"line","id":"001","role":"A","text":"One"},{"type":"line","id":"002","role":"A","text":"Two","pause_after":0.1}]}"#,
    )
    .unwrap();
    fs::write(
        root.join("mix/mix_meta.json"),
        r#"{"line_starts":{"001":0.15,"002":2.5},"song_slot":[0.3,1.3],"result":{"ohne":{"dur":3.0}}}"#,
    )
    .unwrap();
    fs::write(
        root.join("video/scenes.json"),
        r#"{"scenes":[{"at":"start"},{"at":"line:001"},{"at":"song"},{"at":"song+1.25"},{"at":"t:1.75"},{"at":"line:002"}]}"#,
    )
    .unwrap();
    call(&["import-legacy", root.to_str().unwrap(), "--apply"]).unwrap();
    let project = load_project(&root.join("episode.yaml")).unwrap();
    let resolved = timeline::resolve(&project).unwrap();
    let times: Vec<_> = resolved.scenes.iter().map(|scene| scene.start_ms).collect();
    assert_eq!(times, [0, 0, 0, 950, 1750, 2150]);
    let replacement = plan_replacement(&project, "song", 2000).unwrap();
    assert!(
        replacement
            .shifted
            .iter()
            .any(|item| item.id == "legacy.scene.005" && item.delta_ms == 1000)
    );
    assert!(
        !replacement
            .shifted
            .iter()
            .any(|item| matches!(item.id.as_str(), "legacy.scene.003" | "legacy.scene.004"))
    );
}

#[cfg(unix)]
#[test]
fn symlinked_manifest_is_reported_in_both_modes() {
    let temp = tempfile::tempdir().unwrap();
    fixture(temp.path());
    let source = temp.path();
    let staged = source.join("staged");
    fs::create_dir(&staged).unwrap();
    let manifest = staged.join("manifest.json");
    std::os::unix::fs::symlink(source.join("recordings/manifest.json"), &manifest).unwrap();
    assert_eq!(
        call(&["import-legacy", staged.to_str().unwrap()]).unwrap_err()["code"],
        "import_symlink_rejected"
    );
    assert_eq!(
        call(&[
            "import-legacy",
            "--manifest",
            manifest.to_str().unwrap(),
            "--mix-meta",
            source.join("mix/mix_meta.json").to_str().unwrap(),
            "--scenes",
            source.join("video/scenes.json").to_str().unwrap(),
        ])
        .unwrap_err()["code"],
        "import_symlink_rejected"
    );
}

#[cfg(unix)]
#[test]
fn import_rejects_linked_recording_on_absolute_and_discovered_paths() {
    let temp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    fixture(&root);
    let recorded = root.join("recordings/source.wav");
    let linked = root.join("recordings/linked.wav");
    fs::write(&recorded, b"recording").unwrap();
    std::os::unix::fs::symlink(&recorded, &linked).unwrap();
    fs::write(
        root.join("mix/mix_meta.json"),
        r#"{"line_starts":{"001":0.0},"result":{"ohne":{"dur":1.0}}}"#,
    )
    .unwrap();
    let old = root.join("old-location/linked.wav");
    for path in [&linked, &old] {
        fs::write(
            root.join("recordings/manifest.json"),
            serde_json::json!({
                "events": [{"type":"line","id":"001","role":"A","text":"One","file":path}]
            })
            .to_string(),
        )
        .unwrap();
        let error = call(&["import-legacy", root.to_str().unwrap()]).unwrap_err();
        assert_eq!(error["code"], "import_symlink_rejected");
        assert!(error["message"].as_str().unwrap().contains("linked.wav"));
    }
}

#[cfg(unix)]
#[test]
fn relative_scene_image_symlink_does_not_fall_back_to_another_image() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fixture(root);
    let images = root.join("video/images");
    fs::create_dir(&images).unwrap();
    std::os::unix::fs::symlink(root.join("media/images/a.png"), images.join("a.png")).unwrap();
    let error = call(&["import-legacy", root.to_str().unwrap()]).unwrap_err();
    assert_eq!(error["code"], "import_symlink_rejected");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("video/images/a.png")
    );
}
