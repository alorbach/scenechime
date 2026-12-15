//! Declarative imports of scripts and legacy episodes.
use crate::{
    backup, load_project,
    model::{
        Anchor, CastMember, Cue, CueKind, EpisodeMetadata, Exception, Project, Scene, SceneAnchor,
        TitleCard, VoiceSettings,
    },
    timeline,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Component, Path, PathBuf},
};
fn err(code: &'static str, message: impl ToString) -> Value {
    json!({"code":code,"message":message.to_string()})
}
fn read_json(path: &Path) -> Result<Value, Value> {
    let source = fs::read_to_string(path).map_err(|e| err("import_read_failed", e))?;
    serde_json::from_str(&source).map_err(|e| err("import_parse_failed", e))
}
fn seconds(value: &Value) -> Result<u64, Value> {
    let n = value
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0 && *n < (u64::MAX as f64) / 1000.0)
        .ok_or_else(|| {
            err(
                "import_invalid_time",
                "Expected a finite nonnegative number of seconds.",
            )
        })?;
    Ok((n * 1000.0).round() as u64)
}
fn required_seconds(value: &Value, key: &str) -> Result<u64, Value> {
    seconds(
        value
            .get(key)
            .ok_or_else(|| err("import_invalid_time", format!("Missing {key}.")))?,
    )
}
fn st<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}
fn collect_files(root: &Path) -> Result<Vec<PathBuf>, Value> {
    let mut pending = vec![(root.to_path_buf(), 0u8)];
    let mut files = Vec::new();
    while let Some((dir, depth)) = pending.pop() {
        if depth > 16 {
            continue;
        }
        for entry in fs::read_dir(&dir).map_err(|e| err("import_read_failed", e))? {
            let entry = entry.map_err(|e| err("import_read_failed", e))?;
            let ty = entry
                .file_type()
                .map_err(|e| err("import_read_failed", e))?;
            if ty.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.eq_ignore_ascii_case("scenechime-brief")
                    || name.starts_with(".scenechime-video-")
                {
                    continue;
                }
                pending.push((entry.path(), depth + 1));
            } else if ty.is_file() || ty.is_symlink() {
                files.push(entry.path());
            }
        }
    }
    files.sort_unstable();
    Ok(files)
}

fn symlink_rejected(path: &Path, directory: bool) -> Value {
    let guidance = if directory {
        "Pass the real directory path."
    } else {
        "Pass the real path, or use a regular copy or hardlink for the file."
    };
    err(
        "import_symlink_rejected",
        format!("{} is a symlink. {guidance}", path.display()),
    )
}

fn check_input(path: &Path, directory: bool) -> Result<(), Value> {
    let name = path.display();
    let info = fs::symlink_metadata(path).map_err(|e| {
        let code = if e.kind() == std::io::ErrorKind::NotFound {
            "import_file_missing"
        } else {
            "import_read_failed"
        };
        err(code, format!("{name}: {e}"))
    })?;
    if info.file_type().is_symlink() {
        return Err(symlink_rejected(path, directory));
    }
    if (directory && !info.is_dir()) || (!directory && !info.is_file()) {
        return Err(err(
            "import_invalid_source",
            format!(
                "{name} is not a regular {}.",
                if directory { "directory" } else { "file" }
            ),
        ));
    }
    Ok(())
}

fn explicit_source(path: &Path, directory: bool) -> Result<PathBuf, Value> {
    check_input(path, directory)?;
    fs::canonicalize(path).map_err(|e| err("import_read_failed", e))
}

fn unique_named(files: &[PathBuf], name: &str) -> Result<PathBuf, Value> {
    let found: Vec<_> = files
        .iter()
        .filter(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(name))
        })
        .collect();
    match found.as_slice() {
        [p] => Ok((*p).clone()),
        [] => Err(err("import_file_missing", format!("{name} was not found."))),
        _ => Err(err(
            "import_file_ambiguous",
            format!("More than one {name} was found. Import one episode directory at a time."),
        )),
    }
}
fn relative_path(target: &Path, parent: &Path) -> String {
    let a: Vec<_> = parent.components().collect();
    let b: Vec<_> = target.components().collect();
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    if common == 0 {
        return target.to_string_lossy().replace('\\', "/");
    }
    let mut out = PathBuf::new();
    for c in &a[common..] {
        if matches!(c, Component::Normal(_)) {
            out.push("..");
        }
    }
    for c in &b[common..] {
        out.push(c.as_os_str());
    }
    out.to_string_lossy().replace('\\', "/")
}
fn media_file(root: &Path, candidate: &Path) -> Result<Option<PathBuf>, Value> {
    let mut path = root.to_path_buf();
    for component in candidate.components() {
        path.push(component.as_os_str());
        if matches!(component, Component::Normal(_)) {
            let Ok(meta) = fs::symlink_metadata(&path) else {
                return Ok(None);
            };
            if meta.file_type().is_symlink() {
                return Err(symlink_rejected(&path, path != root.join(candidate)));
            }
        }
    }
    if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
        return Ok(None);
    }
    Ok(fs::canonicalize(path).ok())
}

fn safe_relative_file(root: &Path, relative: &Path) -> Result<Option<PathBuf>, Value> {
    if !relative
        .components()
        .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return Ok(None);
    }
    Ok(media_file(root, relative)?.filter(|path| path.starts_with(root)))
}

enum AssetResolution {
    Unavailable,
    Path(String),
    Ambiguous(Vec<String>),
}

fn test_output(path: &Path) -> bool {
    path.parent().is_some_and(|parent| {
        parent.components().any(|component| {
            let Component::Normal(name) = component else {
                return false;
            };
            let name = name.to_string_lossy().to_ascii_lowercase();
            name == "scenechime-test" || name.starts_with("scenechime-test-")
        })
    })
}

fn resolve_asset(
    raw: &str,
    roots: &[&Path],
    parent: &Path,
    files: &[PathBuf],
) -> Result<AssetResolution, Value> {
    let normalized = raw.replace('\\', "/");
    // Legacy projects may include absolute paths from another host. Do not query
    // UNC shares or permit parent traversal while considering those paths.
    if normalized.starts_with("//")
        && !(normalized.starts_with("//?/") && normalized.as_bytes().get(5) == Some(&b':'))
    {
        return Ok(AssetResolution::Unavailable);
    }
    if normalized.split('/').any(|part| part == "..") {
        return Ok(AssetResolution::Unavailable);
    }
    let parts: Vec<_> = normalized.split('/').filter(|s| !s.is_empty()).collect();
    let Some(basename) = parts.last().copied() else {
        return Ok(AssetResolution::Unavailable);
    };
    if raw.trim().is_empty()
        || !matches!(
            Path::new(basename).components().next(),
            Some(Component::Normal(_))
        )
    {
        return Ok(AssetResolution::Unavailable);
    }
    let direct = Path::new(raw);
    if direct.is_absolute() {
        if let Some(path) = media_file(Path::new(""), direct)? {
            return Ok(AssetResolution::Path(relative_path(&path, parent)));
        }
    } else if !normalized.starts_with('/') {
        for root in roots {
            if let Some(path) = safe_relative_file(root, Path::new(&normalized))? {
                return Ok(AssetResolution::Path(relative_path(&path, parent)));
            }
        }
    }
    let mut candidates: Vec<_> = files
        .iter()
        .filter(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(basename))
        })
        .map(|p| {
            let pieces: Vec<_> = p
                .components()
                .filter_map(|c| c.as_os_str().to_str())
                .collect();
            let score = pieces
                .iter()
                .rev()
                .zip(parts.iter().rev())
                .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
                .count();
            ((score, !test_output(p)), p)
        })
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    if let Some((score, _)) = candidates.first() {
        let mut paths = Vec::new();
        for (_, candidate) in candidates
            .iter()
            .take_while(|(candidate_score, _)| candidate_score == score)
        {
            if let Some(path) = media_file(Path::new(""), candidate)? {
                paths.push(relative_path(&path, parent));
            }
        }
        paths.sort_unstable();
        paths.dedup();
        match paths.len() {
            0 => {}
            1 => return Ok(AssetResolution::Path(paths.remove(0))),
            _ => return Ok(AssetResolution::Ambiguous(paths)),
        }
    }
    let fallback = parent.join(basename);
    if fs::symlink_metadata(&fallback).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(symlink_rejected(&fallback, false));
    }
    Ok(AssetResolution::Path(basename.to_owned()))
}
fn at_time(ms: u64, song_end: u64, has_song: bool) -> Anchor {
    if has_song && ms >= song_end {
        Anchor::CueEnd {
            cue: "song".into(),
            offset_ms: i64::try_from(ms - song_end).unwrap_or(i64::MAX),
        }
    } else {
        Anchor::Absolute { at_ms: ms }
    }
}
fn parse_slot(value: Option<&Value>) -> Result<Option<(u64, u64)>, Value> {
    let Some(value) = value else { return Ok(None) };
    let pair = value
        .as_array()
        .filter(|a| a.len() == 2)
        .ok_or_else(|| err("import_invalid_time", "Expected a start/end pair."))?;
    let a = seconds(&pair[0])?;
    let b = seconds(&pair[1])?;
    if b < a {
        return Err(err("import_invalid_time", "End precedes start."));
    }
    Ok(Some((a, b)))
}
fn episode_id(root: &Path) -> String {
    root.file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("episode")
        .to_owned()
}
fn anchored_line(ms: u64, song_start: u64, song_end: u64, has_song: bool) -> Anchor {
    if has_song && ms >= song_start {
        let offset = i128::from(ms) - i128::from(song_end);
        if let Ok(offset_ms) = i64::try_from(offset) {
            return Anchor::CueEnd {
                cue: "song".into(),
                offset_ms,
            };
        }
    }
    Anchor::Absolute { at_ms: ms }
}
fn timestamp(s: &str) -> Option<u64> {
    let mut a = s.trim().split(':');
    let h = a.next()?.parse::<u64>().ok()?;
    let m = a.next()?.parse::<u64>().ok()?;
    let sec = a.next()?.replace(',', ".");
    if a.next().is_some() || m >= 60 {
        return None;
    }
    let n = sec.parse::<f64>().ok()?;
    if !n.is_finite() || !(0.0..60.0).contains(&n) {
        return None;
    }
    h.checked_mul(3600000)?
        .checked_add(m * 60000)?
        .checked_add((n * 1000.0).round() as u64)
}

fn legacy_scene_time(text: &str) -> Result<u64, Value> {
    let value = text.trim().parse::<f64>().map_err(|_| {
        err(
            "import_invalid_scene",
            "Expected a number of seconds in the legacy scene anchor.",
        )
    })?;
    seconds(&json!(value))
}

fn legacy_scene_anchor(
    text: &str,
    line_starts: &serde_json::Map<String, Value>,
    song: Option<(u64, u64)>,
) -> Result<SceneAnchor, Value> {
    const LINE_LEAD_MS: i64 = 350;
    const SONG_LEAD_MS: i64 = 600;
    let text = text.trim();
    let relative = |cue: &str, base_ms: u64, offset_ms: i64| {
        let earliest = i64::try_from(base_ms).map_or(i64::MIN, |ms| -ms);
        SceneAnchor::Full(Anchor::CueStart {
            cue: cue.into(),
            offset_ms: offset_ms.max(earliest),
        })
    };
    if let Some(at) = text.strip_prefix("t:") {
        return Ok(SceneAnchor::Full(Anchor::Absolute {
            at_ms: legacy_scene_time(at)?,
        }));
    }
    if let Some(start) = text
        .strip_prefix("line:")
        .and_then(|id| line_starts.get(id))
    {
        return Ok(relative(text, seconds(start)?, -LINE_LEAD_MS));
    }
    if let Some((start, _)) = song {
        if text == "song" {
            return Ok(relative("song", start, -SONG_LEAD_MS));
        }
        if let Some(at) = text.strip_prefix("song+") {
            let offset = i64::try_from(legacy_scene_time(at)?)
                .map_err(|_| err("import_invalid_time", "Scene offset too large."))?;
            return Ok(relative("song", start, offset - SONG_LEAD_MS));
        }
    }
    Ok(SceneAnchor::Shorthand(text.into()))
}

#[derive(Default)]
struct LegacyOptions {
    manifest: Option<PathBuf>,
    mix_meta: Option<PathBuf>,
    scenes: Option<PathBuf>,
    srt: Option<PathBuf>,
    assets_root: Option<PathBuf>,
    episode_id: Option<String>,
}

fn import_legacy(
    root: Option<&Path>,
    options: LegacyOptions,
    parent: &Path,
) -> Result<Project, Value> {
    let tree_root = root.map(|path| explicit_source(path, true)).transpose()?;
    let mut paths = if let Some(root) = &tree_root {
        collect_files(root)?
    } else {
        Vec::new()
    };
    let choose = |passed: Option<PathBuf>, name: &str| match passed {
        Some(path) => explicit_source(&path, false),
        None => {
            let path = unique_named(&paths, name)?;
            check_input(&path, false)?;
            Ok(path)
        }
    };
    let manifest_path = choose(options.manifest, "manifest.json")?;
    let mix_path = choose(options.mix_meta, "mix_meta.json")?;
    let manifest = read_json(&manifest_path)?;
    let mix = read_json(&mix_path)?;
    let chapter = manifest.get("chapter").and_then(Value::as_u64);
    let preferred_scene = chapter
        .and_then(|number| {
            let dir = format!("folge-{number:02}");
            paths.iter().find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case("scenes.json"))
                    && p.parent()
                        .and_then(Path::file_name)
                        .and_then(|n| n.to_str())
                        .is_some_and(|s| s.eq_ignore_ascii_case(&dir))
                    && p.parent()
                        .and_then(Path::parent)
                        .and_then(Path::file_name)
                        .and_then(|n| n.to_str())
                        .is_some_and(|s| s.eq_ignore_ascii_case("video"))
            })
        })
        .cloned();
    let scene_file = choose(options.scenes.or(preferred_scene), "scenes.json")?;
    let manifest_dir = manifest_path
        .parent()
        .expect("canonical source has a parent");
    let mix_dir = mix_path.parent().expect("canonical source has a parent");
    let scene_dir = scene_file.parent().expect("canonical source has a parent");
    let assets_root = options
        .assets_root
        .map(|path| explicit_source(&path, true))
        .transpose()?;
    if tree_root.is_none() {
        let mut roots = vec![manifest_dir, mix_dir, scene_dir];
        roots.extend(assets_root.as_deref());
        roots.sort_unstable();
        roots.dedup();
        // A nested source directory may be deeper than the scanner's depth
        // limit from the asset root, so scan each explicit source directory.
        for root in roots {
            paths.extend(collect_files(root)?);
        }
    }
    paths.sort_unstable();
    paths.dedup();
    let mut unresolved_assets = BTreeMap::new();
    let mut resolve =
        |id: &str, value: Option<&str>, source: &Path| -> Result<Option<String>, Value> {
            let Some(value) = value else { return Ok(None) };
            let base = tree_root.as_deref().unwrap_or(source);
            // A relative path specified beside a source takes precedence. The
            // shared asset root is the second exact lookup in explicit mode.
            let mut roots = vec![base];
            if let Some(root) = assets_root.as_deref() {
                roots.push(root);
            }
            match resolve_asset(value, &roots, parent, &paths)? {
                AssetResolution::Unavailable => Ok(None),
                AssetResolution::Path(path) => Ok(Some(path)),
                AssetResolution::Ambiguous(candidates) => {
                    unresolved_assets.insert(id.to_owned(), candidates);
                    Ok(None)
                }
            }
        };
    let scene_data = read_json(&scene_file)?;
    let starts = mix
        .get("line_starts")
        .and_then(Value::as_object)
        .ok_or_else(|| err("import_invalid_manifest", "mix_meta requires line_starts."))?;
    let events = manifest
        .get("events")
        .and_then(Value::as_array)
        .ok_or_else(|| err("import_invalid_manifest", "Manifest requires events."))?;
    let song = parse_slot(mix.get("song_slot"))?;
    let (song_start, song_end) = song.unwrap_or((0, 0));
    let total = mix
        .pointer("/result/ohne/dur")
        .or_else(|| mix.pointer("/result/mit/dur"))
        .map(seconds)
        .transpose()?
        .unwrap_or(0);
    let mut project = Project {
        schema_version: 2,
        episode_id: options.episode_id.unwrap_or_else(|| {
            if let Some(root) = &tree_root {
                episode_id(root)
            } else {
                chapter.map_or_else(|| episode_id(scene_dir), |n| format!("folge-{n:02}"))
            }
        }),
        render_profile: Some("spotify".into()),
        variants: vec!["mit-musik".into(), "ohne-musik".into()],
        ..Project::default()
    };
    if let Some(voices) = mix
        .get("voices")
        .or_else(|| manifest.get("voices"))
        .and_then(Value::as_object)
    {
        for (name, v) in voices {
            let settings = v.get("settings");
            project.cast.insert(
                name.clone(),
                CastMember {
                    provider: Some("elevenlabs".into()),
                    voice_id: st(v, "id").map(str::to_owned),
                    name: st(v, "name").map(str::to_owned),
                    settings: settings.map(|s| VoiceSettings {
                        stability: s.get("stability").and_then(Value::as_f64),
                        similarity: s
                            .get("similarity_boost")
                            .or_else(|| s.get("similarity"))
                            .and_then(Value::as_f64),
                        style: s.get("style").and_then(Value::as_f64),
                        speed: s.get("speed").and_then(Value::as_f64),
                    }),
                    ..CastMember::default()
                },
            );
        }
    }
    let mut directives = std::collections::BTreeMap::<String, String>::new();
    let mut pending = Vec::<String>::new();
    let mut last_id = None::<String>;
    for event in events {
        match st(event, "type") {
            Some("cue") => {
                let kind = st(event, "kind").unwrap_or("direction");
                let detail = st(event, "detail").unwrap_or("");
                pending.push(format!("{kind}: {detail}"));
            }
            Some("line") => {
                if let Some(id) = st(event, "id") {
                    if !pending.is_empty() {
                        directives.insert(id.to_owned(), pending.join("\n"));
                        pending.clear();
                    }
                    last_id = Some(id.to_owned());
                }
            }
            _ => {}
        }
    }
    if !pending.is_empty() {
        if let Some(id) = last_id {
            directives
                .entry(id)
                .and_modify(|d| {
                    d.push('\n');
                    d.push_str(&pending.join("\n"));
                })
                .or_insert_with(|| pending.join("\n"));
        }
    }
    let mut positions = Vec::new();
    for event in events
        .iter()
        .filter(|e| e.get("type").and_then(Value::as_str) == Some("line"))
    {
        let id =
            st(event, "id").ok_or_else(|| err("import_invalid_manifest", "A line has no ID."))?;
        let start = seconds(starts.get(id).ok_or_else(|| {
            err(
                "import_invalid_time",
                format!("Missing start for line {id}."),
            )
        })?)?;
        positions.push((event, id.to_owned(), start));
    }
    for (i, (event, id, start)) in positions.iter().enumerate() {
        let mut end = positions
            .get(i + 1)
            .map(|p| p.2)
            .unwrap_or(total.max(*start));
        if song.is_some() && *start < song_start && song_start < end {
            end = song_start;
        }
        if end < *start {
            return Err(err("import_invalid_time", "Line starts are out of order."));
        }
        let pause = event
            .get("pause_after")
            .map(seconds)
            .transpose()?
            .unwrap_or(0);
        let gain = mix
            .get("line_gain_db")
            .and_then(|v| v.get(id))
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_f64);
        let cue_id = format!("line:{id}");
        let raw = st(event, "file_mp3").or_else(|| st(event, "file"));
        let asset = resolve(&cue_id, raw, manifest_dir)?;
        let duration_ms = asset
            .as_ref()
            .and_then(|p| crate::probe::duration_ms(&parent.join(p)).ok())
            .unwrap_or_else(|| end.saturating_sub(*start).saturating_sub(pause));
        project.cues.push(Cue {
            id: cue_id,
            kind: CueKind::Speech,
            start: anchored_line(*start, song_start, song_end, song.is_some()),
            duration_ms,
            speaker: st(event, "role").map(str::to_owned),
            text: st(event, "text").map(str::to_owned),
            asset,
            line_id: Some(format!("line:{id}")),
            gain_db: gain,
            direction: directives.get(id).cloned(),
            source: Some("recorded".into()),
            ..Cue::default()
        });
    }
    if let Some((start, end)) = song {
        project.cues.push(Cue {
            id: "song".into(),
            kind: CueKind::Song,
            start: Anchor::Absolute { at_ms: start },
            duration_ms: end - start,
            asset: resolve("song", st(&mix, "day_song"), mix_dir)?,
            placeholder: st(&mix, "day_song").is_none(),
            ..Cue::default()
        });
    }
    if let Some((start, end)) = parse_slot(mix.get("intro_slot"))? {
        let raw = st(&mix, "intro_song").or_else(|| {
            mix.get("markers")
                .and_then(Value::as_array)
                .and_then(|markers| {
                    markers.iter().find(|m| {
                        st(m, "kind") == Some("song")
                            && m.get("time")
                                .and_then(|v| seconds(v).ok())
                                .is_some_and(|time| time >= start && time <= end)
                    })
                })
                .and_then(|m| st(m, "clip"))
        });
        let asset = resolve("intro.song", raw, mix_dir)?;
        let excerpt = asset
            .as_ref()
            .and_then(|p| crate::probe::duration_ms(&parent.join(p)).ok())
            .is_some_and(|measured| measured > end - start);
        project.cues.push(Cue {
            id: "intro.song".into(),
            kind: CueKind::Song,
            start: Anchor::Absolute { at_ms: start },
            duration_ms: end - start,
            asset,
            purpose: excerpt.then(|| "title_excerpt".into()),
            fade_out_ms: excerpt.then(|| 3000.min(end - start)),
            ..Cue::default()
        });
    }
    if let Some(music) = mix.get("music").and_then(Value::as_array) {
        for (i, m) in music.iter().enumerate() {
            let start = required_seconds(m, "start")?;
            let end = required_seconds(m, "end")?;
            if end < start {
                return Err(err("import_invalid_time", "Music end precedes start."));
            }
            let id = format!("legacy.music.{i:03}");
            let asset = resolve(&id, st(m, "file"), mix_dir)?;
            project.cues.push(Cue {
                id,
                kind: CueKind::MusicBed,
                start: at_time(start, song_end, song.is_some()),
                duration_ms: end - start,
                asset,
                ..Cue::default()
            });
        }
    }
    if let Some(markers) = mix.get("markers").and_then(Value::as_array) {
        for (i, m) in markers.iter().enumerate() {
            if st(m, "kind") == Some("song") {
                continue;
            }
            let start = required_seconds(m, "time")?;
            let id = format!("legacy.sfx.{i:03}");
            let asset = resolve(&id, st(m, "clip"), mix_dir)?;
            let duration_ms = if let Some(value) = m.get("end") {
                let end = seconds(value)?;
                end.checked_sub(start)
                    .ok_or_else(|| err("import_invalid_time", "Marker end precedes start."))?
            } else {
                asset
                    .as_ref()
                    .and_then(|p| crate::probe::duration_ms(&parent.join(p)).ok())
                    .unwrap_or(0)
            };
            project.cues.push(Cue {
                id,
                kind: CueKind::Sfx,
                start: at_time(start, song_end, song.is_some()),
                duration_ms,
                asset,
                text: st(m, "label").map(str::to_owned),
                gain_db: m.get("offset_db").and_then(Value::as_f64),
                ..Cue::default()
            });
        }
    }

    if let Some((_, _, last_start)) = positions.last() {
        if let Some(last) = project
            .cues
            .iter()
            .rev()
            .find(|c| c.kind == CueKind::Speech)
        {
            let end = last_start.saturating_add(last.duration_ms);
            if total > end {
                project.cues.push(Cue {
                    id: "legacy.inferred_postroll".into(),
                    kind: CueKind::Pause,
                    start: Anchor::CueEnd {
                        cue: last.id.clone(),
                        offset_ms: 0,
                    },
                    duration_ms: total - end,
                    purpose: Some("inferred silence from reference mix duration".into()),
                    ..Cue::default()
                });
            }
        }
    }
    let subtitle_files: Vec<_> = paths
        .iter()
        .filter(|p| {
            (tree_root.is_some() || p.parent() == Some(scene_dir))
                && p.extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case("srt"))
        })
        .collect();
    let canonical = scene_dir
        .file_name()
        .map(|name| scene_dir.join(name).with_extension("srt"));
    let subtitle = canonical
        .as_ref()
        .and_then(|name| {
            subtitle_files
                .iter()
                .find(|p| p.as_path() == name.as_path())
                .copied()
        })
        .or_else(|| {
            let local: Vec<_> = subtitle_files
                .iter()
                .copied()
                .filter(|p| p.parent() == Some(scene_dir))
                .collect();
            if local.len() == 1 {
                Some(local[0])
            } else if local.is_empty() && subtitle_files.len() == 1 {
                Some(subtitle_files[0])
            } else {
                None
            }
        });
    let subtitle_override = options
        .srt
        .map(|path| explicit_source(&path, false))
        .transpose()?;
    let subtitle = subtitle_override.as_ref().or(subtitle);
    if subtitle.is_none() && !subtitle_files.is_empty() {
        return Err(err(
            "import_file_ambiguous",
            "Multiple subtitle files were found; keep the episode-named legacy sidecar.",
        ));
    }
    if let Some(subtitle) = subtitle {
        check_input(subtitle, false)?;
        let text = fs::read_to_string(subtitle).map_err(|e| err("import_read_failed", e))?;
        for (i, block) in text.replace("\r\n", "\n").split("\n\n").enumerate() {
            let mut lines = block.lines();
            let first = lines.next().unwrap_or("");
            let stamp = if first.contains("-->") {
                first
            } else {
                lines.next().unwrap_or("")
            };
            if block.trim().is_empty() {
                continue;
            }
            let Some((a, b)) = stamp.split_once("-->") else {
                return Err(err(
                    "import_invalid_subtitle",
                    "Subtitle block has no timing line.",
                ));
            };
            let start = timestamp(a)
                .ok_or_else(|| err("import_invalid_subtitle", "Invalid subtitle start."))?;
            let end = timestamp(b.split_whitespace().next().unwrap_or(""))
                .ok_or_else(|| err("import_invalid_subtitle", "Invalid subtitle end."))?;
            if end < start {
                return Err(err(
                    "import_invalid_subtitle",
                    "Subtitle end precedes start.",
                ));
            }
            let text = lines.collect::<Vec<_>>().join("\n");
            let anchor = if song.is_some() && start >= song_start && start < song_end {
                Anchor::CueStart {
                    cue: "song".into(),
                    offset_ms: i64::try_from(start - song_start)
                        .map_err(|_| err("import_invalid_time", "Subtitle offset too large."))?,
                }
            } else {
                at_time(start, song_end, song.is_some())
            };
            project.cues.push(Cue {
                id: format!("legacy.subtitle.{i:03}"),
                kind: CueKind::Subtitle,
                start: anchor,
                duration_ms: end - start,
                text: Some(text),
                ..Cue::default()
            });
        }
    }
    if let Some(card) = scene_data.get("title_card") {
        project.metadata = Some(EpisodeMetadata {
            number: manifest
                .get("chapter")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok()),
            title_card: Some(TitleCard {
                lines: vec![
                    st(card, "line1").unwrap_or("").into(),
                    st(card, "line2").unwrap_or("").into(),
                ],
                start_ms: required_seconds(card, "start")?,
                end_ms: required_seconds(card, "end")?,
            }),
            ..EpisodeMetadata::default()
        });
    }
    if let Some(scenes) = scene_data.get("scenes").and_then(Value::as_array) {
        for (i, scene) in scenes.iter().enumerate() {
            let at = st(scene, "at")
                .ok_or_else(|| err("import_invalid_scene", "Scene requires an anchor."))?;
            let id = format!("legacy.scene.{i:03}");
            let image = if let Some(s) = st(scene, "image") {
                let base = tree_root.as_deref().unwrap_or(scene_dir);
                let relative = scene_dir
                    .strip_prefix(base)
                    .ok()
                    .map(|path| path.join("images").join(s.replace('\\', "/")));
                let nearby = relative
                    .as_deref()
                    .map(|path| safe_relative_file(base, path))
                    .transpose()?
                    .flatten();
                if let Some(path) = nearby {
                    Some(relative_path(&path, parent))
                } else {
                    resolve(&id, Some(s), scene_dir)?
                }
            } else {
                None
            };
            project.scenes.push(Scene {
                id,
                at: legacy_scene_anchor(at, starts, song)?,
                image,
                characters: st(scene, "note")
                    .map(|note| {
                        let words: HashSet<_> = note
                            .split(|c: char| !c.is_alphanumeric())
                            .map(str::to_lowercase)
                            .collect();
                        project
                            .cast
                            .keys()
                            .filter(|name| words.contains(&name.to_lowercase()))
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default(),
                prompt: st(scene, "note").map(str::to_owned),
            });
        }
    }
    let source_briefs: Vec<_> = paths
        .iter()
        .filter(|p| {
            (tree_root.is_some() || p.parent() == Some(scene_dir))
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case("bildauftrag.md"))
        })
        .collect();
    let nearby_briefs: Vec<_> = source_briefs
        .iter()
        .copied()
        .filter(|p| p.parent() == scene_file.parent())
        .collect();
    let source_brief = match nearby_briefs.as_slice() {
        [path] => Some(*path),
        [] => match source_briefs.as_slice() {
            [path] => Some(*path),
            [] => None,
            _ => {
                return Err(err(
                    "import_file_ambiguous",
                    "More than one bildauftrag.md was found and none is beside scenes.json.",
                ));
            }
        },
        _ => {
            return Err(err(
                "import_file_ambiguous",
                "More than one bildauftrag.md was found beside scenes.json.",
            ));
        }
    };
    if let Some(path) = source_brief {
        check_input(path, false)?;
        let source = fs::read_to_string(path).map_err(|e| err("import_read_failed", e))?;
        let lower = source.to_lowercase();
        let has_secret = lower.contains("-----begin private key-----")
            || lower.contains("-----begin rsa private key-----")
            || lower.contains("-----begin openssh private key-----")
            || lower.lines().any(|line| {
                let line = line.trim_start().trim_start_matches(['"', '\'']);
                [
                    "api_key",
                    "apikey",
                    "access_token",
                    "client_secret",
                    "password",
                    "secret_key",
                    "authorization",
                ]
                .iter()
                .any(|key| {
                    line.strip_prefix(key).is_some_and(|rest| {
                        matches!(
                            rest.trim_start_matches(['"', '\'', ' ']).chars().next(),
                            Some('=' | ':')
                        )
                    })
                })
            });
        if has_secret {
            return Err(err(
                "secret_refused",
                "The legacy image brief may contain a secret.",
            ));
        }
        project
            .metadata
            .get_or_insert_with(EpisodeMetadata::default)
            .image_brief_markdown = Some(source);
    }
    if let Some(corrections) = manifest.get("kid_corrections").and_then(Value::as_array) {
        for correction in corrections {
            if let (Some(id), Some(reason)) = (st(correction, "id"), st(correction, "why")) {
                project.exceptions.push(Exception {
                    line_id: format!("line:{id}"),
                    reason: reason.into(),
                    approved_by: "legacy import".into(),
                    code: Some("pronunciation".into()),
                });
            }
            if let (Some(role), Some(old), Some(new)) = (
                st(correction, "role"),
                st(correction, "old"),
                st(correction, "new"),
            ) {
                if let Some(cast) = project.cast.get_mut(role) {
                    cast.pronunciation.insert(old.into(), new.into());
                }
            }
        }
    }
    if !unresolved_assets.is_empty() {
        project
            .metadata
            .get_or_insert_with(EpisodeMetadata::default)
            .unresolved_assets = unresolved_assets;
    }
    timeline::resolve(&project).map_err(|e| json!(e))?;
    Ok(project)
}
fn parse_script(source: &str, id: &str) -> Result<Project, Value> {
    let mut project = Project {
        schema_version: 2,
        episode_id: id.to_owned(),
        ..Project::default()
    };
    let mut last = None::<String>;
    let mut number = 0;
    let mut directions = 0;
    for raw in source.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line
            .trim_start_matches("- ")
            .trim()
            .trim_start_matches("**");
        let anchor = last
            .as_ref()
            .map(|id| Anchor::CueEnd {
                cue: id.clone(),
                offset_ms: 0,
            })
            .unwrap_or(Anchor::Absolute { at_ms: 0 });
        if line.starts_with('[') && line.ends_with(']') {
            directions += 1;
            let cue_id = format!("direction:{directions:03}");
            let directive = &line[1..line.len() - 1];
            let (label, detail) = directive.split_once(':').unwrap_or((directive, ""));
            let kind = if label.eq_ignore_ascii_case("SFX") {
                CueKind::Sfx
            } else if label.eq_ignore_ascii_case("Musik") {
                CueKind::MusicBed
            } else {
                CueKind::Pause
            };
            project.cues.push(Cue {
                id: cue_id.clone(),
                kind,
                start: anchor,
                text: (!detail.trim().is_empty()).then(|| detail.trim().to_owned()),
                direction: Some(directive.into()),
                ..Cue::default()
            });
            last = Some(cue_id);
            continue;
        }
        let Some((label, text)) = line.split_once(':') else {
            continue;
        };
        let label = label.trim_end_matches('*').trim();
        let text = text.trim_start_matches('*').trim();
        if label.is_empty() || text.is_empty() || !label.chars().any(|c| c.is_alphabetic()) {
            continue;
        }
        let (speaker, direction) = if let Some((name, rest)) = label.split_once('(') {
            (
                name.trim(),
                Some(rest.trim_end_matches(')').trim().to_owned()),
            )
        } else {
            (label, None)
        };
        if !speaker
            .chars()
            .filter(|c| c.is_alphabetic())
            .all(|c| c.is_uppercase())
            && !speaker.to_lowercase().contains(" und ")
        {
            continue;
        }
        number += 1;
        let line_id = format!("line:{number:03}");
        project.cast.entry(speaker.into()).or_default();
        project.cues.push(Cue {
            id: line_id.clone(),
            kind: CueKind::Speech,
            start: anchor,
            speaker: Some(speaker.into()),
            text: Some(text.into()),
            direction,
            line_id: Some(line_id.clone()),
            placeholder: true,
            ..Cue::default()
        });
        last = Some(line_id);
    }
    if project.cues.is_empty() {
        return Err(err("script_empty", "No dialogue or directions recognized."));
    }
    Ok(project)
}
// Read explicit editorial hints as hints, not as proof of the correct speaker.
fn brief_role_notes(project: &Project) -> Vec<(String, String)> {
    let Some(brief) = project
        .metadata
        .as_ref()
        .and_then(|m| m.image_brief_markdown.as_deref())
    else {
        return Vec::new();
    };
    let mut notes = Vec::new();
    for line in brief.lines() {
        let lower = line.to_lowercase();
        if !lower.contains("zugeordnet")
            || !(lower.contains("falsch") || lower.contains("vermutlich"))
        {
            continue;
        }
        // The labels and digits are ASCII. Scan the original line rather than using
        // offsets into the lowercased string, which can differ for Unicode text.
        for (start, _) in line.match_indices(['Z', 'z']) {
            let tail = &line[start..];
            let Some(label) = tail.get(..5) else { continue };
            if !label.eq_ignore_ascii_case("zeile") {
                continue;
            }
            if start > 0
                && line[..start]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphanumeric)
            {
                continue;
            }
            let mut rest = &tail[5..];
            if rest.starts_with('n') || rest.starts_with('N') {
                rest = &rest[1..];
            }
            if rest.chars().next().is_some_and(char::is_alphabetic) {
                continue;
            }
            for token in rest
                .trim_start_matches(|c: char| c == ':' || c.is_whitespace())
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|s| !s.is_empty())
            {
                if token.eq_ignore_ascii_case("und") {
                    continue;
                }
                if !token.bytes().all(|c| c.is_ascii_digit()) {
                    break;
                }
                notes.push((token.to_string(), line.trim().to_string()));
            }
        }
    }
    notes
}

fn role_findings(project: &Project) -> Value {
    let cast: HashSet<_> = project.cast.keys().map(|s| s.to_lowercase()).collect();
    let brief_notes = brief_role_notes(project);
    let mut findings = Vec::new();
    let mut previous = None::<&str>;
    let mut direction = None::<&str>;
    for cue in &project.cues {
        if cue.kind != CueKind::Speech {
            direction = cue.direction.as_deref().or(cue.text.as_deref());
            continue;
        }
        let Some(speaker) = cue.speaker.as_deref() else {
            continue;
        };
        let id = cue.line_id.as_deref().unwrap_or(&cue.id);
        let allowed = |code: &str| {
            project
                .exceptions
                .iter()
                .any(|e| e.line_id == id && e.code.as_deref().is_none_or(|c| c == code))
        };
        if !allowed("role_note_in_brief") {
            for (note_id, note) in &brief_notes {
                let number = id.strip_prefix("line:").unwrap_or(id);
                if number == note_id
                    || (number.bytes().all(|b| b.is_ascii_digit())
                        && number.trim_start_matches('0') == note_id.trim_start_matches('0'))
                {
                    findings.push(json!({"id":id,"code":"role_note_in_brief","speaker":speaker,"source":"metadata.image_brief_markdown","note":note}));
                }
            }
        }
        let parts: Vec<_> = speaker
            .split(" und ")
            .map(|s| s.trim().to_lowercase())
            .collect();
        if !allowed("unknown_speaker")
            && !cast.is_empty()
            && parts.iter().any(|p| !cast.contains(p))
        {
            findings.push(json!({"id":id,"code":"unknown_speaker","speaker":speaker}));
        }
        if !allowed("consecutive_same_speaker")
            && previous == Some(speaker)
            && !speaker.to_lowercase().contains("erzähler")
        {
            findings.push(json!({"id":id,"code":"consecutive_same_speaker","speaker":speaker}));
        }
        if let Some(description) = cue.direction.as_deref().or(direction) {
            let lower = description.to_lowercase();
            let mentioned: Vec<_> = cast
                .iter()
                .filter(|name| lower.contains(name.as_str()))
                .collect();
            if !allowed("possible_direction_mismatch")
                && mentioned.len() == 1
                && !parts.contains(mentioned[0])
            {
                findings
                    .push(json!({"id":id,"code":"possible_direction_mismatch","speaker":speaker}));
            }
        }
        previous = Some(speaker);
        direction = None;
    }
    json!({"ok":true,"findings":findings,"count":findings.len()})
}
pub fn run(args: &[String]) -> Result<Value, Value> {
    if args.len() == 3 && args[0] == "check" && args[1] == "roles" {
        return Ok(role_findings(
            &load_project(Path::new(&args[2])).map_err(|e| json!(e))?,
        ));
    }
    let legacy = args
        .first()
        .is_some_and(|command| command == "import-legacy");
    if args.len() < 2 || !(legacy || args[0] == "import-skript") {
        return Err(err(
            "usage",
            "Usage: import-skript <file> | import-legacy <root> | import-legacy --manifest <file> --mix-meta <file> --scenes <file> [--srt <file>] [--assets-root <directory>] [--episode-id <id>]. Import options: --output <project.yaml> and --dry-run or --apply.",
        ));
    }
    let input = args.get(1).filter(|s| !s.starts_with("--")).map(Path::new);
    let mut options = LegacyOptions::default();
    let mut target = None::<PathBuf>;
    let mut apply = false;
    let mut dry = false;
    let mut i = if input.is_some() { 2 } else { 1 };
    while i < args.len() {
        let value = args.get(i + 1).filter(|v| !v.starts_with("--"));
        match args[i].as_str() {
            "--output" | "--manifest" | "--mix-meta" | "--scenes" | "--srt" | "--assets-root" => {
                let option = match args[i].as_str() {
                    "--output" => &mut target,
                    "--manifest" if legacy && input.is_none() => &mut options.manifest,
                    "--mix-meta" if legacy && input.is_none() => &mut options.mix_meta,
                    "--scenes" if legacy && input.is_none() => &mut options.scenes,
                    "--srt" if legacy && input.is_none() => &mut options.srt,
                    "--assets-root" if legacy && input.is_none() => &mut options.assets_root,
                    _ => {
                        return Err(err(
                            "usage",
                            "Explicit source options cannot be combined with a positional input.",
                        ));
                    }
                };
                let value = value
                    .filter(|_| option.is_none())
                    .ok_or_else(|| err("usage", "Missing or repeated import path option."))?;
                *option = Some(PathBuf::from(value));
                i += 2;
            }
            "--episode-id" if legacy && options.episode_id.is_none() => {
                options.episode_id = Some(
                    value
                        .filter(|id| !id.trim().is_empty() && !id.contains(['/', '\\', ':', '\0']))
                        .ok_or_else(|| err("usage", "--episode-id requires a nonempty name without path separators or drive prefixes."))?
                        .clone(),
                );
                i += 2;
            }
            "--apply" if !apply => {
                apply = true;
                i += 1
            }
            "--dry-run" if !dry => {
                dry = true;
                i += 1
            }
            _ => return Err(err("usage", "Invalid or repeated import option.")),
        }
    }
    if apply && dry {
        return Err(err("usage", "--apply and --dry-run cannot be combined."));
    }
    if input.is_none()
        && (!legacy
            || options.manifest.is_none()
            || options.mix_meta.is_none()
            || options.scenes.is_none())
    {
        return Err(err(
            "usage",
            "Provide a positional input or all three of --manifest, --mix-meta and --scenes for import-legacy.",
        ));
    }
    let target = target.unwrap_or_else(|| match input {
        Some(root) if legacy => root.join("episode.yaml"),
        Some(script) => script.with_extension("episode.yaml"),
        None => options
            .scenes
            .as_ref()
            .expect("explicit scenes argument")
            .with_file_name("episode.yaml"),
    });
    let parent = fs::canonicalize(
        target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )
    .map_err(|e| err("import_output_invalid", e))?;
    let project = if legacy {
        import_legacy(input, options, &parent)?
    } else {
        let input = input.expect("script argument");
        let source = fs::read_to_string(input).map_err(|e| err("import_read_failed", e))?;
        parse_script(&source, &episode_id(input))?
    };
    let timeline = timeline::resolve(&project).map_err(|e| json!(e))?;
    let bytes = match target
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("yaml" | "yml") => serde_yaml_ng::to_string(&project)
            .map_err(|e| err("import_serialize_failed", e))?
            .into_bytes(),
        Some("json") => {
            serde_json::to_vec_pretty(&project).map_err(|e| err("import_serialize_failed", e))?
        }
        _ => {
            return Err(err(
                "unsupported_project_format",
                "Output must use .yaml, .yml or .json.",
            ));
        }
    };
    let write = backup::create_or_same(&target, &bytes, !apply)?;
    let mut result = json!({
        "ok": true,
        "episode_id": project.episode_id,
        "cues": project.cues.len(),
        "scenes": project.scenes.len(),
        "total_duration_ms": timeline.total_duration_ms,
        "audio_duration_ms": timeline.audio_duration_ms,
        "output": write
    });
    if legacy {
        result["unresolved_assets"] = project
            .metadata
            .as_ref()
            .map_or_else(|| json!({}), |metadata| json!(metadata.unresolved_assets));
    }
    Ok(result)
}

#[cfg(test)]
mod path_tests {
    use super::*;

    fn asset_path(result: AssetResolution) -> Option<String> {
        match result {
            AssetResolution::Path(path) => Some(path),
            AssetResolution::Unavailable => None,
            AssetResolution::Ambiguous(_) => panic!("unexpected ambiguity"),
        }
    }
    #[test]
    fn relative_assets_do_not_resolve_against_process_cwd_or_escape_root() {
        let temporary = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temporary.path()).unwrap();
        assert_eq!(
            asset_path(resolve_asset("Cargo.toml", &[&root], &root, &[]).unwrap()).as_deref(),
            Some("Cargo.toml")
        );
        assert_eq!(
            asset_path(resolve_asset("../Cargo.toml", &[&root], &root, &[]).unwrap()),
            None
        );
        assert_eq!(
            asset_path(resolve_asset(r"\\server\share\sound.wav", &[&root], &root, &[]).unwrap()),
            None
        );
        fs::write(root.join("Cargo.toml"), b"inside").unwrap();
        assert_eq!(
            asset_path(resolve_asset("Cargo.toml", &[&root], &root, &[]).unwrap()).as_deref(),
            Some("Cargo.toml")
        );
    }
}
