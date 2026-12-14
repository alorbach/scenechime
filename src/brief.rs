//! Image briefs and contact sheets for an episode.
use crate::{
    backup, load_project,
    model::{CueKind, Project},
    timeline::{self, Timeline},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
fn error(code: &'static str, message: impl ToString) -> Value {
    json!({"code":code,"message":message.to_string()})
}
#[derive(Clone, Serialize)]
struct Frame {
    id: String,
    start_ms: u64,
    anchor: String,
    image: Option<String>,
    characters: Vec<String>,
    prompt: Option<String>,
}
fn frames(project: &Project, timeline: &Timeline) -> Vec<Frame> {
    let mut result = Vec::new();
    for (scene, resolved) in project.scenes.iter().zip(&timeline.scenes) {
        result.push(Frame {
            id: scene.id.clone(),
            start_ms: resolved.start_ms,
            anchor: match &scene.at {
                crate::model::SceneAnchor::Shorthand(s) => s.clone(),
                crate::model::SceneAnchor::Full(a) => serde_json::to_string(a).unwrap_or_default(),
            },
            image: scene.image.clone(),
            characters: scene.characters.clone(),
            prompt: scene.prompt.clone(),
        });
    }
    for cue in project.cues.iter().filter(|c| c.kind == CueKind::Image) {
        if let Some(resolved) = timeline.cues.iter().find(|c| c.id == cue.id) {
            result.push(Frame {
                id: cue.id.clone(),
                start_ms: resolved.start_ms,
                anchor: serde_json::to_string(&cue.start).unwrap_or_default(),
                image: cue.asset.clone(),
                characters: vec![],
                prompt: cue.text.clone(),
            });
        }
    }
    result.sort_by_key(|s| s.start_ms);
    result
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

fn local_file(parent: &Path, source: &str) -> Result<PathBuf, Value> {
    if is_network_or_device_path(Path::new(source))
        || is_network_or_device_path(&parent.join(source))
    {
        return Err(error(
            "invalid_image",
            "Network and device paths are not supported.",
        ));
    }
    let p = parent.join(source);
    let meta =
        fs::metadata(&p).map_err(|_| error("missing_image", "Image is missing or unreadable."))?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(error("invalid_image", "Image must be a nonempty file."));
    }
    fs::canonicalize(p).map_err(|_| error("invalid_image", "Image is not accessible."))
}
fn image_dimensions(path: &Path) -> Result<(u64, u64), Value> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .map_err(|e| error("ffprobe_failed", e))?;
    if !output.status.success() {
        return Err(error(
            "invalid_image",
            "ffprobe could not inspect the image.",
        ));
    }
    let value: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| error("ffprobe_failed", "Invalid ffprobe output."))?;
    let stream = value
        .get("streams")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .ok_or_else(|| error("invalid_image", "No image stream."))?;
    let width = stream
        .get("width")
        .and_then(Value::as_u64)
        .filter(|x| *x > 0)
        .ok_or_else(|| error("invalid_image", "Image width is invalid."))?;
    let height = stream
        .get("height")
        .and_then(Value::as_u64)
        .filter(|x| *x > 0)
        .ok_or_else(|| error("invalid_image", "Image height is invalid."))?;
    Ok((width, height))
}
fn evaluate(
    project: &Project,
    timeline: &Timeline,
    parent: &Path,
    frames: &[Frame],
) -> (Vec<Value>, Vec<PathBuf>) {
    let mut warnings = Vec::new();
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    for (i, frame) in frames.iter().enumerate() {
        let end = frames
            .get(i + 1)
            .map(|f| f.start_ms)
            .unwrap_or(timeline.total_duration_ms.max(frame.start_ms));
        let duration = end.saturating_sub(frame.start_ms);
        let title = project
            .metadata
            .as_ref()
            .and_then(|m| m.title_card.as_ref())
            .is_some_and(|card| frame.start_ms < card.end_ms && end > card.start_ms);
        let song = timeline.cues.iter().any(|cue| {
            cue.kind == CueKind::Song && frame.start_ms < cue.end_ms && end > cue.start_ms
        });
        if !title && !song && duration > 0 && !(15000..=20000).contains(&duration) {
            warnings.push(json!({"id":frame.id,"code":if duration>30000{"image_hold_over_30s"}else if duration>20000{"image_hold_over_20s"}else{"image_hold_under_15s"},"duration_ms":duration}));
        }
        for name in &frame.characters {
            let known = project.cast.contains_key(name);
            if !known {
                warnings.push(json!({"id":frame.id,"code":"unknown_character","character":name}));
                continue;
            }
            let mentioned = timeline
                .cues
                .iter()
                .filter(|cue| {
                    cue.kind == CueKind::Speech
                        && cue.start_ms >= frame.start_ms
                        && cue.start_ms < end
                })
                .any(|cue| {
                    project
                        .cues
                        .iter()
                        .find(|c| c.id == cue.id)
                        .is_some_and(|c| {
                            c.speaker
                                .as_deref()
                                .is_some_and(|s| s.to_lowercase().contains(&name.to_lowercase()))
                                || c.text.as_deref().is_some_and(|s| {
                                    s.to_lowercase().contains(&name.to_lowercase())
                                })
                        })
                });
            if !mentioned {
                warnings.push(
                    json!({"id":frame.id,"code":"character_not_in_section","character":name}),
                );
            }
        }
        let Some(image) = &frame.image else {
            warnings.push(json!({"id":frame.id,"code":"missing_image"}));
            continue;
        };
        match local_file(parent, image) {
            Err(e) => warnings.push(json!({"id":frame.id,"code":e["code"]})),
            Ok(path) => {
                if !seen.insert(path.clone()) {
                    warnings.push(json!({"id":frame.id,"code":"duplicate_image"}));
                }
                match image_dimensions(&path) {
                    Ok((w, h)) => {
                        if w.saturating_mul(9) != h.saturating_mul(16) {
                            warnings.push(
                                json!({"id":frame.id,"code":"image_not_16_9","width":w,"height":h}),
                            );
                        }
                        if w < 1280 || h < 720 {
                            warnings.push(json!({"id":frame.id,"code":"image_too_small","width":w,"height":h}));
                        }
                        paths.push(path);
                    }
                    Err(e) => warnings.push(json!({"id":frame.id,"code":e["code"]})),
                }
            }
        }
    }
    (warnings, paths)
}
fn make_brief(project: &Project, frames: &[Frame]) -> String {
    let mut text = format!(
        "# Image brief — {}\n\n## Character rules\n\n",
        project.episode_id
    );
    for (name, c) in &project.cast {
        text.push_str(&format!("### {name}\n"));
        if let Some(v) = &c.look {
            text.push_str(&format!("- Appearance: {v}\n"));
        }
        if let Some(v) = &c.size {
            text.push_str(&format!("- Size: {v}\n"));
        }
        if let Some(v) = &c.reference_image {
            text.push_str(&format!("- Reference: {v}\n"));
        }
        for rule in &c.rules {
            text.push_str(&format!("- {rule}\n"));
        }
        text.push('\n');
    }
    text.push_str("## Scenes\n\n");
    for frame in frames {
        text.push_str(&format!(
            "### {} — {} ms\n- Anchor: {}\n",
            frame.id, frame.start_ms, frame.anchor
        ));
        if let Some(image) = &frame.image {
            text.push_str(&format!("- Image: {image}\n"));
        }
        if !frame.characters.is_empty() {
            text.push_str(&format!("- Characters: {}\n", frame.characters.join(", ")));
        }
        if let Some(prompt) = &frame.prompt {
            text.push_str(&format!("- Prompt: {prompt}\n"));
        }
        text.push('\n');
    }
    if let Some(source) = project
        .metadata
        .as_ref()
        .and_then(|m| m.image_brief_markdown.as_deref())
    {
        text.push_str("## Imported source brief\n\n");
        text.push_str(source);
        text.push('\n');
    }
    text
}
fn compact(warnings: &[Value], details: bool) -> Value {
    if details {
        json!(warnings)
    } else {
        json!(warnings.iter().take(5).collect::<Vec<_>>())
    }
}
fn parse_args(args: &[String]) -> Result<(&str, &Path, Option<PathBuf>, bool, bool), Value> {
    if args.len() < 2 || !matches!(args[0].as_str(), "brief" | "contact-sheet") {
        return Err(error(
            "usage",
            "Usage: brief|contact-sheet <project> [--output-dir <directory>] [--apply] [--details].",
        ));
    }
    let mut output = None;
    let mut apply = false;
    let mut dry = false;
    let mut details = false;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--output-dir" if i + 1 < args.len() && output.is_none() => {
                output = Some(PathBuf::from(&args[i + 1]));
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
            "--details" if !details => {
                details = true;
                i += 1
            }
            _ => return Err(error("usage", "Unknown or repeated option.")),
        }
    }
    if apply && dry {
        return Err(error("usage", "--apply and --dry-run cannot be combined."));
    }
    Ok((&args[0], Path::new(&args[1]), output, apply, details))
}
fn target_dir(project: &Path, output: Option<PathBuf>) -> PathBuf {
    let parent = project
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    output.unwrap_or_else(|| parent.join("scenechime-brief"))
}
fn identity(path: &Path) -> Result<PathBuf, Value> {
    if is_network_or_device_path(path) {
        return Err(error("output_conflict", "Network paths are not supported."));
    }
    if let Ok(p) = fs::canonicalize(path) {
        return Ok(p);
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| error("output_directory_failed", e))?
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::CurDir => {}
            other => normalized.push(other.as_os_str()),
        }
    }
    let mut ancestor = normalized.as_path();
    let mut tail = Vec::new();
    while !ancestor.exists() {
        let name = ancestor
            .file_name()
            .ok_or_else(|| error("output_directory_failed", "Invalid output directory."))?;
        tail.push(name.to_os_string());
        ancestor = ancestor
            .parent()
            .ok_or_else(|| error("output_directory_failed", "Invalid output directory."))?;
    }
    let mut result = fs::canonicalize(ancestor).map_err(|e| error("output_directory_failed", e))?;
    for name in tail.into_iter().rev() {
        result.push(name);
    }
    Ok(result)
}
fn check_outputs(
    project: &Project,
    project_path: &Path,
    frames: &[Frame],
    dir: &Path,
    names: &[&str],
) -> Result<(), Value> {
    let parent = project_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut protected = vec![identity(project_path)?];
    let mut sources: Vec<&str> = project
        .cues
        .iter()
        .filter_map(|cue| cue.asset.as_deref())
        .collect();
    sources.extend(frames.iter().filter_map(|frame| frame.image.as_deref()));
    for member in project.cast.values() {
        if let Some(source) = member.reference_image.as_deref() {
            sources.push(source);
        }
    }
    if let Some(meta) = &project.metadata {
        if let Some(source) = meta.cover.as_deref() {
            sources.push(source);
        }
        if let Some(source) = meta.title_song.as_deref() {
            sources.push(source);
        }
    }
    for source in sources {
        if !is_network_or_device_path(Path::new(source)) {
            protected.push(identity(&parent.join(source))?);
        }
    }
    for name in names {
        let target = dir.join(name);
        let candidate = identity(&target)?;
        if protected.contains(&candidate) {
            return Err(error(
                "output_conflict",
                "An image output would overwrite the project or a referenced input.",
            ));
        }
    }
    if names.contains(&"scenes.json") {
        let target = dir.join("scenes.json");
        if target.exists() {
            let data = fs::read(&target).map_err(|e| error("output_read_failed", e))?;
            let generated = serde_json::from_slice::<Value>(&data)
                .ok()
                .and_then(|v| {
                    v.get("generator")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .is_some_and(|s| s == "scenechime");
            if !generated {
                return Err(error(
                    "output_conflict",
                    "The destination scenes.json is not a SceneChime-generated output.",
                ));
            }
        }
    }
    Ok(())
}
fn planned(path: &Path, bytes: &[u8]) -> Result<Value, Value> {
    match fs::read(path) {
        Ok(old) => Ok(json!({"target":path,"changed":old!=bytes,"dry_run":true})),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(json!({"target":path,"changed":true,"dry_run":true}))
        }
        Err(e) => Err(error("output_read_failed", e)),
    }
}
fn write_output(path: &Path, bytes: &[u8], apply: bool) -> Result<Value, Value> {
    if apply {
        backup::write(path, bytes, false)
    } else {
        planned(path, bytes)
    }
}
fn safe_label(label: &str) -> String {
    label
        .chars()
        .take(60)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' ' | '@' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect()
}
fn contact_sheet(frames: &[Frame], paths: &[PathBuf]) -> Result<Vec<u8>, Value> {
    let temp = tempfile::tempdir().map_err(|e| error("contact_sheet_failed", e))?;
    let output = temp.path().join("sheet.jpg");
    let cols = 4usize;
    let rows = frames.len().div_ceil(cols);
    let mut command = Command::new("ffmpeg");
    command.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
    for p in paths {
        command.arg("-i").arg(p);
    }
    let windows_font =
        std::env::var_os("WINDIR").map(|dir| PathBuf::from(dir).join("Fonts").join("arial.ttf"));
    let candidates = [
        windows_font,
        Some(PathBuf::from(
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        )),
        Some(PathBuf::from(
            "/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf",
        )),
        Some(PathBuf::from(
            "/System/Library/Fonts/Supplemental/Arial.ttf",
        )),
    ];
    let font = candidates
        .into_iter()
        .flatten()
        .find(|p| p.is_file())
        .ok_or_else(|| {
            error(
                "font_unavailable",
                "Install a system TrueType font to create a labeled contact sheet.",
            )
        })?;
    fs::copy(font, temp.path().join("font.ttf")).map_err(|e| error("font_unavailable", e))?;
    command.current_dir(temp.path());
    let mut filter = String::new();
    for (i, frame) in frames.iter().enumerate() {
        let label = safe_label(&format!(
            "{} @ {} ms {}",
            frame.id, frame.start_ms, frame.anchor
        ));
        filter.push_str(&format!("[{i}:v]scale=320:180:force_original_aspect_ratio=decrease,pad=320:210:(ow-iw)/2:0:black,drawtext=fontfile='font.ttf':text='{label}':expansion=none:fontsize=14:fontcolor=white:x=4:y=184[v{i}];"));
    }
    if frames.len() == 1 {
        filter.push_str("[v0]null[out]");
    } else {
        for i in 0..frames.len() {
            filter.push_str(&format!("[v{i}]"));
        }
        let layout = (0..frames.len())
            .map(|i| format!("{}_{}", (i % cols) * 320, (i / cols) * 210))
            .collect::<Vec<_>>()
            .join("|");
        filter.push_str(&format!(
            "xstack=inputs={}:layout={}:fill=black[out]",
            frames.len(),
            layout
        ));
    }
    if rows == 0 {
        return Err(error("no_images", "No scenes with images found."));
    }
    let result = command
        .arg("-filter_complex")
        .arg(filter)
        .args(["-map", "[out]", "-frames:v", "1", "-q:v", "2", "-y"])
        .arg(&output)
        .output()
        .map_err(|e| error("ffmpeg_failed", e))?;
    if !result.status.success() {
        return Err(error(
            "contact_sheet_failed",
            "ffmpeg could not generate the contact sheet.",
        ));
    }
    fs::read(output).map_err(|e| error("contact_sheet_failed", e))
}
pub fn run(args: &[String]) -> Result<Value, Value> {
    let (command, path, output, apply, details) = parse_args(args)?;
    let project = load_project(path).map_err(|e| json!(e))?;
    let timeline = timeline::resolve(&project).map_err(|e| json!(e))?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let frames = frames(&project, &timeline);
    let (warnings, paths) = evaluate(&project, &timeline, parent, &frames);
    let dir = target_dir(path, output);
    let output_names: &[&str] = if command == "brief" {
        &["bildauftrag.md", "scenes.json", "redo.json"]
    } else {
        &["contact-sheet.jpg"]
    };
    check_outputs(&project, path, &frames, &dir, output_names)?;
    if apply {
        fs::create_dir_all(&dir).map_err(|e| error("output_directory_failed", e))?;
    }
    if command == "brief" {
        let brief = make_brief(&project, &frames);
        let scene_data =
            serde_json::to_vec_pretty(&json!({"generator":"scenechime","scenes":frames}))
                .map_err(|e| error("serialize_failed", e))?;
        let redo = serde_json::to_vec_pretty(&json!({"issues":warnings}))
            .map_err(|e| error("serialize_failed", e))?;
        let targets = [
            ("bildauftrag.md", brief.as_bytes()),
            ("scenes.json", scene_data.as_slice()),
            ("redo.json", redo.as_slice()),
        ];
        let mut writes = Vec::new();
        for (name, bytes) in targets {
            writes.push(write_output(&dir.join(name), bytes, apply)?);
        }
        Ok(
            json!({"ok":true,"scenes":frames.len(),"warning_count":warnings.len(),"warnings":compact(&warnings,details),"truncated":!details&&warnings.len()>5,"outputs":writes}),
        )
    } else {
        if frames.is_empty() {
            return Err(error("no_images", "No scenes with images found."));
        }
        if paths.len() != frames.len() {
            return Err(
                json!({"code":"images_incomplete","message":"Every scene needs a readable image for a contact sheet.","warnings":compact(&warnings,details),"warning_count":warnings.len()}),
            );
        }
        let target = dir.join("contact-sheet.jpg");
        let write = if apply {
            let bytes = contact_sheet(&frames, &paths)?;
            write_output(&target, &bytes, true)?
        } else {
            json!({"target":target,"changed":true,"dry_run":true})
        };
        Ok(
            json!({"ok":true,"images":frames.len(),"warning_count":warnings.len(),"warnings":compact(&warnings,details),"truncated":!details&&warnings.len()>5,"output":write}),
        )
    }
}
