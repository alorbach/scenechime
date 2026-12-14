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
    collections::HashSet,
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
            } else if ty.is_file() {
                files.push(entry.path());
            }
        }
    }
    files.sort();
    Ok(files)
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
fn safe_relative_file(root: &Path, relative: &Path) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    for component in relative.components() {
        match component {
            Component::Normal(part) => {
                path.push(part);
                let meta = fs::symlink_metadata(&path).ok()?;
                if meta.file_type().is_symlink() {
                    return None;
                }
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    if !path.is_file() {
        return None;
    }
    let canonical = fs::canonicalize(path).ok()?;
    canonical.starts_with(root).then_some(canonical)
}
fn resolve_asset(raw: &str, root: &Path, parent: &Path, files: &[PathBuf]) -> Option<String> {
    if raw.trim().is_empty() {
        return None;
    }
    let normalized = raw.replace('\\', "/");
    // Legacy projects may include absolute paths from another host. Do not query
    // UNC shares or permit parent traversal while considering those paths.
    if normalized.starts_with("//")
        && !(normalized.starts_with("//?/") && normalized.as_bytes().get(5) == Some(&b':'))
    {
        return None;
    }
    if normalized.split('/').any(|part| part == "..") {
        return None;
    }
    let parts: Vec<_> = normalized.split('/').filter(|s| !s.is_empty()).collect();
    let basename = *parts.last()?;
    let direct = Path::new(raw);
    if direct.is_absolute() {
        if direct.is_file() {
            return Some(relative_path(&fs::canonicalize(direct).ok()?, parent));
        }
    } else if !normalized.starts_with('/') {
        if let Some(joined) = safe_relative_file(root, Path::new(&normalized)) {
            return Some(relative_path(&joined, parent));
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
            (score, p)
        })
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    if let Some((score, first)) = candidates.first() {
        if candidates.get(1).is_none_or(|(other, _)| other < score) {
            return Some(relative_path(first, parent));
        }
    }
    Some(basename.to_owned())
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
fn import_legacy(root: &Path, parent: &Path) -> Result<Project, Value> {
    let root = fs::canonicalize(root).map_err(|e| err("import_read_failed", e))?;
    let files = collect_files(&root)?;
    let manifest = read_json(&unique_named(&files, "manifest.json")?)?;
    let mix = read_json(&unique_named(&files, "mix_meta.json")?)?;
    let chapter = manifest.get("chapter").and_then(Value::as_u64);
    let preferred_scene = chapter
        .and_then(|number| {
            let dir = format!("folge-{number:02}");
            files.iter().find(|p| {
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
    let scene_file = match preferred_scene {
        Some(p) => p,
        None => unique_named(&files, "scenes.json")?,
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
        episode_id: episode_id(&root),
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
        let raw = st(event, "file_mp3").or_else(|| st(event, "file"));
        let asset = raw.and_then(|p| resolve_asset(p, &root, parent, &files));
        let duration_ms = asset
            .as_ref()
            .and_then(|p| crate::probe::duration_ms(&parent.join(p)).ok())
            .unwrap_or_else(|| end.saturating_sub(*start).saturating_sub(pause));
        project.cues.push(Cue {
            id: format!("line:{id}"),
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
            asset: st(&mix, "day_song").and_then(|p| resolve_asset(p, &root, parent, &files)),
            placeholder: st(&mix, "day_song").is_none(),
            ..Cue::default()
        });
    }
    if let Some((start, end)) = parse_slot(mix.get("intro_slot"))? {
        let asset = st(&mix, "intro_song")
            .or_else(|| {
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
            })
            .and_then(|p| resolve_asset(p, &root, parent, &files));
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
            project.cues.push(Cue {
                id: format!("legacy.music.{i:03}"),
                kind: CueKind::MusicBed,
                start: at_time(start, song_end, song.is_some()),
                duration_ms: end - start,
                asset: st(m, "file").and_then(|p| resolve_asset(p, &root, parent, &files)),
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
            let asset = st(m, "clip").and_then(|p| resolve_asset(p, &root, parent, &files));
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
                id: format!("legacy.sfx.{i:03}"),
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
    let subtitle_files: Vec<_> = files
        .iter()
        .filter(|p| {
            p.extension()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("srt"))
        })
        .collect();
    let scene_dir = scene_file.parent().unwrap_or(&root);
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
    if subtitle.is_none() && !subtitle_files.is_empty() {
        return Err(err(
            "import_file_ambiguous",
            "Multiple subtitle files were found; keep the episode-named legacy sidecar.",
        ));
    }
    if let Some(subtitle) = subtitle {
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
            let image = st(scene, "image").and_then(|s| {
                let relative = scene_file
                    .parent()
                    .unwrap_or(&root)
                    .join("images")
                    .strip_prefix(&root)
                    .ok()
                    .map(|base| base.join(s));
                relative
                    .as_deref()
                    .and_then(|path| safe_relative_file(&root, path))
                    .map(|path| relative_path(&path, parent))
                    .or_else(|| resolve_asset(s, &root, parent, &files))
            });
            project.scenes.push(Scene {
                id: format!("legacy.scene.{i:03}"),
                at: SceneAnchor::Shorthand(at.into()),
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
    let source_briefs: Vec<_> = files
        .iter()
        .filter(|p| {
            p.file_name()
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
fn role_findings(project: &Project) -> Value {
    let cast: HashSet<_> = project.cast.keys().map(|s| s.to_lowercase()).collect();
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
    if args.len() < 2 || !matches!(args[0].as_str(), "import-skript" | "import-legacy") {
        return Err(err(
            "usage",
            "Usage: import-skript <file> | import-legacy <root> [--output <project.yaml>] [--apply] | check roles <project>.",
        ));
    }
    let input = Path::new(&args[1]);
    let mut target = None::<PathBuf>;
    let mut apply = false;
    let mut dry = false;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--output" if i + 1 < args.len() && target.is_none() => {
                target = Some(args[i + 1].clone().into());
                i += 2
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
    let target = target.unwrap_or_else(|| {
        if args[0] == "import-legacy" {
            input.join("episode.yaml")
        } else {
            input.with_extension("episode.yaml")
        }
    });
    let parent = fs::canonicalize(
        target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )
    .map_err(|e| err("import_output_invalid", e))?;
    let project = if args[0] == "import-legacy" {
        import_legacy(input, &parent)?
    } else {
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
    Ok(
        json!({"ok":true,"episode_id":project.episode_id,"cues":project.cues.len(),"scenes":project.scenes.len(),"total_duration_ms":timeline.total_duration_ms,"audio_duration_ms":timeline.audio_duration_ms,"output":write}),
    )
}

#[cfg(test)]
mod path_tests {
    use super::*;
    #[test]
    fn relative_assets_do_not_resolve_against_process_cwd_or_escape_root() {
        let temporary = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temporary.path()).unwrap();
        assert_eq!(
            resolve_asset("Cargo.toml", &root, &root, &[]).as_deref(),
            Some("Cargo.toml")
        );
        assert_eq!(resolve_asset("../Cargo.toml", &root, &root, &[]), None);
        assert_eq!(
            resolve_asset(r"\\server\share\sound.wav", &root, &root, &[]),
            None
        );
        fs::write(root.join("Cargo.toml"), b"inside").unwrap();
        assert_eq!(
            resolve_asset("Cargo.toml", &root, &root, &[]).as_deref(),
            Some("Cargo.toml")
        );
    }
}
