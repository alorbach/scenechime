use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
};

fn invoke(root: &Path, args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_scenechime"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(output.status.success(), "{result}");
    result
}

fn write_json(root: &Path, name: &str, value: &Value) {
    fs::write(root.join(name), serde_json::to_vec(value).unwrap()).unwrap();
}

fn wave(path: &Path) {
    wave_with_frames(path, 8000);
}

fn wave_with_frames(path: &Path, frames: u32) {
    let bytes = frames * 2;
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&(bytes + 36).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&8000_u32.to_le_bytes());
    wav.extend_from_slice(&16000_u32.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&bytes.to_le_bytes());
    for i in 0..frames {
        let v = ((i as f64 * 2.0 * std::f64::consts::PI * 330.0 / 8000.0).sin() * 4000.0) as i16;
        wav.extend(v.to_le_bytes());
    }
    fs::write(path, wav).unwrap();
}

fn fixture() -> Value {
    json!({"schema_version":2,"episode_id":"qa-fixture","cues":[
        {"id":"voice.001","line_id":"001","kind":"speech","speaker":"Ada","text":"Sie hat 21 Sterne!",
         "start":{"type":"absolute","at_ms":0},"duration_ms":1000,"asset":"take.wav"},
        {"id":"voice.002","line_id":"002","kind":"speech","speaker":"Ada","text":"Geh jetzt heim.",
         "start":{"type":"cue_end","cue":"voice.001"},"duration_ms":1000,"asset":"take.wav"}
    ]})
}

#[test]
#[ignore = "requires FFmpeg"]
fn lines_filter_accepts_imported_bare_ids_and_preserves_exact_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut project = fixture();
    project["cues"][0]["id"] = json!("line:001");
    project["cues"][0]["line_id"] = json!("line:001");
    project["cues"][1]["id"] = json!("line:002");
    project["cues"][1]["line_id"] = json!("line:002");
    project["cues"][1]["start"]["cue"] = json!("line:001");
    write_json(root, "episode.json", &project);
    let one = invoke(root, &["qa", "episode.json", "--dry-run", "--lines", "001"]);
    assert_eq!(one["speech_cues"], 1);
    let both = invoke(
        root,
        &[
            "qa",
            "episode.json",
            "--dry-run",
            "--lines",
            "001, line:002",
        ],
    );
    assert_eq!(both["speech_cues"], 2);
    let missing = Command::new(env!("CARGO_BIN_EXE_scenechime"))
        .current_dir(root)
        .args(["qa", "episode.json", "--dry-run", "--lines", "003"])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&missing.stdout).unwrap()["error"]["code"],
        "qa_lines_missing"
    );

    project["cues"][1]["id"] = json!("001");
    project["cues"][1]["line_id"] = json!("002");
    write_json(root, "episode.json", &project);
    write_json(root, "heard.json", &json!({"001":"Geh jetzt heim."}));
    wave(&root.join("take.wav"));
    let exact = invoke(
        root,
        &[
            "qa",
            "episode.json",
            "--transcripts",
            "heard.json",
            "--lines",
            "001",
            "--details",
        ],
    );
    assert_eq!(exact["lines"].as_array().unwrap().len(), 1);
    assert_eq!(exact["lines"][0]["cue_id"], "001");
}

#[test]
#[ignore = "requires FFmpeg"]
fn legacy_keys_numbers_and_non_latin_artifacts_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    wave(&root.join("take.wav"));
    let mut project = fixture();
    project["cues"][0]["id"] = json!("line:001");
    project["cues"][0]["line_id"] = json!("line:001");
    project["cues"][0]["text"] = json!("Viermal. Eins. Zwei.");
    project["cues"][1]["id"] = json!("line:002");
    project["cues"][1]["line_id"] = json!("line:002");
    project["cues"][1]["start"]["cue"] = json!("line:001");
    write_json(root, "episode.json", &project);
    write_json(
        root,
        "heard.json",
        &json!({"001":"4-mal, 1, 2", "002":"これは異なる"}),
    );
    let result = invoke(
        root,
        &[
            "qa",
            "episode.json",
            "--transcripts",
            "heard.json",
            "--details",
        ],
    );
    assert_eq!(result["lines"][0]["state"], "ok");
    let foreign = &result["lines"][1];
    assert_eq!(foreign["state"], "fail");
    assert_eq!(foreign["retake_suggested"], false);
    assert_eq!(result["passed"], false);
    assert!(
        foreign["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["code"] == "non_latin_transcript")
    );
    write_json(
        root,
        "heard.json",
        &json!({"001":"wrong", "line:001":"4 mal, 1, 2", "002":"Geh jetzt heim"}),
    );
    let result = invoke(
        root,
        &[
            "qa",
            "episode.json",
            "--transcripts",
            "heard.json",
            "--details",
        ],
    );
    assert_eq!(result["lines"][0]["state"], "ok");
}

#[test]
#[ignore = "requires FFmpeg"]
fn incorrect_transcript_is_flagged_and_exception_suppresses_it() {
    assert!(
        Command::new("ffmpeg")
            .arg("-version")
            .stdout(Stdio::null())
            .status()
            .unwrap()
            .success()
    );
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    wave(&root.join("take.wav"));
    let mut project = fixture();
    write_json(root, "episode.json", &project);
    write_json(
        root,
        "heard.json",
        &json!({"lines":{"001":"Sie hat einundzwanzig Sterne.", "002":"Bleib lieber hier."}}),
    );
    let args = [
        "qa",
        "episode.json",
        "--transcripts",
        "heard.json",
        "--details",
    ];
    let result = invoke(root, &args);
    assert_eq!(result["lines"][0]["word_error_rate"], 0.0);
    assert_eq!(result["lines"][0]["state"], "ok");
    assert_eq!(result["lines"][1]["state"], "fail");
    assert!(
        result["lines"][1]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["code"] == "transcript_mismatch")
    );
    assert_eq!(result["passed"], false);
    project["exceptions"] =
        json!([{"line_id":"002","reason":"Intentional wording","approved_by":"Director"}]);
    write_json(root, "episode.json", &project);
    let result = invoke(
        root,
        &[
            "qa",
            "episode.json",
            "--transcripts",
            "heard.json",
            "--details",
            "--apply",
        ],
    );
    assert_eq!(result["passed"], true);
    assert_eq!(result["lines"][1]["state"], "ok");
    assert_eq!(result["lines"][1]["findings"], json!([]));
    assert!(root.join("qa-fixture-qa-report.json").is_file());
}

#[test]
fn align_previews_and_writes_unique_word_marks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut project = fixture();
    project["cues"][0]["text"] = json!("Lauf lauf!");
    write_json(root, "episode.json", &project);
    write_json(
        root,
        "words.json",
        &json!({"words":[
            {"word":"Lauf","start":0.1,"end":0.2},{"word":"lauf!","start":0.42,"end":0.57}
        ]}),
    );
    let preview = invoke(
        root,
        &["align", "episode.json", "001", "--words", "words.json"],
    );
    assert_eq!(preview["word_marks_ms"], json!({"lauf":100,"lauf.2":420}));
    assert_eq!(preview["matched_fraction"], 1.0);
    assert_eq!(
        fs::read(root.join("episode.json")).unwrap(),
        serde_json::to_vec(&project).unwrap()
    );
    let result = invoke(
        root,
        &[
            "align",
            "episode.json",
            "001",
            "--words",
            "words.json",
            "--apply",
        ],
    );
    assert_eq!(result["write"]["changed"], true);
    let updated: Value =
        serde_json::from_slice(&fs::read(root.join("episode.json")).unwrap()).unwrap();
    assert_eq!(
        updated["cues"][0]["word_marks_ms"],
        preview["word_marks_ms"]
    );
}

#[test]
#[ignore = "requires FFmpeg"]
fn aliases_and_compounds_leave_raw_word_differences_visible() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    wave(&root.join("take.wav"));
    let mut project = fixture();
    project["cues"][0]["text"] = json!("Lilly liest das Kinderbuch.");
    project["cues"][1]["text"] = json!("Lilly sammelt viele kleine leuchtende Sterne.");
    write_json(root, "episode.json", &project);
    write_json(
        root,
        "heard.json",
        &json!({"lines":{
            "001":"Lili liest das Kinder Buch.",
            "002":"Lili sammelt kleine leuchtende Sterne."
        }}),
    );
    write_json(root, "aliases.json", &json!({"lili":"lilly"}));
    let args = [
        "qa",
        "episode.json",
        "--transcripts",
        "heard.json",
        "--aliases",
        "aliases.json",
        "--min-similarity",
        "0.75",
        "--details",
    ];
    let result = invoke(root, &args);
    let compound = &result["lines"][0];
    assert_eq!(compound["character_similarity"], 1.0);
    assert_eq!(compound["similarity"], 1.0);
    assert_eq!(compound["alias_replacements"], 1);
    assert!(
        compound["word_error_rate"].as_f64().unwrap()
            > compound["normalized_word_error_rate"].as_f64().unwrap()
    );
    assert_eq!(compound["state"], "ok");
    let missing = &result["lines"][1];
    assert_eq!(missing["state"], "warn");
    assert!(
        missing["missing_words"]
            .as_array()
            .unwrap()
            .contains(&json!("viele"))
    );
    assert_eq!(missing["findings"][0]["code"], "transcript_variation");
}

#[test]
#[ignore = "requires FFmpeg"]
fn second_opinions_are_preserved_even_if_they_also_fail() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    wave(&root.join("take.wav"));
    write_json(root, "episode.json", &fixture());
    write_json(
        root,
        "first.json",
        &json!({"lines":{"001":"falsch","002":"falsch"}}),
    );
    write_json(
        root,
        "second.json",
        &json!({"lines":{"001":"Sie hat 21 Sterne!","002":"anders"}}),
    );
    let args = [
        "qa",
        "episode.json",
        "--transcripts",
        "first.json",
        "--second-transcripts",
        "second.json",
        "--details",
        "--apply",
    ];
    let result = invoke(root, &args);
    assert_eq!(
        result["lines"][0]["second_hypothesis"],
        "Sie hat 21 Sterne!"
    );
    assert_eq!(result["lines"][0]["second_similarity"], 1.0);
    assert_eq!(result["lines"][0]["state"], "warn");
    assert_eq!(result["lines"][1]["second_hypothesis"], "anders");
    assert_eq!(result["lines"][1]["state"], "fail");
    assert!(result["lines"][1]["second_similarity"].as_f64().unwrap() < 0.9);
    let saved: Value =
        serde_json::from_slice(&fs::read(root.join("qa-fixture-qa-report.json")).unwrap()).unwrap();
    assert_eq!(
        saved["lines"][0]["second_hypothesis"],
        result["lines"][0]["second_hypothesis"]
    );
    assert_eq!(
        saved["lines"][1]["second_similarity"],
        result["lines"][1]["second_similarity"]
    );
}

#[test]
#[ignore = "requires FFmpeg"]
fn german_spelling_variants_are_conservative() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    wave(&root.join("take.wav"));
    let mut project = fixture();
    project["cues"][0]["text"] = json!("Daß Nummer 4 wär's wunderschön.");
    project["cues"][1]["text"] = json!("Maße");
    write_json(root, "episode.json", &project);
    write_json(
        root,
        "heard.json",
        &json!({"lines":{"001":"Dass Nr. 4 wäre es wunder-schön.","002":"Masse"}}),
    );
    let result = invoke(
        root,
        &[
            "qa",
            "episode.json",
            "--transcripts",
            "heard.json",
            "--details",
        ],
    );
    assert_eq!(result["lines"][0]["state"], "ok");
    assert_ne!(result["lines"][1]["similarity"], 1.0);
}

#[test]
#[ignore = "requires FFmpeg"]
fn short_lines_distinguish_minor_variation_artifacts_and_real_mismatches() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    wave(&root.join("short.wav"));
    wave_with_frames(&root.join("long.wav"), 24_000);

    // Both recognitions are supplied explicitly so this tests the decision logic
    // without depending on the local speech model or stochastic inference.
    let cases = [
        (
            "039",
            "seufzte er.",
            "SEUFZT'S DER",
            "SEUFZT'S DER",
            1000,
            "warn",
        ),
        (
            "041",
            "fragte Ronja.",
            "RONJA",
            "UNTERTITELUNG",
            1000,
            "warn",
        ),
        (
            "058",
            "Alvar hielt kurz inne.",
            "ALVAR HÜT, KURZINNE",
            "ALVAR HÜTH-KURZINNE",
            1000,
            "fail",
        ),
        (
            "067",
            "sagte Alvar.",
            "Sagt der ALVAR.",
            "Sagt der ALVAR.",
            1000,
            "warn",
        ),
        ("071", "rief Ronja.", "RIFRONJA", "RIF, RONJA", 1000, "warn"),
        (
            "unregistered_subject",
            "sagte Oma.",
            "sagt der Oma.",
            "sagt der Oma.",
            1000,
            "fail",
        ),
        (
            "unregistered_partial",
            "fragte jemand.",
            "jemand",
            "UNTERTITELUNG",
            1000,
            "fail",
        ),
        (
            "046",
            "gab Alvar zu.",
            "gab Alvar zu.",
            "gab Alvar zu.",
            1000,
            "ok",
        ),
        ("061", "Wieso?", "Wieso?", "Wieso?", 1000, "ok"),
        (
            "name",
            "sagte Alvar.",
            "sagte Ronja.",
            "sagte Ronja.",
            1000,
            "fail",
        ),
        (
            "negation",
            "geh jetzt heim.",
            "geh nicht heim.",
            "geh nicht heim.",
            1000,
            "fail",
        ),
        (
            "long",
            "seufzte er.",
            "SEUFZT'S DER",
            "SEUFZT'S DER",
            3000,
            "fail",
        ),
        (
            "literal",
            "Untertitelung",
            "Untertitelung",
            "Untertitelung",
            1000,
            "ok",
        ),
        (
            "contradiction",
            "geh jetzt heim.",
            "bleib lieber hier.",
            "UNTERTITELUNG",
            1000,
            "fail",
        ),
        (
            "artifact",
            "fragte Ronja.",
            "UNTERTITELUNG",
            "fragte Ronja.",
            1000,
            "warn",
        ),
        (
            "minor_then_conflict",
            "seufzte er.",
            "SEUFZT'S DER",
            "SÖWTZ.DE",
            1000,
            "warn",
        ),
        (
            "conflict_then_minor",
            "seufzte er.",
            "SÖWTZTE ER",
            "SEUFZT'S DER",
            1000,
            "warn",
        ),
        (
            "minor_then_close_conflict",
            "seufzte er.",
            "SEUFZT'S DER",
            "SÖWTZTE ER",
            1000,
            "warn",
        ),
        (
            "two_unreliable_passes",
            "seufzte er.",
            "und SEJA.",
            "SÖWTZ.DE",
            1000,
            "fail",
        ),
        (
            "two_unreliable_passes_reversed",
            "seufzte er.",
            "SÖWTZ.DE",
            "und SEJA.",
            1000,
            "fail",
        ),
        (
            "agreeing_wrong_text",
            "seufzte er.",
            "und SEJA.",
            "und SEJAH.",
            1000,
            "fail",
        ),
        (
            "conflict_with_wrong_cast_name",
            "rief Ronja.",
            "RIFRONJA",
            "ruf Alvar.",
            1000,
            "fail",
        ),
        (
            "conflict_with_wrong_unknown_name",
            "rief Ronja.",
            "rief Leon.",
            "RIFRONJA",
            1000,
            "fail",
        ),
        (
            "conflict_with_negation",
            "seufzte er.",
            "SEUFZT'S DER",
            "niemand",
            1000,
            "fail",
        ),
        (
            "conflict_with_digit",
            "rief Ronja.",
            "RIFRONJA",
            "12 Ronja.",
            1000,
            "fail",
        ),
        (
            "long_conflict",
            "seufzte er.",
            "SEUFZT'S DER",
            "SÖWTZTE ER",
            3000,
            "fail",
        ),
    ];
    let cues: Vec<Value> = cases
        .iter()
        .enumerate()
        .map(|(i, (id, expected, _, _, duration, _))| {
            json!({"id":id,"line_id":id,"kind":"speech","speaker":"Ada","text":expected,
            "start":{"type":"absolute","at_ms":i*5000},"duration_ms":duration,
            "asset":if *duration > 2000 { "long.wav" } else { "short.wav" }})
        })
        .collect();
    write_json(
        root,
        "episode.json",
        &json!({"schema_version":2,"episode_id":"short-qa","cues":cues,
        "cast":{
            "ALVAR":{"provider":"test","voice_id":"alvar"},
            "RONJA":{"provider":"test","voice_id":"ronja"}
        }}),
    );
    let mut first = serde_json::Map::new();
    let mut second = serde_json::Map::new();
    for (id, _, heard, alternate, _, _) in &cases {
        first.insert((*id).into(), json!(heard));
        second.insert((*id).into(), json!(alternate));
    }
    write_json(root, "first.json", &json!({"lines":first}));
    write_json(root, "second.json", &json!({"lines":second}));
    let result = invoke(
        root,
        &[
            "qa",
            "episode.json",
            "--transcripts",
            "first.json",
            "--second-transcripts",
            "second.json",
            "--details",
            "--apply",
        ],
    );
    let lines = result["lines"].as_array().unwrap();
    assert_eq!(lines.len(), cases.len());
    for (id, _, heard, alternate, _, state) in cases {
        let line = lines.iter().find(|line| line["cue_id"] == id).unwrap();
        assert_eq!(line["state"], state, "{id}: {line}");
        assert_eq!(line["hypothesis"], heard, "{id}");
        assert_eq!(line["second_hypothesis"], alternate, "{id}");
    }
    let assert_finding = |id, code, retake| {
        let line = lines.iter().find(|line| line["cue_id"] == id).unwrap();
        assert_eq!(line["retake_suggested"], retake, "{id}: {line}");
        assert!(
            line["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|finding| finding["code"] == code),
            "{id}: {line}"
        );
    };
    for id in [
        "minor_then_conflict",
        "conflict_then_minor",
        "minor_then_close_conflict",
    ] {
        assert_finding(id, "transcription_disagreement", false);
    }
    for id in ["two_unreliable_passes", "two_unreliable_passes_reversed"] {
        assert_finding(id, "transcription_unreliable", false);
    }
    for id in [
        "058",
        "agreeing_wrong_text",
        "conflict_with_wrong_cast_name",
        "conflict_with_wrong_unknown_name",
        "conflict_with_negation",
        "conflict_with_digit",
        "long_conflict",
    ] {
        assert_finding(id, "transcript_mismatch", true);
    }
    let partial = lines.iter().find(|line| line["cue_id"] == "041").unwrap();
    let findings = partial["findings"].as_array().unwrap();
    assert!(
        findings
            .iter()
            .any(|finding| finding["code"] == "incomplete_speech_tag"),
        "{partial}"
    );
    assert!(
        findings
            .iter()
            .any(|finding| finding["code"] == "transcription_artifact"),
        "{partial}"
    );
    let saved: Value =
        serde_json::from_slice(&fs::read(root.join("short-qa-qa-report.json")).unwrap()).unwrap();
    assert_eq!(saved["lines"], result["lines"]);
}

#[test]
#[ignore = "requires FFmpeg"]
fn unreliable_transcripts_leave_clean_evidence_available() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    wave(&root.join("take.wav"));
    let mut project = fixture();
    project["cues"][0]["text"] = json!("Ruf nach Ada.");
    project["cues"][1]["text"] = json!("Geh jetzt heim.");
    write_json(root, "episode.json", &project);
    write_json(
        root,
        "first.json",
        &json!({"001":"RON Jan, RON Jan, RON Jan, RON Jan", "002":"Bleib lieber hier."}),
    );
    write_json(
        root,
        "second.json",
        &json!({"001":"Ruf nach Ada. 한글.", "002":"Geh сейчас heim."}),
    );
    let args = [
        "qa",
        "episode.json",
        "--transcripts",
        "first.json",
        "--second-transcripts",
        "second.json",
        "--details",
    ];
    let result = invoke(root, &args);
    let first = &result["lines"][0];
    assert_eq!(first["state"], "warn", "{first}");
    for code in ["transcript_repetition", "non_latin_transcript"] {
        assert!(
            first["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|finding| finding["code"] == code),
            "{first}"
        );
    }
    let second = &result["lines"][1];
    assert_eq!(second["state"], "fail", "{second}");
    for code in ["transcript_mismatch", "non_latin_transcript"] {
        assert!(
            second["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|finding| finding["code"] == code),
            "{second}"
        );
    }
    let mut reversed = args;
    reversed.swap(3, 5);
    let result = invoke(root, &reversed);
    assert_eq!(result["lines"][0]["state"], "warn");
    assert_eq!(result["lines"][1]["state"], "fail");

    project["cues"][0]["text"] = json!("Takt eins, Takt eins, Takt eins, Takt eins.");
    write_json(root, "episode.json", &project);
    write_json(
        root,
        "first.json",
        &json!({"001":"Takt 1, Takt 1, Takt 1, Takt 1", "002":"Geh jetzt heim."}),
    );
    write_json(
        root,
        "second.json",
        &json!({"001":"Takt eins, Takt eins, Takt eins, Takt eins", "002":"Bleib hier."}),
    );
    let result = invoke(root, &args);
    assert_eq!(result["lines"][0]["state"], "ok");
    let second = &result["lines"][1];
    assert_eq!(second["state"], "warn", "{second}");
    assert!(
        second["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["code"] == "transcription_disagreement"),
        "{second}"
    );
}

#[test]
#[ignore = "requires FFmpeg"]
fn missing_or_unreliable_passes_keep_verification_pending() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    wave(&root.join("take.wav"));
    let mut project = fixture();
    write_json(root, "episode.json", &project);
    write_json(root, "first.json", &json!({"002":"Geh сейчас heim."}));
    write_json(
        root,
        "second.json",
        &json!({"001":"Sie hat 21 Sterne.", "002":"Geh сейчас heim."}),
    );
    let args = [
        "qa",
        "episode.json",
        "--transcripts",
        "first.json",
        "--second-transcripts",
        "second.json",
        "--details",
    ];
    let result = invoke(root, &args);
    let first = &result["lines"][0];
    assert!(first["hypothesis"].is_null());
    assert_eq!(first["state"], "warn", "{first}");
    assert_eq!(
        first["findings"],
        json!([{"code":"transcription_disagreement","severity":"warn"}])
    );
    let second = &result["lines"][1];
    assert_eq!(second["state"], "fail", "{second}");
    assert_eq!(second["retake_suggested"], false);
    assert_eq!(result["passed"], false);
    assert_eq!(
        second["findings"],
        json!([
            {"code":"non_latin_transcript","severity":"warn"},
            {"code":"transcription_unreliable","severity":"fail"}
        ])
    );

    project["cues"][0]["asset"] = json!("missing.wav");
    write_json(root, "episode.json", &project);
    let result = invoke(root, &args);
    let first = &result["lines"][0];
    assert_eq!(first["state"], "fail", "{first}");
    assert_eq!(first["retake_suggested"], true);
    assert_eq!(
        first["findings"],
        json!([
            {"code":"audio_missing","severity":"fail"},
            {"code":"transcription_disagreement","severity":"warn"}
        ])
    );
}

#[test]
fn verify_all_preview_requires_a_model() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_json(root, "episode.json", &fixture());
    let result = invoke(
        root,
        &[
            "qa",
            "episode.json",
            "--model",
            "local-model",
            "--verify-all",
            "--dry-run",
        ],
    );
    assert_eq!(result["verify_all"], true);
    let offline = Command::new(env!("CARGO_BIN_EXE_scenechime"))
        .current_dir(root)
        .args([
            "qa",
            "episode.json",
            "--transcripts",
            "heard.json",
            "--verify-all",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert!(!offline.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&offline.stdout).unwrap()["error"]["code"],
        "qa_verify_all_requires_model"
    );
}
