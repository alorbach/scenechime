//! Read-only, compact input readiness for an episode.

use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use crate::{
    load_project,
    model::{Cue, CueKind},
    probe, timeline,
};

const ISSUE_LIMIT: usize = 5;

struct Issue {
    id: String,
    kind: CueKind,
    code: &'static str,
    action: &'static str,
    durations: Option<(u64, u64)>,
    candidates: Vec<String>,
}

impl Issue {
    fn new(cue: &Cue, code: &'static str, action: &'static str) -> Self {
        Self {
            id: cue.id.clone(),
            kind: cue.kind,
            code,
            action,
            durations: None,
            candidates: Vec::new(),
        }
    }

    fn value(&self, details: bool) -> Value {
        let mut value = json!({"id": self.id, "code": self.code});
        if details {
            value["kind"] = json!(self.kind);
        }
        if let Some((measured, declared)) = self.durations {
            value["measured_ms"] = json!(measured);
            value["declared_ms"] = json!(declared);
        }
        if details && !self.candidates.is_empty() {
            value["candidates"] = json!(self.candidates);
        }
        value
    }
}

fn present(value: &Option<String>) -> bool {
    value.as_ref().is_some_and(|s| !s.trim().is_empty())
}

// Refuse network and device paths before asking the OS to inspect them. The
// ordinary extended-length form for a local Windows drive remains supported.
fn is_network_or_device_path(path: &Path) -> bool {
    let path = path.to_string_lossy().replace('/', "\\");
    if !path.starts_with("\\\\") {
        return false;
    }
    if let Some(rest) = path.strip_prefix("\\\\?\\") {
        let bytes = rest.as_bytes();
        return !(bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\');
    }
    true
}

fn provide_action(kind: CueKind) -> &'static str {
    match kind {
        CueKind::Image => "provide_image",
        CueKind::Subtitle => "add_text",
        CueKind::Pause => "fix_asset",
        _ => "provide_audio",
    }
}

enum Readiness {
    Done,
    Missing(Issue),
    Error(Issue),
}

fn check(
    cue: &Cue,
    directory: &Path,
    cache: &mut HashMap<PathBuf, Result<u64, &'static str>>,
    unresolved_assets: Option<&BTreeMap<String, Vec<String>>>,
) -> Readiness {
    if cue.placeholder {
        return Readiness::Missing(Issue::new(cue, "placeholder", provide_action(cue.kind)));
    }
    match cue.kind {
        CueKind::Pause => return Readiness::Done,
        CueKind::Subtitle => {
            return if present(&cue.text) {
                Readiness::Done
            } else {
                Readiness::Missing(Issue::new(cue, "missing_text", "add_text"))
            };
        }
        CueKind::Speech => {
            if !present(&cue.speaker) {
                return Readiness::Missing(Issue::new(cue, "missing_speaker", "assign_speaker"));
            }
            if !present(&cue.text) {
                return Readiness::Missing(Issue::new(cue, "missing_text", "add_text"));
            }
        }
        _ => {}
    }
    let Some(asset) = cue.asset.as_ref().filter(|s| !s.trim().is_empty()) else {
        if let Some(candidates) = unresolved_assets
            .and_then(|m| m.get(&cue.id))
            .filter(|v| !v.is_empty())
        {
            let mut issue = Issue::new(cue, "asset_ambiguous", "resolve_asset");
            issue.candidates = candidates.clone();
            return Readiness::Missing(issue);
        }
        return Readiness::Missing(Issue::new(cue, "missing_asset", provide_action(cue.kind)));
    };
    let path = directory.join(asset);
    if is_network_or_device_path(Path::new(asset)) || is_network_or_device_path(&path) {
        return Readiness::Error(Issue::new(cue, "invalid_asset", "fix_asset"));
    }
    let metadata = match fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Readiness::Missing(Issue::new(cue, "missing_file", provide_action(cue.kind)));
        }
        Err(_) => return Readiness::Error(Issue::new(cue, "invalid_asset", "fix_asset")),
    };
    if !metadata.is_file() || metadata.len() == 0 {
        return Readiness::Error(Issue::new(cue, "invalid_asset", "fix_asset"));
    }
    let mut byte = [0];
    if !matches!(
        File::open(&path).and_then(|mut file| file.read(&mut byte)),
        Ok(1)
    ) {
        return Readiness::Error(Issue::new(cue, "invalid_asset", "fix_asset"));
    }
    if cue.kind == CueKind::Image {
        return Readiness::Done;
    }
    let canonical = match fs::canonicalize(&path) {
        Ok(path) => path,
        Err(_) => return Readiness::Error(Issue::new(cue, "invalid_asset", "fix_asset")),
    };
    let duration = cache
        .entry(canonical.clone())
        .or_insert_with(|| probe::duration_ms(&canonical).map_err(|error| error.code));
    match *duration {
        Err(code) => Readiness::Error(Issue::new(
            cue,
            code,
            if code == "ffprobe_start_failed" {
                "install_ffprobe"
            } else {
                "fix_asset"
            },
        )),
        Ok(measured) if song_duration_mismatch(cue, measured) => {
            let mut issue = Issue::new(cue, "duration_mismatch", "replace_song");
            issue.durations = Some((measured, cue.duration_ms));
            Readiness::Error(issue)
        }
        Ok(_) => Readiness::Done,
    }
}

fn song_duration_mismatch(cue: &Cue, measured: u64) -> bool {
    cue.kind == CueKind::Song
        && measured != cue.duration_ms
        && !(cue.purpose.as_deref() == Some("title_excerpt") && measured > cue.duration_ms)
}

/// Inspect inputs without modifying the project or any asset.
pub fn inspect(path: &Path, details: bool) -> Result<Value, Value> {
    if is_network_or_device_path(path) {
        return Err(
            json!({"code":"invalid_project_path","message":"Project and series paths must be local."}),
        );
    }
    if path.is_dir() {
        return inspect_series(path, details);
    }
    let project = load_project(path).map_err(|error| {
        let mut value = json!(error);
        value["next"] = json!({"action": "fix_project"});
        value
    })?;
    timeline::resolve(&project).map_err(|error| {
        let mut value = json!(error);
        value["next"] = json!({"action": "fix_project"});
        value
    })?;
    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    let mut cache = HashMap::new();
    let mut done = Vec::new();
    let mut missing = Vec::new();
    let mut errors = Vec::new();
    let mut speech_done = 0usize;
    let mut speech_total = 0usize;
    let mut script_done = 0usize;
    let mut image_done = 0usize;
    let mut image_total = 0usize;
    let unresolved_assets = project.metadata.as_ref().map(|m| &m.unresolved_assets);
    for cue in &project.cues {
        let readiness = check(cue, directory, &mut cache, unresolved_assets);
        if cue.kind == CueKind::Speech {
            speech_total += 1;
            script_done += usize::from(present(&cue.speaker) && present(&cue.text));
            speech_done += usize::from(matches!(readiness, Readiness::Done));
        }
        if cue.kind == CueKind::Image {
            image_total += 1;
            image_done += usize::from(matches!(readiness, Readiness::Done));
        }
        match readiness {
            Readiness::Done => done.push(cue.id.clone()),
            Readiness::Missing(issue) => missing.push(issue),
            Readiness::Error(issue) => errors.push(issue),
        }
    }
    for scene in &project.scenes {
        let cue = Cue {
            id: scene.id.clone(),
            kind: CueKind::Image,
            asset: scene.image.clone(),
            ..Cue::default()
        };
        let readiness = check(&cue, directory, &mut cache, unresolved_assets);
        image_total += 1;
        image_done += usize::from(matches!(readiness, Readiness::Done));
        match readiness {
            Readiness::Done => done.push(scene.id.clone()),
            Readiness::Missing(issue) => missing.push(issue),
            Readiness::Error(issue) => errors.push(issue),
        }
    }
    let mix_stage = output_stage(path, &project, "mix");
    let video_stage = output_stage(path, &project, "video");
    let verification_stage = video_stage.1;
    let next = if let Some(issue) = errors.first().or_else(|| missing.first()) {
        json!({"action": issue.action, "cue_id": issue.id})
    } else if project.cues.is_empty() && project.scenes.is_empty() {
        json!({"action": "add_cues"})
    } else {
        json!({"action": "plan"})
    };
    let truncated = !details && (missing.len() > ISSUE_LIMIT || errors.len() > ISSUE_LIMIT);
    let limit = if details { usize::MAX } else { ISSUE_LIMIT };
    let mut result = json!({
        "ok": true,
        "episode_id": project.episode_id,
        "ready": (!project.cues.is_empty() || !project.scenes.is_empty()) && missing.is_empty() && errors.is_empty(),
        "counts": {"total": project.cues.len() + project.scenes.len(), "done": done.len(), "missing": missing.len(), "errors": errors.len()},
        "stages": {
            "script": stage(script_done, speech_total),
            "recording": stage(speech_done, speech_total),
            "images": stage(image_done, image_total),
            "qa": qa_stage(path, &project),
            "mix": mix_stage.0,
            "video": video_stage.0,
            "verification": verification_stage
        },
        "missing": missing.iter().take(limit).map(|i| i.value(details)).collect::<Vec<_>>(),
        "errors": errors.iter().take(limit).map(|i| i.value(details)).collect::<Vec<_>>(),
        "next": next,
        "truncated": truncated,
    });
    if details {
        result["done"] = json!(done);
    }
    Ok(result)
}

fn stage(done: usize, total: usize) -> Value {
    let state = if total == 0 || done == 0 {
        "missing"
    } else if done == total {
        "done"
    } else {
        "partial"
    };
    json!({"state":state,"done":done,"total":total})
}

fn inspect_series(directory: &Path, details: bool) -> Result<Value, Value> {
    let entries = fs::read_dir(directory)
        .map_err(|error| json!({"code":"series_read_failed","message":error.to_string()}))?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry
            .map_err(|error| json!({"code":"series_read_failed","message":error.to_string()}))?;
        let path = entry.path();
        if entry.file_type().map(|t| t.is_file()).unwrap_or(false)
            && path
                .extension()
                .and_then(|v| v.to_str())
                .is_some_and(|ext| {
                    matches!(ext.to_ascii_lowercase().as_str(), "yaml" | "yml" | "json")
                })
        {
            paths.push(path);
        }
    }
    paths.retain(|path| is_project_candidate(path));
    paths.sort();
    let episodes: Vec<_> = paths
        .iter()
        .map(|path| match inspect(path, details) {
            Ok(status) => json!({"path":path,"status":status}),
            Err(error) => json!({"path":path,"ok":false,"error":error}),
        })
        .collect();
    Ok(json!({"ok":true,"episodes":episodes,"count":paths.len()}))
}

// Reports do not yet contain content hashes. Modification times are a useful
// stale signal, but cannot prove output content corresponds to current inputs.
fn output_stage(path: &Path, project: &crate::model::Project, kind: &str) -> (Value, Value) {
    let unknown = || json!({"state":"unknown"});
    let id = &project.episode_id;
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return (unknown(), unknown());
    }
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let (report, media): (PathBuf, Vec<PathBuf>) = if kind == "mix" {
        (
            dir.join(format!("{id}-mix-report.json")),
            vec![
                dir.join(format!("{id}-mit-musik.mp3")),
                dir.join(format!("{id}-ohne-musik.mp3")),
            ],
        )
    } else {
        (
            dir.join(format!("{id}-spotify.report.json")),
            vec![dir.join(format!("{id}-spotify.mp4"))],
        )
    };
    let available = media
        .iter()
        .filter(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > 0))
        .count();
    let report_meta = fs::metadata(&report).ok().filter(|m| m.is_file());
    if report_meta.is_none() {
        return (
            json!({"state":if available == 0 {"missing"} else {"partial"}}),
            unknown(),
        );
    }
    let data: Value = match fs::read(&report)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    {
        Some(value) => value,
        None => return (json!({"state":"partial"}), unknown()),
    };
    if kind == "mix" && (data["episode_id"] != *id || !data["variants"].is_array()) {
        return (json!({"state":"partial"}), unknown());
    }
    if kind == "video"
        && data["verification"]
            .get("passed")
            .and_then(Value::as_bool)
            .is_none()
    {
        return (json!({"state":"partial"}), unknown());
    }
    let report_time = report_meta.and_then(|m| m.modified().ok());
    let mut inputs = vec![path.to_owned()];
    for asset in project
        .cues
        .iter()
        .filter_map(|c| c.asset.as_ref())
        .chain(project.scenes.iter().filter_map(|s| s.image.as_ref()))
    {
        if is_network_or_device_path(Path::new(asset)) {
            return (json!({"state":"stale","basis":"timestamps"}), unknown());
        }
        inputs.push(dir.join(asset));
    }
    if kind == "video" {
        inputs.push(dir.join(format!("{id}-mit-musik.mp3")));
    }
    let stale = match report_time {
        None => return (unknown(), unknown()),
        Some(time) => inputs.iter().any(|input| {
            fs::metadata(input)
                .and_then(|m| m.modified())
                .map_or(true, |modified| modified > time)
        }),
    };
    let state = if stale {
        "stale"
    } else if available < media.len() {
        "partial"
    } else {
        "done"
    };
    let result =
        json!({"state":state,"basis":"timestamps","available":available,"expected":media.len()});
    let verification = if kind == "video" {
        json!({"state": if stale { "stale" } else if available > 0 && data["verification"]["passed"] == true { "done" } else { "partial" }, "basis":"report"})
    } else {
        unknown()
    };
    (result, verification)
}

// QA reports can cover a subset of lines. Only report numeric summary data,
// never transcript text, and require every speech cue for complete status.
fn qa_stage(path: &Path, project: &crate::model::Project) -> Value {
    let id = &project.episode_id;
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return json!({"state":"unknown"});
    }
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let report = dir.join(format!("{id}-qa-report.json"));
    let meta = match fs::metadata(&report) {
        Ok(meta) if meta.is_file() => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return json!({"state":"missing"});
        }
        _ => return json!({"state":"partial"}),
    };
    let data: Value = match fs::read(&report)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    {
        Some(value) => value,
        None => return json!({"state":"partial"}),
    };
    let (Some(passed), Some(lines), Some(counts)) = (
        data["passed"].as_bool(),
        data["lines"].as_array(),
        data["counts"].as_object(),
    ) else {
        return json!({"state":"partial"});
    };
    if data["episode_id"] != *id {
        return json!({"state":"partial"});
    }
    let speech: Vec<&Cue> = project
        .cues
        .iter()
        .filter(|cue| cue.kind == CueKind::Speech)
        .collect();
    let mut seen = std::collections::HashSet::new();
    let mut ok = 0usize;
    let mut warn = 0usize;
    let mut fail = 0usize;
    for line in lines {
        let Some(cue_id) = line["cue_id"].as_str() else {
            return json!({"state":"partial"});
        };
        if !speech.iter().any(|cue| cue.id == cue_id) || !seen.insert(cue_id) {
            return json!({"state":"partial"});
        }
        match line["state"].as_str() {
            Some("ok") => ok += 1,
            Some("warn") => warn += 1,
            Some("fail") => fail += 1,
            _ => return json!({"state":"partial"}),
        }
    }
    if [
        ("total", lines.len()),
        ("ok", ok),
        ("warn", warn),
        ("fail", fail),
    ]
    .iter()
    .any(|(key, value)| counts.get(*key).and_then(Value::as_u64) != Some(*value as u64))
    {
        return json!({"state":"partial"});
    }
    let report_time = match meta.modified() {
        Ok(time) => time,
        Err(_) => return json!({"state":"unknown"}),
    };
    let project_stale = fs::metadata(path)
        .and_then(|meta| meta.modified())
        .map_or(true, |modified| modified > report_time);
    let audio_stale = speech.iter().any(|cue| match cue.asset.as_ref() {
        Some(asset) if !is_network_or_device_path(Path::new(asset)) => {
            fs::metadata(dir.join(asset))
                .and_then(|meta| meta.modified())
                .map_or(true, |modified| modified > report_time)
        }
        _ => true,
    });
    let stale = project_stale || audio_stale;
    let state = if stale {
        "stale"
    } else if !passed || fail > 0 || seen.len() != speech.len() || speech.is_empty() {
        "partial"
    } else {
        "done"
    };
    json!({"state":state,"basis":"timestamps","passed":passed,"counts":{"total":speech.len(),"checked":seen.len(),"ok":ok,"warn":warn,"fail":fail}})
}

fn is_project_candidate(path: &Path) -> bool {
    let Ok(source) = fs::read_to_string(path) else {
        return true;
    };
    match serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&source) {
        Ok(value) => value.as_mapping().is_some_and(|map| {
            ["schema_version", "episode_id", "cues"]
                .iter()
                .all(|key| map.contains_key(serde_yaml_ng::Value::String((*key).to_owned())))
        }),
        Err(_) => ["schema_version", "episode_id", "cues"]
            .iter()
            .all(|key| source.contains(key)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_title_excerpts_accept_longer_source_audio() {
        let cue = Cue {
            kind: CueKind::Song,
            duration_ms: 47_900,
            purpose: Some("title_excerpt".into()),
            ..Cue::default()
        };
        assert!(!song_duration_mismatch(&cue, 96_400));
        assert!(song_duration_mismatch(&cue, 40_000));
        let normal = Cue {
            purpose: None,
            ..cue
        };
        assert!(song_duration_mismatch(&normal, 96_400));
    }

    #[test]
    fn qa_stage_checks_coverage_pass_state_and_staleness_without_leaking_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("project.json");
        let audio = dir.path().join("line.wav");
        let report = dir.path().join("ep-qa-report.json");
        let source = json!({"schema_version":1,"episode_id":"ep","cues":[{"id":"line","kind":"speech","asset":"line.wav","speaker":"A","text":"Hello","start":{"type":"absolute","at_ms":0},"duration_ms":100}]}).to_string();
        fs::write(&path, &source).unwrap();
        fs::write(&audio, "audio").unwrap();
        let project: crate::model::Project = serde_json::from_str(&source).unwrap();
        assert_eq!(qa_stage(&path, &project)["state"], "missing");
        let full = json!({"episode_id":"ep","passed":true,"counts":{"total":1,"ok":1,"warn":0,"fail":0},"lines":[{"cue_id":"line","state":"ok","hypothesis":"PRIVATE TRANSCRIPT"}]});
        fs::write(&report, full.to_string()).unwrap();
        let result = qa_stage(&path, &project);
        assert_eq!(result["state"], "done");
        assert_eq!(result["counts"]["checked"], 1);
        assert!(!result.to_string().contains("PRIVATE TRANSCRIPT"));
        let mut partial = full.clone();
        partial["lines"] = json!([]);
        partial["counts"] = json!({"total":0,"ok":0,"warn":0,"fail":0});
        fs::write(&report, partial.to_string()).unwrap();
        assert_eq!(qa_stage(&path, &project)["state"], "partial");
        fs::write(&report, full.to_string()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        fs::write(&audio, "updated").unwrap();
        assert_eq!(qa_stage(&path, &project)["state"], "stale");
        let mut unsafe_project = project.clone();
        unsafe_project.episode_id = "../secret".to_owned();
        assert_eq!(qa_stage(&path, &unsafe_project)["state"], "unknown");
    }

    #[test]
    fn refuses_unc_and_device_paths_before_file_access() {
        for path in [
            r"\\server\share\sound.wav",
            r"\\?\UNC\server\share\sound.wav",
            r"\\.\device",
            "//server/share/file",
        ] {
            assert!(is_network_or_device_path(Path::new(path)), "{path}");
        }
        assert!(!is_network_or_device_path(Path::new(
            r"\\?\C:\local\sound.wav"
        )));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("project.json");
        fs::write(&path, json!({"schema_version":1, "episode_id":"ep", "cues":[
            {"id":"image", "kind":"image", "asset":r"\\server\share\image.png", "start":{"type":"absolute", "at_ms":0}, "duration_ms":1},
            {"id":"audio", "kind":"song", "asset":r"\\?\UNC\server\share\song.wav", "start":{"type":"absolute", "at_ms":0}, "duration_ms":1}
        ]}).to_string()).unwrap();
        let result = inspect(&path, false).unwrap();
        assert_eq!(
            result["errors"],
            json!([
                {"id":"image", "code":"invalid_asset"},
                {"id":"audio", "code":"invalid_asset"}
            ])
        );
    }

    #[test]
    fn reports_compact_status_and_details_in_project_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("project.json");
        fs::write(dir.path().join("empty.png"), b"").unwrap();
        fs::write(dir.path().join("ok.png"), b"image").unwrap();
        let mut cues = vec![
            json!({"id":"first", "kind":"speech", "start":{"type":"absolute", "at_ms":0}, "duration_ms":1}),
            json!({"id":"bad", "kind":"image", "asset":"empty.png", "start":{"type":"absolute", "at_ms":0}, "duration_ms":1}),
            json!({"id":"good", "kind":"image", "asset":"ok.png", "start":{"type":"absolute", "at_ms":0}, "duration_ms":1}),
        ];
        for i in 0..6 {
            cues.push(json!({"id":format!("missing{i}"), "kind":"subtitle", "start":{"type":"absolute", "at_ms":0}, "duration_ms":1}));
        }
        fs::write(
            &path,
            json!({"schema_version":1, "episode_id":"ep", "cues":cues}).to_string(),
        )
        .unwrap();
        let result = inspect(&path, false).unwrap();
        assert_eq!(
            result["counts"],
            json!({"total":9,"done":1,"missing":7,"errors":1})
        );
        assert_eq!(result["missing"].as_array().unwrap().len(), 5);
        assert_eq!(
            result["missing"][0],
            json!({"id":"first", "code":"missing_speaker"})
        );
        assert_eq!(
            result["next"],
            json!({"action":"fix_asset", "cue_id":"bad"})
        );
        assert_eq!(result["truncated"], true);
        let details = inspect(&path, true).unwrap();
        assert_eq!(details["missing"].as_array().unwrap().len(), 7);
        assert_eq!(details["missing"][0]["kind"], "speech");
        assert_eq!(details["done"], json!(["good"]));
        assert_eq!(details["truncated"], false);
    }

    #[test]
    fn empty_project_and_timeline_error_are_actionable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("project.json");
        fs::write(&path, r#"{"schema_version":1,"episode_id":"ep","cues":[]}"#).unwrap();
        let result = inspect(&path, false).unwrap();
        assert_eq!(result["ready"], false);
        assert_eq!(result["next"]["action"], "add_cues");
        fs::write(
            &path,
            r#"{"schema_version":99,"episode_id":"ep","cues":[]}"#,
        )
        .unwrap();
        let error = inspect(&path, false).unwrap_err();
        assert_eq!(error["code"], "unsupported_schema_version");
        assert_eq!(error["next"]["action"], "fix_project");
    }
}
