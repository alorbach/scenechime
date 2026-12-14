//! Read-only, compact input readiness for an episode.

use std::{
    collections::HashMap,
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
}

impl Issue {
    fn new(cue: &Cue, code: &'static str, action: &'static str) -> Self {
        Self {
            id: cue.id.clone(),
            kind: cue.kind,
            code,
            action,
            durations: None,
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
        Ok(measured) if cue.kind == CueKind::Song && measured != cue.duration_ms => {
            let mut issue = Issue::new(cue, "duration_mismatch", "replace_song");
            issue.durations = Some((measured, cue.duration_ms));
            Readiness::Error(issue)
        }
        Ok(_) => Readiness::Done,
    }
}

/// Inspect inputs without modifying the project or any asset.
pub fn inspect(path: &Path, details: bool) -> Result<Value, Value> {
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
    for cue in &project.cues {
        match check(cue, directory, &mut cache) {
            Readiness::Done => done.push(cue.id.clone()),
            Readiness::Missing(issue) => missing.push(issue),
            Readiness::Error(issue) => errors.push(issue),
        }
    }
    let next = if let Some(issue) = errors.first().or_else(|| missing.first()) {
        json!({"action": issue.action, "cue_id": issue.id})
    } else if project.cues.is_empty() {
        json!({"action": "add_cues"})
    } else {
        json!({"action": "plan"})
    };
    let truncated = !details && (missing.len() > ISSUE_LIMIT || errors.len() > ISSUE_LIMIT);
    let limit = if details { usize::MAX } else { ISSUE_LIMIT };
    let mut result = json!({
        "ok": true,
        "episode_id": project.episode_id,
        "ready": !project.cues.is_empty() && missing.is_empty() && errors.is_empty(),
        "counts": {"total": project.cues.len(), "done": done.len(), "missing": missing.len(), "errors": errors.len()},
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

#[cfg(test)]
mod tests {
    use super::*;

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
        fs::write(&path, r#"{"schema_version":2,"episode_id":"ep","cues":[]}"#).unwrap();
        let error = inspect(&path, false).unwrap_err();
        assert_eq!(error["code"], "unsupported_schema_version");
        assert_eq!(error["next"]["action"], "fix_project");
    }
}
