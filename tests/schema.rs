use scenechime::{
    model::{Project, migrate_v1_to_v2},
    replacement::plan_replacement,
    timeline::resolve,
};

#[test]
fn migration_preserves_timing_and_v2_roundtrips() {
    let source = include_str!("../examples/episode.yaml");
    let original: Project = serde_yaml_ng::from_str(source).unwrap();
    let migrated = migrate_v1_to_v2(&original).unwrap();
    let before = resolve(&original).unwrap();
    let after = resolve(&migrated).unwrap();
    assert_eq!(before.total_duration_ms, after.total_duration_ms);
    assert_eq!(before.audio_duration_ms, after.audio_duration_ms);
    assert_eq!(
        serde_json::to_value(&before.cues).unwrap(),
        serde_json::to_value(&after.cues).unwrap()
    );
    let encoded = serde_json::to_string(&migrated).unwrap();
    assert_eq!(
        serde_json::from_str::<Project>(&encoded)
            .unwrap()
            .schema_version,
        2
    );
    assert!(migrate_v1_to_v2(&migrated).is_err());
}

#[test]
fn scenes_resolve_again_after_song_changes_and_preserve_fields() {
    let source = r#"
schema_version: 2
episode_id: test
metadata: { title: Nacht, number: 17, series: Wichtel, title_card: { lines: [Hi, da], start_ms: 0, end_ms: 2000 }, title_song: theme, cover: cover.png }
cast:
  Ronja: { provider: elevenlabs, voice_id: voice, model: test, tags: [calm], child_voice: true, settings: { stability: 0.4 }, pronunciation: { manchmal: "Ab und zu" } }
loudness: { lufs: -16, true_peak: -1.5 }
variants: [mit-musik, ohne-musik]
render_profile: spotify
exceptions: [{ line_id: 'line:017', reason: approved, approved_by: Andre }]
cues:
  - { id: song.a, kind: song, start: { type: absolute, at_ms: 1000 }, duration_ms: 3000, placeholder: true }
  - { id: voice, kind: speech, line_id: 'line:017', start: { type: cue_end, cue: song.a }, duration_ms: 1000, speaker: Ronja, text: Hallo, direction: leise, gain_db: -2, fade_in_ms: 50, fade_out_ms: 50, loop: false, bus: voice, duck: { depth_db: 2.5, hold_ms: 1150 } }
scenes:
  - { id: opening, at: start, image: opening.png }
  - { id: songimage, at: song+2.5, image: song.png }
  - { id: closing, at: 'line:017', image: closing.png, characters: [Ronja], prompt: Wald }
"#;
    let project: Project = serde_yaml_ng::from_str(source).unwrap();
    let result = resolve(&project).unwrap();
    assert_eq!(
        result.scenes.iter().map(|s| s.start_ms).collect::<Vec<_>>(),
        vec![0, 3500, 4000]
    );
    let plan = plan_replacement(&project, "song.a", 5000).unwrap();
    assert!(
        plan.shifted
            .iter()
            .any(|cue| cue.id == "closing" && cue.delta_ms == 2000)
    );
    assert!(!plan.shifted.iter().any(|cue| cue.id == "songimage"));
    let value = serde_json::to_value(&project).unwrap();
    assert_eq!(value["exceptions"][0]["approved_by"], "Andre");
    assert_eq!(
        value["cast"]["Ronja"]["pronunciation"]["manchmal"],
        "Ab und zu"
    );
    let again: Project = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(again).unwrap(), value);
}

#[test]
fn scene_anchor_rejects_bad_offset_and_unknown_reference() {
    let mut project: Project = serde_json::from_str(r#"{"schema_version":2,"episode_id":"x","cues":[],"scenes":[{"id":"s","at":"song+0.0001"}]}"#).unwrap();
    assert_eq!(resolve(&project).unwrap_err().code, "invalid_scene_anchor");
    project.scenes[0].at = scenechime::model::SceneAnchor::Shorthand("line:999".into());
    assert_eq!(resolve(&project).unwrap_err().code, "missing_cue");
}

#[test]
fn line_ids_must_be_unambiguous() {
    let mut p: Project = serde_json::from_str(r#"{"schema_version":2,"episode_id":"e","cues":[{"id":"a","kind":"speech","line_id":"line:1","start":{"type":"absolute","at_ms":0},"duration_ms":0},{"id":"b","kind":"speech","line_id":"line:1","start":{"type":"absolute","at_ms":0},"duration_ms":0}]}"#).unwrap();
    assert_eq!(resolve(&p).unwrap_err().code, "duplicate_line_id");
    p.cues[1].line_id = Some(" ".into());
    assert_eq!(resolve(&p).unwrap_err().code, "empty_line_id");
    p.cues[1].line_id = Some("a".into());
    assert_eq!(resolve(&p).unwrap_err().code, "ambiguous_line_id");
    p.cues[1].line_id = Some("b".into());
    assert!(resolve(&p).is_ok());
}
