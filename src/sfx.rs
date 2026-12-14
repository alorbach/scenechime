//! Validate an effects catalog and resolve missing cue assets.
use crate::{backup, load_project, model::CueKind, probe, timeline};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Component, Path, PathBuf},
};
fn error(code: &'static str, message: impl ToString) -> Value {
    json!({"code":code,"message":message.to_string()})
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    clips: Vec<Clip>,
}
#[derive(Deserialize, Serialize, PartialEq)]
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
        if clip.name.trim().is_empty() || !names.insert(clip_name_key(&clip.name)) {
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
// Integer-only synthesis keeps samples reproducible across platforms.
fn chime(seed: u64, duration_ms: u64) -> Vec<u8> {
    const RATE: u32 = 48_000;
    let count = (duration_ms * 48) as usize;
    let len = (count * 2) as u32;
    let mut wav = Vec::with_capacity(44 + len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&RATE.to_le_bytes());
    wav.extend_from_slice(&(RATE * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&len.to_le_bytes());
    let frequency = 440 + (seed % 441) as u32;
    let step1 = (frequency * 65536) / RATE;
    let step2 = ((frequency * 7 / 4) * 65536) / RATE;
    let mut phase1 = (seed as u32) & 65535;
    let mut phase2 = ((seed >> 32) as u32) & 65535;
    let triangle = |phase: u32| -> i64 {
        let p = i64::from(phase & 65535);
        if p < 32768 {
            2 * p - 32768
        } else {
            98303 - 2 * p
        }
    };
    const ATTACK_SAMPLES: i64 = 240; // 5 ms at 48 kHz.
    for i in 0..count {
        let remaining = (count - i) as i64;
        let decay = remaining * remaining * 32767 / ((count as i64) * (count as i64));
        let attack = (i as i64).min(ATTACK_SAMPLES);
        let envelope = decay * attack / ATTACK_SAMPLES;
        let sample = ((triangle(phase1) * 2 + triangle(phase2)) * envelope / (32767 * 6)) as i16;
        wav.extend_from_slice(&sample.to_le_bytes());
        phase1 = phase1.wrapping_add(step1);
        phase2 = phase2.wrapping_add(step2);
    }
    wav
}
fn clip_name_key(name: &str) -> String {
    name.trim().to_lowercase()
}

fn generate(args: &[String]) -> Result<Value, Value> {
    if args.len() < 3 {
        return Err(error(
            "usage",
            "Usage: sfx generate <catalog> <name> --seed <integer> --duration-ms <integer> [--license <text>] [--apply].",
        ));
    }
    let catalog_path = Path::new(&args[1]);
    let name = &args[2];
    let upper = name.to_ascii_uppercase();
    let reserved = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        || reserved.contains(&upper.as_str())
    {
        return Err(error(
            "invalid_clip_name",
            "Use 1–64 ASCII letters, digits, hyphens or underscores; reserved device names are invalid.",
        ));
    }
    let mut seed = None;
    let mut duration = None;
    let mut license = None::<String>;
    let mut apply = false;
    let mut dry = false;
    let mut i = 3;
    while i < args.len() {
        match args[i].as_str() {
            "--seed" if i + 1 < args.len() && seed.is_none() => {
                seed = Some(
                    args[i + 1]
                        .parse::<u64>()
                        .map_err(|_| error("invalid_seed", "Seed must be an unsigned integer."))?,
                );
                i += 2;
            }
            "--duration-ms" if i + 1 < args.len() && duration.is_none() => {
                duration = Some(
                    args[i + 1]
                        .parse::<u64>()
                        .map_err(|_| error("invalid_duration", "Duration must be 1–60000 ms."))?,
                );
                i += 2;
            }
            "--license" if i + 1 < args.len() && license.is_none() => {
                let value = args[i + 1].trim();
                if value.is_empty() {
                    return Err(error("invalid_license", "License must not be empty."));
                }
                license = Some(value.to_owned());
                i += 2;
            }
            "--apply" if !apply => {
                apply = true;
                i += 1;
            }
            "--dry-run" if !dry => {
                dry = true;
                i += 1;
            }
            _ => return Err(error("usage", "Unknown or repeated generate option.")),
        }
    }
    if apply && dry {
        return Err(error("usage", "--apply and --dry-run cannot be combined."));
    }
    let seed = seed.ok_or_else(|| error("usage", "--seed is required."))?;
    let duration = duration
        .filter(|n| (1..=60000).contains(n))
        .ok_or_else(|| error("invalid_duration", "Duration must be 1–60000 ms."))?;
    if is_network_or_device_path(catalog_path) {
        return Err(error(
            "invalid_catalog",
            "Network or device paths are not supported.",
        ));
    }
    let metadata =
        fs::symlink_metadata(catalog_path).map_err(|e| error("catalog_read_failed", e))?;
    if !metadata.is_file() {
        return Err(error("invalid_catalog", "Catalog must be a regular file."));
    }
    let original = fs::read(catalog_path).map_err(|e| error("catalog_read_failed", e))?;
    let extension = catalog_path
        .extension()
        .and_then(|v| v.to_str())
        .map(str::to_ascii_lowercase);
    let mut catalog: Catalog = match extension.as_deref() {
        Some("json") => {
            serde_json::from_slice(&original).map_err(|e| error("catalog_parse_failed", e))?
        }
        Some("yaml" | "yml") => {
            serde_yaml_ng::from_slice(&original).map_err(|e| error("catalog_parse_failed", e))?
        }
        _ => {
            return Err(error(
                "unsupported_catalog_format",
                "Expected .yaml, .yml or .json.",
            ));
        }
    };
    let filename = format!("{name}.wav");
    let clip = Clip {
        name: name.clone(),
        file: filename.clone(),
        duration_ms: duration,
        tags: vec!["generated".into(), "chime".into()],
        license: license.unwrap_or_else(|| "unspecified".into()),
        origin: format!("scenechime:chime:seed={seed}"),
        gain_db: None,
        version: "2".into(),
    };
    let normalized_name = clip_name_key(name);
    let same: Vec<_> = catalog
        .clips
        .iter()
        .filter(|old| clip_name_key(&old.name) == normalized_name)
        .collect();
    if same.len() > 1 || same.first().is_some_and(|old| *old != &clip) {
        return Err(error(
            "catalog_clip_conflict",
            "A different catalog entry already uses this name.",
        ));
    }
    let new_entry = same.is_empty();
    if new_entry {
        catalog.clips.push(clip);
    }
    let serialized = if new_entry {
        match extension.as_deref() {
            Some("json") => serde_json::to_vec_pretty(&catalog)
                .map_err(|e| error("catalog_serialize_failed", e))?,
            _ => serde_yaml_ng::to_string(&catalog)
                .map_err(|e| error("catalog_serialize_failed", e))?
                .into_bytes(),
        }
    } else {
        original.clone()
    };
    let parent = catalog_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let asset = parent.join(filename);
    let wave = chime(seed, duration);
    // Preview both writes before changing either file. On a subsequent catalog race,
    // the already-created WAV is safe to reuse and the operation can be retried.
    let _ = backup::create_or_same(&asset, &wave, true)?;
    let _ = backup::write_if_current(catalog_path, &original, &serialized, true)?;
    let asset_write = backup::create_or_same(&asset, &wave, !apply)?;
    let catalog_write=backup::write_if_current(catalog_path,&original,&serialized,!apply).map_err(|e|json!({"code":"catalog_write_failed","message":"The WAV may exist, but the catalog was not updated. Retry after inspecting the error.","cause":e["code"],"asset":asset}))?;
    Ok(
        json!({"ok":true,"name":name,"seed":seed,"duration_ms":duration,"sample_rate":48000,"asset":asset_write,"catalog":catalog_write}),
    )
}
pub fn run(args: &[String]) -> Result<Value, Value> {
    if args.first().is_some_and(|command| command == "generate") {
        return generate(args);
    }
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
            .filter(|(_, clip)| clip_name_key(&clip.name) == name)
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
