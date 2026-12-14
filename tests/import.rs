use scenechime::{import, load_project, replacement::plan_replacement, timeline::resolve};
use serde_json::json;
use std::{fs, path::Path};
fn call(parts: &[&str]) -> Result<serde_json::Value, serde_json::Value> {
    import::run(&parts.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}
fn write(path: &Path, v: serde_json::Value) {
    fs::write(path, serde_json::to_string(&v).unwrap()).unwrap();
}
#[test]
fn script_preview_apply_and_safe_retry() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("script.md");
    let output = dir.path().join("episode.json");
    fs::write(&script, "# A\nALVA: Los!\n[SFX: Knall]\nBEN (leise): Ja.\n").unwrap();
    let s = script.to_str().unwrap();
    let o = output.to_str().unwrap();
    let before = call(&["import-skript", s, "--output", o]).unwrap();
    assert_eq!(before["output"]["dry_run"], true);
    assert!(!output.exists());
    call(&["import-skript", s, "--output", o, "--apply"]).unwrap();
    let project = load_project(&output).unwrap();
    assert_eq!(project.cues.len(), 3);
    assert_eq!(project.cues[2].id, "line:002");
    assert_eq!(project.cues[2].direction.as_deref(), Some("leise"));
    assert_eq!(
        call(&["import-skript", s, "--output", o, "--apply"]).unwrap()["output"]["changed"],
        false
    );
    fs::write(&script, "ALVA: Anders.\n").unwrap();
    assert_eq!(
        call(&["import-skript", s, "--output", o, "--apply"]).unwrap_err()["code"],
        "target_exists"
    );
    assert_eq!(load_project(&output).unwrap().cues.len(), 3);
}
#[test]
fn legacy_timing_scenes_and_missing_media_remain_visible() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("images")).unwrap();
    fs::write(root.join("images/a.png"), b"x").unwrap();
    write(
        &root.join("manifest.json"),
        json!({"chapter":1,"voices":{"ALVA":{"id":"v","settings":{"stability":0.4}}},"events":[{"type":"line","id":"001","role":"ALVA","text":"Hallo","file_mp3":"/old/one.mp3","pause_after":0.2},{"type":"line","id":"002","role":"ALVA","text":"Ende","file_mp3":"/old/two.mp3","pause_after":0.2}]}),
    );
    write(
        &root.join("mix_meta.json"),
        json!({"result":{"ohne":{"dur":12.0}},"line_starts":{"001":1.0,"002":9.0},"song_slot":[3.0,8.0],"day_song":"/old/song.wav","music":[{"file":"/old/bed.wav","start":0.0,"end":3.0}],"markers":[]}),
    );
    fs::write(root.join("bildauftrag.md"), "Rule: no text in pictures.").unwrap();
    write(
        &root.join("scenes.json"),
        json!({"title_card":{"line1":"A","line2":"B","start":0.0,"end":1.0},"scenes":[{"at":"line:002","image":"a.png"}]}),
    );
    let o = root.join("out.json");
    let s = root.to_str().unwrap();
    let p = o.to_str().unwrap();
    let preview = call(&["import-legacy", s, "--output", p]).unwrap();
    assert_eq!(preview["audio_duration_ms"], 12000);
    assert!(!o.exists());
    call(&["import-legacy", s, "--output", p, "--apply"]).unwrap();
    let project = load_project(&o).unwrap();
    assert!(
        project
            .metadata
            .as_ref()
            .unwrap()
            .image_brief_markdown
            .as_deref()
            .unwrap()
            .contains("no text in pictures")
    );
    let time = resolve(&project).unwrap();
    assert_eq!(time.scenes[0].start_ms, 9000);
    assert_eq!(project.scenes[0].image.as_deref(), Some("images/a.png"));
    assert_eq!(
        project
            .cues
            .iter()
            .find(|c| c.id == "song")
            .unwrap()
            .asset
            .as_deref(),
        Some("song.wav")
    );
    let replacement = plan_replacement(&project, "song", 7000).unwrap();
    assert!(
        replacement
            .shifted
            .iter()
            .any(|c| c.id == "legacy.scene.000" && c.delta_ms == 2000)
    );
    let findings = call(&["check", "roles", p]).unwrap();
    assert!(
        findings["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["code"] == "consecutive_same_speaker")
    );
}

#[test]
fn longer_title_song_imports_as_excerpt() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let data_len = 64000u32;
    let mut wav = Vec::new();
    wav.extend(b"RIFF");
    wav.extend((36 + data_len).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(8000u32.to_le_bytes());
    wav.extend(16000u32.to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(data_len.to_le_bytes());
    wav.resize(44 + data_len as usize, 0);
    fs::write(root.join("title.wav"), wav).unwrap();
    write(&root.join("manifest.json"), json!({"events":[]}));
    write(
        &root.join("mix_meta.json"),
        json!({"result":{"ohne":{"dur":2.0}},"line_starts":{},"intro_slot":[0.0,1.0],"markers":[{"time":0.0,"kind":"song","clip":"/legacy/title.wav","end":1.0}]}),
    );
    write(&root.join("scenes.json"), json!({"scenes":[]}));
    let output = root.join("out.json");
    call(&[
        "import-legacy",
        root.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
        "--apply",
    ])
    .unwrap();
    let p = load_project(&output).unwrap();
    let intro = p.cues.iter().find(|c| c.id == "intro.song").unwrap();
    assert_eq!(intro.duration_ms, 1000);
    assert_eq!(intro.purpose.as_deref(), Some("title_excerpt"));
    assert_eq!(intro.fade_out_ms, Some(1000));
    assert_eq!(
        p.cues
            .iter()
            .filter(|c| c.kind == scenechime::model::CueKind::Sfx)
            .count(),
        0
    );
}

#[test]
fn rejects_legacy_brief_containing_secrets() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    write(&root.join("manifest.json"), json!({"events":[]}));
    write(
        &root.join("mix_meta.json"),
        json!({"line_starts":{},"result":{"ohne":{"dur":0.0}}}),
    );
    write(&root.join("scenes.json"), json!({"scenes":[]}));
    fs::write(root.join("bildauftrag.md"), "api_key: dummy-secret\n").unwrap();
    let target = root.join("out.json");
    let result = call(&[
        "import-legacy",
        root.to_str().unwrap(),
        "--output",
        target.to_str().unwrap(),
        "--apply",
    ])
    .unwrap_err();
    assert_eq!(result["code"], "secret_refused");
    assert!(!target.exists());
}

#[test]
fn ignores_generated_briefs_and_selects_original_episode_subtitle() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let video = root.join("video/folge-01");
    fs::create_dir_all(&video).unwrap();
    fs::create_dir_all(root.join("scenechime-brief")).unwrap();
    write(
        &root.join("scenechime-brief/scenes.json"),
        json!({"generator":"scenechime","scenes":[]}),
    );
    write(
        &root.join("manifest.json"),
        json!({"chapter":1,"events":[]}),
    );
    write(
        &root.join("mix_meta.json"),
        json!({"line_starts":{},"result":{"ohne":{"dur":2.0}}}),
    );
    write(&video.join("scenes.json"), json!({"scenes":[]}));
    fs::write(video.join("bildauftrag.md"), "Original source brief").unwrap();
    fs::create_dir_all(root.join("checked-brief")).unwrap();
    fs::write(root.join("checked-brief/bildauftrag.md"), "Generated brief").unwrap();
    write(
        &root.join("checked-brief/scenes.json"),
        json!({"generator":"scenechime","scenes":[]}),
    );
    fs::write(
        video.join("folge-01.srt"),
        "1\n00:00:00,000 --> 00:00:01,000\nOriginal\n",
    )
    .unwrap();
    fs::write(
        video.join("render.srt"),
        "1\n00:00:00,000 --> 00:00:01,000\nGenerated\n",
    )
    .unwrap();
    let output = root.join("out.json");
    let r = root.to_str().unwrap();
    let o = output.to_str().unwrap();
    call(&["import-legacy", r, "--output", o, "--apply"]).unwrap();
    let parsed = load_project(&output).unwrap();
    assert_eq!(
        parsed
            .metadata
            .as_ref()
            .unwrap()
            .image_brief_markdown
            .as_deref(),
        Some("Original source brief")
    );
    let captions: Vec<_> = parsed
        .cues
        .iter()
        .filter(|c| c.kind == scenechime::model::CueKind::Subtitle)
        .collect();
    assert_eq!(captions.len(), 1);
    assert_eq!(captions[0].text.as_deref(), Some("Original"));
    assert_eq!(
        call(&["import-legacy", r, "--output", o, "--apply"]).unwrap()["output"]["changed"],
        false
    );
}
