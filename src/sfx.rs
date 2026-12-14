//! Validate an effects catalog and resolve missing cue assets.
use crate::{backup, load_project, model::CueKind, probe, timeline};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Component, Path, PathBuf},
};
fn error(code: &'static str, message: impl ToString) -> Value {
    json!({"code":code,"message":message.to_string()})
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    clips: Vec<Clip>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Clip {
    name: String,
    file: String,
    duration_ms: u64,
    #[serde(default)]
    tags: Vec<String>,
    license: String,
    origin: String,
    #[serde(default)]
    gain_db: Option<f64>,
    version: String,
}
fn read_catalog(path: &Path) -> Result<Catalog, Value> {
    let source = fs::read_to_string(path).map_err(|e| error("catalog_read_failed", e))?;
    match path
        .extension()
        .and_then(|v| v.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("json") => serde_json::from_str(&source).map_err(|e| error("catalog_parse_failed", e)),
        Some("yaml" | "yml") => {
            serde_yaml_ng::from_str(&source).map_err(|e| error("catalog_parse_failed", e))
        }
        _ => Err(error(
            "unsupported_catalog_format",
            "Expected .yaml, .yml or .json.",
        )),
    }
}
fn relative(target: &Path, parent: &Path) -> String {
    let a: Vec<_> = parent.components().collect();
    let b: Vec<_> = target.components().collect();
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    if common == 0 {
        return target.to_string_lossy().replace('\\', "/");
    }
    let mut path = PathBuf::new();
    for c in &a[common..] {
        if matches!(c, Component::Normal(_)) {
            path.push("..");
        }
    }
    for c in &b[common..] {
        path.push(c.as_os_str());
    }
    path.to_string_lossy().replace('\\', "/")
}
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

fn local(path: &Path) -> Result<PathBuf, Value> {
    if is_network_or_device_path(path) {
        return Err(error(
            "invalid_asset",
            "Network or device path is not allowed.",
        ));
    }
    let metadata = fs::metadata(path)
        .map_err(|_| error("missing_file", "Sound file is missing or unreadable."))?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(error(
            "invalid_asset",
            "Sound must be a nonempty regular file.",
        ));
    }
    fs::canonicalize(path).map_err(|_| error("invalid_asset", "Sound file is not accessible."))
}
struct ValidClip {
    path: PathBuf,
    duration_ms: u64,
}
fn validate(catalog: &Catalog, parent: &Path) -> (Vec<Value>, HashMap<usize, ValidClip>) {
    let mut errors = Vec::new();
    let mut valid = HashMap::new();
    let mut names = HashSet::new();
    for (i, clip) in catalog.clips.iter().enumerate() {
        if clip.name.trim().is_empty() || !names.insert(clip.name.trim().to_lowercase()) {
            errors.push(json!({"id":clip.name,"code":"invalid_or_duplicate_name"}));
            continue;
        }
        if clip.license.trim().is_empty()
            || clip.origin.trim().is_empty()
            || clip.version.trim().is_empty()
        {
            errors.push(json!({"id":clip.name,"code":"missing_provenance"}));
            continue;
        }
        if clip
            .gain_db
            .is_some_and(|v| !v.is_finite() || !(-120.0..=24.0).contains(&v))
        {
            errors.push(json!({"id":clip.name,"code":"invalid_gain"}));
            continue;
        }
        let raw = Path::new(&clip.file);
        if is_network_or_device_path(raw) {
            errors.push(json!({"id":clip.name,"code":"invalid_asset"}));
            continue;
        }
        let path = match local(&parent.join(raw)) {
            Ok(p) => p,
            Err(e) => {
                errors.push(json!({"id":clip.name,"code":e["code"]}));
                continue;
            }
        };
        let measured = match probe::duration_ms(&path) {
            Ok(ms) => ms,
            Err(e) => {
                errors.push(json!({"id":clip.name,"code":e.code}));
                continue;
            }
        };
        if measured != clip.duration_ms {
            errors.push(json!({"id":clip.name,"code":"duration_mismatch","declared_ms":clip.duration_ms,"measured_ms":measured}));
            continue;
        }
        valid.insert(
            i,
            ValidClip {
                path,
                duration_ms: measured,
            },
        );
    }
    (errors, valid)
}
fn request_name(cue: &crate::model::Cue) -> Option<String> {
    if let Some(direction) = &cue.direction {
        let (kind, detail) = direction.split_once(':').unwrap_or((direction, ""));
        let name = if kind.trim().eq_ignore_ascii_case("sfx") {
            detail
        } else {
            kind
        };
        if !name.trim().is_empty() {
            return Some(name.trim().to_lowercase());
        }
    }
    cue.text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
}
fn compact(list: &[Value], details: bool) -> Value {
    if details {
        json!(list)
    } else {
        json!(list.iter().take(5).collect::<Vec<_>>())
    }
}
pub fn run(args: &[String]) -> Result<Value, Value> {
    if args.len() < 2 || !matches!(args[0].as_str(), "validate" | "resolve") {
        return Err(error(
            "usage",
            "Usage: sfx validate <catalog> [--details] | sfx resolve <project> <catalog> [--apply] [--details].",
        ));
    }
    let resolve = args[0] == "resolve";
    let needed = if resolve { 3 } else { 2 };
    if args.len() < needed {
        return Err(error("usage", "Missing required path."));
    }
    let mut apply = false;
    let mut dry = false;
    let mut details = false;
    for arg in &args[needed..] {
        match arg.as_str() {
            "--apply" if resolve && !apply => apply = true,
            "--dry-run" if resolve && !dry => dry = true,
            "--details" if !details => details = true,
            _ => return Err(error("usage", "Unknown or repeated option.")),
        }
    }
    if apply && dry {
        return Err(error("usage", "--apply and --dry-run cannot be combined."));
    }
    let catalog_path = Path::new(&args[if resolve { 2 } else { 1 }]);
    let catalog = read_catalog(catalog_path)?;
    let catalog_parent = fs::canonicalize(
        catalog_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )
    .map_err(|e| error("catalog_read_failed", e))?;
    let (issues, valid) = validate(&catalog, &catalog_parent);
    if !resolve {
        return Ok(
            json!({"ok":issues.is_empty(),"clips":catalog.clips.len(),"valid":valid.len(),"issue_count":issues.len(),"issues":compact(&issues,details),"truncated":!details&&issues.len()>5}),
        );
    }
    let project_path = Path::new(&args[1]);
    let original = fs::read(project_path).map_err(|e| error("project_read_failed", e))?;
    let mut project = load_project(project_path).map_err(|e| json!(e))?;
    timeline::resolve(&project).map_err(|e| json!(e))?;
    let parent = fs::canonicalize(
        project_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )
    .map_err(|e| error("project_read_failed", e))?;
    let mut changes = Vec::new();
    let mut unresolved = Vec::new();
    for cue in &mut project.cues {
        if cue
            .asset
            .as_ref()
            .is_some_and(|asset| !asset.trim().is_empty())
            || !(cue.kind == CueKind::Sfx
                || (cue.kind == CueKind::Pause && cue.direction.is_some()))
        {
            continue;
        }
        let Some(name) = request_name(cue) else {
            unresolved.push(json!({"id":cue.id,"code":"missing_name"}));
            continue;
        };
        let exact: Vec<_> = catalog
            .clips
            .iter()
            .enumerate()
            .filter(|(_, clip)| clip.name.trim().to_lowercase() == name)
            .map(|(i, _)| i)
            .collect();
        let candidates = if exact.is_empty() {
            catalog
                .clips
                .iter()
                .enumerate()
                .filter(|(_, clip)| {
                    clip.tags
                        .iter()
                        .any(|tag| tag.trim().to_lowercase() == name)
                })
                .map(|(i, _)| i)
                .collect::<Vec<_>>()
        } else {
            exact
        };
        if candidates.len() != 1 {
            unresolved.push(json!({"id":cue.id,"code":if candidates.is_empty(){"not_in_catalog"}else{"ambiguous_match"}}));
            continue;
        }
        let index = candidates[0];
        let Some(found) = valid.get(&index) else {
            unresolved.push(json!({"id":cue.id,"code":"invalid_catalog_clip"}));
            continue;
        };
        let clip = &catalog.clips[index];
        let asset = relative(&found.path, &parent);
        cue.kind = CueKind::Sfx;
        cue.asset = Some(asset.clone());
        cue.duration_ms = found.duration_ms;
        if cue.gain_db.is_none() {
            cue.gain_db = clip.gain_db;
        }
        changes.push(json!({"id":cue.id,"catalog":clip.name,"asset":asset,"duration_ms":found.duration_ms,"license":clip.license,"origin":clip.origin,"version":clip.version}));
    }
    timeline::resolve(&project).map_err(|e| json!(e))?;
    let bytes = match project_path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("json") => {
            serde_json::to_vec_pretty(&project).map_err(|e| error("project_serialize_failed", e))?
        }
        Some("yaml" | "yml") => serde_yaml_ng::to_string(&project)
            .map_err(|e| error("project_serialize_failed", e))?
            .into_bytes(),
        _ => {
            return Err(error(
                "unsupported_project_format",
                "Expected .yaml, .yml or .json.",
            ));
        }
    };
    let write = if changes.is_empty() {
        json!({"changed":false,"dry_run":!apply,"backup":null})
    } else {
        backup::write_if_current(project_path, &original, &bytes, !apply)?
    };
    Ok(
        json!({"ok":true,"changed":!changes.is_empty(),"matched":changes.len(),"changes":compact(&changes,details),"unresolved_count":unresolved.len(),"unresolved":compact(&unresolved,details),"catalog_issue_count":issues.len(),"catalog_issues":compact(&issues,details),"truncated":!details&&(changes.len()>5||unresolved.len()>5||issues.len()>5),"write":write}),
    )
}
