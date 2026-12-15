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

fn distributed_import(root: &Path) -> serde_json::Value {
    let paths = [
        "recordings/manifest.json",
        "mix/mix_meta.json",
        "video/scenes.json",
        "episode.json",
    ]
    .map(|name| root.join(name));
    let [manifest, mix, scenes, output] = paths.each_ref().map(|p| p.to_str().unwrap());
    call(&[
        "import-legacy",
        "--manifest",
        manifest,
        "--mix-meta",
        mix,
        "--scenes",
        scenes,
        "--assets-root",
        root.to_str().unwrap(),
        "--output",
        output,
        "--apply",
    ])
    .unwrap()
}

#[test]
fn original_assets_win_ties_with_copies_but_exact_paths_still_win() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fixture(root);
    for folder in [
        "scenechime-test/copy",
        "scenechime-test-older/copy",
        "sound",
    ] {
        fs::create_dir_all(root.join(folder)).unwrap();
        fs::write(root.join(folder).join("ping.wav"), b"sample sound").unwrap();
    }
    fs::write(
        root.join("mix/mix_meta.json"),
        r#"{"line_starts":{},"intro_slot":[0,1],"intro_song":"ping.wav","markers":[{"kind":"sfx","time":1,"end":2,"clip":"scenechime-test/copy/ping.wav"}]}"#,
    )
    .unwrap();
    let result = distributed_import(root);
    assert_eq!(result["unresolved_assets"], serde_json::json!({}));
    let project = load_project(&root.join("episode.json")).unwrap();
    assert_eq!(project.cues[0].asset.as_deref(), Some("sound/ping.wav"));
    assert_eq!(
        project.cues[1].asset.as_deref(),
        Some("scenechime-test/copy/ping.wav")
    );
}

#[test]
fn equally_ranked_audio_and_image_candidates_are_saved_as_ambiguities() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fixture(root);
    fs::create_dir_all(root.join("another")).unwrap();
    fs::write(root.join("another/a.png"), b"other image").unwrap();
    for folder in ["another", "media"] {
        fs::write(root.join(folder).join("ping.wav"), b"sample sound").unwrap();
    }
    fs::write(
        root.join("mix/mix_meta.json"),
        r#"{"line_starts":{},"intro_slot":[0,1],"intro_song":"ping.wav"}"#,
    )
    .unwrap();
    let result = distributed_import(root);
    let expected = serde_json::json!({
        "intro.song": ["another/ping.wav", "media/ping.wav"],
        "legacy.scene.000": ["another/a.png", "media/images/a.png"]
    });
    assert_eq!(result["unresolved_assets"], expected);
    let project = load_project(&root.join("episode.json")).unwrap();
    assert_eq!(project.cues[0].asset, None);
    assert_eq!(project.scenes[0].image, None);
    assert_eq!(
        serde_json::json!(project.metadata.unwrap().unresolved_assets),
        expected
    );
    let status = scenechime::status::inspect(&root.join("episode.json"), true).unwrap();
    assert_eq!(status["ready"], false);
    let missing = status["missing"].as_array().unwrap();
    assert_eq!(missing.len(), 2);
    for entry in missing {
        assert_eq!(entry["code"], "asset_ambiguous");
        assert_eq!(entry["candidates"], expected[entry["id"].as_str().unwrap()]);
    }
}

#[cfg(unix)]
#[test]
fn rejects_a_symlink_tied_with_a_regular_media_candidate() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fixture(root);
    fs::create_dir(root.join("another")).unwrap();
    std::os::unix::fs::symlink(root.join("media/images/a.png"), root.join("another/a.png"))
        .unwrap();
    let error = call(&["import-legacy", root.to_str().unwrap()]).unwrap_err();
    assert_eq!(error["code"], "import_symlink_rejected");
    assert!(error["message"].as_str().unwrap().contains("another/a.png"));
}
