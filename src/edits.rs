//! Agent-facing editing, song comparison, alignment and take reuse.
use crate::{
    ProjectFormat, backup,
    model::{Anchor, CueKind, Exception, Project},
    probe, replacement, timeline,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn err(code: &'static str, message: impl ToString) -> Value {
    json!({"code":code,"message":message.to_string()})
}
#[cfg(windows)]
fn is_network_or_device(path: &Path) -> bool {
    let value = path.to_string_lossy().replace('/', "\\");
    if !value.starts_with("\\\\") {
        return false;
    }
    if let Some(rest) = value.strip_prefix("\\\\?\\") {
        let bytes = rest.as_bytes();
        return !(bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\');
    }
    true
}
fn read(path: &Path) -> Result<(ProjectFormat, Vec<u8>, Project), Value> {
    #[cfg(windows)]
    if is_network_or_device(path) {
        return Err(err(
            "project_file_invalid",
            "Network and device paths are not supported.",
        ));
    }
    let meta = fs::symlink_metadata(path).map_err(|e| err("project_read_failed", e))?;
    if !meta.is_file() {
        return Err(err(
            "project_file_invalid",
            "Project must be a regular file.",
        ));
    }
    let bytes = fs::read(path).map_err(|e| err("project_read_failed", e))?;
    let text = std::str::from_utf8(&bytes).map_err(|e| err("project_parse_failed", e))?;
    let format = ProjectFormat::from_path(path).map_err(|e| json!(e))?;
    let project = format.parse(text).map_err(|e| json!(e))?;
    timeline::resolve(&project).map_err(|e| json!(e))?;
    Ok((format, bytes, project))
}
fn save(
    path: &Path,
    format: ProjectFormat,
    original: &[u8],
    p: &Project,
    dry: bool,
) -> Result<Value, Value> {
    timeline::resolve(p).map_err(|e| json!(e))?;
    let text = match format {
        ProjectFormat::Json => serde_json::to_string_pretty(p)
            .map(|s| s + "\n")
            .map_err(|e| e.to_string()),
        ProjectFormat::Yaml => serde_yaml_ng::to_string(p).map_err(|e| e.to_string()),
    }
    .map_err(|e| err("serialize_failed", e))?;
    let parsed = format.parse(&text).map_err(|e| json!(e))?;
    if json!(parsed) != json!(p) {
        return Err(err(
            "serialize_failed",
            "Serialized project differs from the intended project.",
        ));
    }
    backup::write_if_current(path, original, text.as_bytes(), dry)
}
fn local(path: &Path) -> Result<PathBuf, Value> {
    #[cfg(windows)]
    if is_network_or_device(path) {
        return Err(err(
            "audio_file_invalid",
            "Network and device paths are not supported.",
        ));
    }
    let p = fs::canonicalize(path).map_err(|e| err("audio_file_invalid", e))?;
    if !p.is_file() {
        return Err(err("audio_file_invalid", "Expected a local regular file."));
    }
    #[cfg(windows)]
    if p.to_string_lossy()
        .to_ascii_lowercase()
        .starts_with(r"\\?\unc\")
    {
        return Err(err(
            "audio_file_invalid",
            "Network paths are not supported.",
        ));
    }
    Ok(p)
}
fn asset_path(project: &Path, asset: &str) -> Result<PathBuf, Value> {
    local(&project.parent().unwrap_or(Path::new(".")).join(asset))
}
fn asset_string(project: &Path, file: &Path) -> Result<String, Value> {
    let directory = fs::canonicalize(
        project
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )
    .map_err(|e| err("path_invalid", e))?;
    let p = file.strip_prefix(&directory).unwrap_or(file);
    p.to_str()
        .map(|s| s.replace('\\', "/"))
        .ok_or_else(|| err("path_invalid", "Asset path must be UTF-8."))
}
fn option(args: &[String], name: &str) -> Result<Option<String>, Value> {
    let found: Vec<_> = args
        .iter()
        .enumerate()
        .filter(|(_, v)| v.as_str() == name)
        .collect();
    if found.len() > 1 {
        return Err(err("usage", format!("Repeated option {name}")));
    }
    match found.first() {
        None => Ok(None),
        Some((i, _)) => args
            .get(i + 1)
            .filter(|v| !v.starts_with("--"))
            .cloned()
            .map(Some)
            .ok_or_else(|| err("usage", format!("Missing value for {name}"))),
    }
}
fn flags(args: &[String], names: &[&str], switches: &[&str]) -> Result<bool, Value> {
    let mut i = 0;
    let mut apply = false;
    let mut dry = false;
    while i < args.len() {
        let s = args[i].as_str();
        if names.contains(&s) {
            if i + 1 >= args.len() || args[i + 1].starts_with("--") {
                return Err(err("usage", format!("Missing value for {s}")));
            }
            i += 2;
        } else if switches.contains(&s) {
            if s == "--apply" {
                if apply {
                    return Err(err("usage", "Repeated --apply"));
                }
                apply = true;
            }
            if s == "--dry-run" {
                if dry {
                    return Err(err("usage", "Repeated --dry-run"));
                }
                dry = true;
            }
            i += 1;
        } else {
            return Err(err("usage", format!("Unknown argument {s}")));
        }
    }
    if apply && dry {
        return Err(err("usage", "Choose --apply or --dry-run."));
    }
    Ok(!apply)
}
fn find_cue(p: &Project, id: &str, kind: CueKind) -> Result<usize, Value> {
    let i = if let Some(i) = p.cues.iter().position(|c| c.id == id) {
        i
    } else {
        let ids: Vec<_> = p
            .cues
            .iter()
            .enumerate()
            .filter(|(_, c)| c.line_id.as_deref() == Some(id))
            .map(|(i, _)| i)
            .collect();
        if ids.len() > 1 {
            return Err(err(
                "ambiguous_line",
                "Line ID identifies more than one cue.",
            ));
        }
        *ids.first()
            .ok_or_else(|| err("unknown_cue", format!("No cue {id:?}")))?
    };
    if p.cues[i].kind != kind {
        return Err(err("invalid_cue_kind", "Cue has the wrong kind."));
    }
    Ok(i)
}
fn diff(old: &Project, new: &Project, id: &str) -> Result<Value, Value> {
    let a = timeline::resolve(old).map_err(|e| json!(e))?;
    let b = timeline::resolve(new).map_err(|e| json!(e))?;
    let x = old.cues.iter().find(|c| c.id == id).unwrap();
    let y = new.cues.iter().find(|c| c.id == id).unwrap();
    let shifted:Vec<_>=a.cues.iter().zip(&b.cues).filter(|(x,y)|x.start_ms!=y.start_ms).map(|(x,y)|json!({"id":x.id,"old_start_ms":x.start_ms,"new_start_ms":y.start_ms,"delta_ms":i128::from(y.start_ms)-i128::from(x.start_ms)})).chain(a.scenes.iter().zip(&b.scenes).filter(|(x,y)|x.start_ms!=y.start_ms).map(|(x,y)|json!({"id":x.id,"old_start_ms":x.start_ms,"new_start_ms":y.start_ms,"delta_ms":i128::from(y.start_ms)-i128::from(x.start_ms)}))).collect();
    Ok(
        json!({"id":id,"old_duration_ms":x.duration_ms,"new_duration_ms":y.duration_ms,"delta_ms":i128::from(y.duration_ms)-i128::from(x.duration_ms),"old_total_ms":a.total_duration_ms,"new_total_ms":b.total_duration_ms,"shifted":shifted}),
    )
}
fn word_dependent(p: &Project, id: &str) -> bool {
    p.cues
        .iter()
        .any(|c| matches!(&c.start,Anchor::Word{cue,..} if cue==id))
        || p.scenes.iter().any(
            |s| matches!(&s.at,crate::model::SceneAnchor::Full(Anchor::Word{cue,..}) if cue==id),
        )
}
fn wav(path: &Path) -> Result<Value, Value> {
    if !path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("wav"))
    {
        return Err(err("wav_required", "Song file must have a .wav extension."));
    }
    let path = local(path)?;
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            "wav",
            "-show_entries",
            "stream=codec_type,sample_rate,channels:format=format_name",
            "-of",
            "json",
            "-i",
        ])
        .arg(&path)
        .output()
        .map_err(|e| err("ffprobe_start_failed", e))?;
    if !output.status.success() {
        return Err(err("ffprobe_failed", "Could not inspect WAV file."));
    }
    let v: Value =
        serde_json::from_slice(&output.stdout).map_err(|e| err("probe_invalid_output", e))?;
    if v["format"]["format_name"] != "wav" {
        return Err(err("wav_required", "File is not WAV."));
    }
    let streams = v["streams"]
        .as_array()
        .ok_or_else(|| err("probe_invalid_output", "Missing streams."))?;
    let audio: Vec<_> = streams
        .iter()
        .filter(|v| v["codec_type"] == "audio")
        .collect();
    if audio.len() != 1 || streams.len() != 1 {
        return Err(err("wav_invalid", "Expected exactly one audio stream."));
    }
    let channels = audio[0]["channels"]
        .as_u64()
        .ok_or_else(|| err("wav_invalid", "Missing channel count."))?;
    if channels != 1 && channels != 2 {
        return Err(err("wav_invalid", "Expected mono or stereo WAV."));
    }
    let sample_rate = audio[0]["sample_rate"]
        .as_str()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| err("wav_invalid", "Missing sample rate."))?;
    let duration = probe::duration_ms(&path).map_err(|e| json!(e))?;
    Ok(json!({"path":path,"duration_ms":duration,"sample_rate":sample_rate,"channels":channels}))
}

fn compare(args: &[String]) -> Result<Value, Value> {
    if args.len() < 4 {
        return Err(err(
            "usage",
            "plan <project> --compare-songs <a.wav> <b.wav> [--song <id>]",
        ));
    }
    let path = Path::new(&args[0]);
    if args[1] != "--compare-songs" {
        return Err(err("usage", "Expected --compare-songs."));
    }
    flags(&args[4..], &["--song"], &["--dry-run"])?;
    let (_, _, p) = read(path)?;
    let songs: Vec<_> = p.cues.iter().filter(|c| c.kind == CueKind::Song).collect();
    let selected = option(&args[4..], "--song")?;
    let song = match selected {
        Some(id) => {
            let i = find_cue(&p, &id, CueKind::Song)?;
            &p.cues[i]
        }
        None if songs.len() == 1 => songs[0],
        _ => return Err(err("ambiguous_song", "Use --song to select the song cue.")),
    };
    let mut candidates = Vec::new();
    for input in [&args[2], &args[3]] {
        let meta = wav(Path::new(input))?;
        let duration = meta["duration_ms"].as_u64().unwrap();
        let mut warnings = Vec::new();
        if duration > song.duration_ms.saturating_mul(2) {
            warnings.push("duration_exceeds_twice_planned");
        }
        if meta["sample_rate"].as_u64().unwrap() < 22050 {
            warnings.push("low_sample_rate");
        }
        let plan =
            match replacement::plan_replacement(&p, &song.id, duration) {
                Ok(plan) => {
                    let mut next = p.clone();
                    let i = find_cue(&next, &song.id, CueKind::Song)?;
                    next.cues[i].duration_ms = duration;
                    next.cues[i].word_marks_ms.clear();
                    let resolved = timeline::resolve(&next).map_err(|e| json!(e))?;
                    let end = resolved
                        .cues
                        .iter()
                        .find(|c| c.id == song.id)
                        .unwrap()
                        .end_ms;
                    if resolved
                        .cues
                        .iter()
                        .any(|c| c.kind == CueKind::Image && c.start_ms > end)
                        || resolved.scenes.iter().any(|s| s.start_ms > end)
                    {
                        warnings.push("image_after_song_end");
                    }
                    if resolved.cues.iter().any(|c| {
                        c.kind == CueKind::Image && c.start_ms > resolved.audio_duration_ms
                    }) || resolved
                        .scenes
                        .iter()
                        .any(|s| s.start_ms > resolved.audio_duration_ms)
                    {
                        warnings.push("image_after_audio_end");
                    }
                    json!({"available":true,"details":plan})
                }
                Err(e) => json!({"available":false,"error":e}),
            };
        candidates.push(json!({"audio":meta,"plan":plan,"warnings":warnings}));
    }
    Ok(json!({"song_id":song.id,"candidates":candidates,"dry_run":true}))
}
fn normalized(word: &str) -> String {
    word.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
fn alignment(args: &[String]) -> Result<Value, Value> {
    if args.len() < 2 {
        return Err(err(
            "usage",
            "song align-words <project> <song-id> --words <whisper.json> [--audio <file>] [--apply]",
        ));
    }
    let path = Path::new(&args[0]);
    let id = &args[1];
    let opts = &args[2..];
    let dry = flags(opts, &["--words", "--audio"], &["--apply", "--dry-run"])?;
    let words_file =
        option(opts, "--words")?.ok_or_else(|| err("usage", "--words is required."))?;
    let audio = option(opts, "--audio")?;
    let (format, original, p) = read(path)?;
    let mut next = p.clone();
    let idx = find_cue(&next, id, CueKind::Song)?;
    let text = next.cues[idx]
        .text
        .clone()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            err(
                "lyrics_required",
                "Song cue needs lyrics in text to report alignment coverage.",
            )
        })?;
    if let Some(audio) = audio {
        let file = local(Path::new(&audio))?;
        let meta = wav(&file)?;
        next.cues[idx].duration_ms = meta["duration_ms"].as_u64().unwrap();
        next.cues[idx].asset = Some(asset_string(path, &file)?);
        next.cues[idx].placeholder = false;
    }
    let words_path = local(Path::new(&words_file))?;
    let data = fs::read(&words_path).map_err(|e| err("words_read_failed", e))?;
    if data.len() > 16 * 1024 * 1024 {
        return Err(err("words_invalid", "Word file is too large."));
    }
    let doc: Value = serde_json::from_slice(&data).map_err(|e| err("words_invalid", e))?;
    let words = doc["words"]
        .as_array()
        .ok_or_else(|| err("words_invalid", "Expected a words array."))?;
    let lyrics: Vec<_> = text
        .split_whitespace()
        .map(normalized)
        .filter(|s| !s.is_empty())
        .collect();
    if lyrics.is_empty() {
        return Err(err("lyrics_required", "Song text contains no words."));
    }
    let mut index = 0usize;
    let mut matched = 0usize;
    let mut marks = BTreeMap::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut last = 0u64;
    let mut first = true;
    for item in words {
        let word = item["word"]
            .as_str()
            .map(normalized)
            .filter(|w| !w.is_empty())
            .ok_or_else(|| err("words_invalid", "Every word needs nonempty text."))?;
        let start = item["start"]
            .as_f64()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .ok_or_else(|| err("words_invalid", "Invalid word start."))?;
        let end = item["end"]
            .as_f64()
            .filter(|v| v.is_finite() && *v >= start)
            .ok_or_else(|| err("words_invalid", "Invalid word end."))?;
        if end * 1000.0 > next.cues[idx].duration_ms as f64 + 0.5 {
            return Err(err("words_invalid", "Word extends past audio duration."));
        }
        let ms = (start * 1000.0).round() as u64;
        if !first && ms < last {
            return Err(err(
                "words_invalid",
                "Word timestamps must be chronological.",
            ));
        }
        first = false;
        last = ms;
        if let Some(offset) = lyrics[index..].iter().position(|lyric| lyric == &word) {
            index += offset;
            matched += 1;
            let count = counts.entry(word.clone()).or_default();
            *count += 1;
            let key = if *count == 1 {
                word
            } else {
                format!("{}#{}", word, count)
            };
            marks.insert(key, ms);
            index += 1;
        }
    }
    if matched == 0 {
        return Err(err("alignment_no_matches", "No words matched the lyrics."));
    }
    next.cues[idx].word_marks_ms = marks;
    let plan = diff(&p, &next, &p.cues[idx].id)?;
    let write = save(path, format, &original, &next, dry)?;
    Ok(
        json!({"plan":plan,"matched_words":matched,"total_words":lyrics.len(),"matched_fraction":matched as f64/lyrics.len() as f64,"word_marks_ms":next.cues[idx].word_marks_ms,"write":write,"warnings":["automatic_alignment_requires_listening_review"]}),
    )
}

fn line_replace(args: &[String]) -> Result<Value, Value> {
    if args.len() < 3 {
        return Err(err(
            "usage",
            "line replace <project> <line> <audio> [--apply]",
        ));
    }
    let path = Path::new(&args[0]);
    let dry = flags(&args[3..], &[], &["--apply", "--dry-run"])?;
    let (format, original, p) = read(path)?;
    let mut next = p.clone();
    let idx = find_cue(&next, &args[1], CueKind::Speech)?;
    if word_dependent(&p, &p.cues[idx].id) {
        return Err(err(
            "replacement_word_marks_required",
            "Replacement requires fresh marks for dependent word anchors.",
        ));
    }
    let file = local(Path::new(&args[2]))?;
    let duration = probe::duration_ms(&file).map_err(|e| json!(e))?;
    next.cues[idx].duration_ms = duration;
    next.cues[idx].asset = Some(asset_string(path, &file)?);
    next.cues[idx].word_marks_ms.clear();
    next.cues[idx].placeholder = false;
    next.cues[idx].source = None;
    let plan = diff(&p, &next, &p.cues[idx].id)?;
    let write = save(path, format, &original, &next, dry)?;
    Ok(json!({"plan":plan,"write":write}))
}
fn exception(p: &mut Project, line: String, code: &str, reason: String, approved_by: String) {
    if p.exceptions.iter().any(|entry| {
        entry.line_id == line
            && entry.code.as_deref() == Some(code)
            && entry.reason == reason
            && entry.approved_by == approved_by
    }) {
        return;
    }
    p.exceptions.push(Exception {
        line_id: line,
        reason,
        approved_by,
        code: Some(code.into()),
    });
}
fn required(args: &[String], name: &str) -> Result<String, Value> {
    option(args, name)?
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| err("usage", format!("{name} is required and cannot be empty.")))
}
fn retarget(args: &[String]) -> Result<Value, Value> {
    if args.len() < 3 {
        return Err(err(
            "usage",
            "line retarget-speaker <project> <line> <speaker> --reason <text> --approved-by <name> [--apply]",
        ));
    }
    let path = Path::new(&args[0]);
    let opts = &args[3..];
    let dry = flags(
        opts,
        &["--reason", "--approved-by"],
        &["--apply", "--dry-run"],
    )?;
    let reason = required(opts, "--reason")?;
    let approved = required(opts, "--approved-by")?;
    let (format, original, p) = read(path)?;
    let mut next = p.clone();
    let idx = find_cue(&next, &args[1], CueKind::Speech)?;
    if !next.cast.contains_key(&args[2]) {
        return Err(err(
            "unknown_speaker",
            "New speaker must exist in the cast.",
        ));
    }
    let old = next.cues[idx].speaker.clone();
    next.cues[idx].speaker = Some(args[2].clone());
    let line = next.cues[idx]
        .line_id
        .clone()
        .unwrap_or_else(|| next.cues[idx].id.clone());
    exception(
        &mut next,
        line,
        "speaker_retarget",
        reason.clone(),
        approved.clone(),
    );
    let write = save(path, format, &original, &next, dry)?;
    Ok(
        json!({"cue_id":p.cues[idx].id,"old_speaker":old,"new_speaker":args[2],"reason":reason,"approved_by":approved,"write":write}),
    )
}
fn compatible(target: &Project, source: &Project, a: usize, b: usize) -> Result<(), Value> {
    let x = &target.cues[a];
    let y = &source.cues[b];
    if x.speaker.is_none() || x.speaker != y.speaker {
        return Err(err(
            "speaker_mismatch",
            "Source and target must have the same speaker.",
        ));
    }
    let speaker = x.speaker.as_ref().unwrap();
    if let (Some(a), Some(b)) = (target.cast.get(speaker), source.cast.get(speaker)) {
        if a.voice_id != b.voice_id
            || a.provider != b.provider
            || a.model != b.model
            || json!(a.settings) != json!(b.settings)
        {
            return Err(err(
                "voice_mismatch",
                "Source and target voice configurations differ.",
            ));
        }
    }
    let series = target
        .metadata
        .as_ref()
        .and_then(|m| m.series.as_deref())
        .filter(|s| !s.trim().is_empty());
    if series.is_none() || series != source.metadata.as_ref().and_then(|m| m.series.as_deref()) {
        return Err(err(
            "series_mismatch",
            "Source and target must identify the same series.",
        ));
    }
    Ok(())
}
fn same_text(a: &str, b: &str) -> bool {
    a.split_whitespace()
        .map(normalized)
        .filter(|s| !s.is_empty())
        .eq(b
            .split_whitespace()
            .map(normalized)
            .filter(|s| !s.is_empty()))
}
fn reuse_find(args: &[String]) -> Result<Value, Value> {
    if args.is_empty() {
        return Err(err("usage", "reuse find <project> [--line <id>]"));
    }
    let path = Path::new(&args[0]);
    flags(&args[1..], &["--line"], &["--dry-run"])?;
    let filter = option(&args[1..], "--line")?;
    let (_, _, p) = read(path)?;
    let target_file = fs::canonicalize(path).map_err(|e| err("project_read_failed", e))?;
    let root = target_file.parent().unwrap();
    let mut files = Vec::new();
    for item in fs::read_dir(root).map_err(|e| err("series_read_failed", e))? {
        let entry = item.map_err(|e| err("series_read_failed", e))?;
        let ty = entry
            .file_type()
            .map_err(|e| err("series_read_failed", e))?;
        if ty.is_file() {
            files.push(entry.path());
        } else if ty.is_dir() {
            for child in fs::read_dir(entry.path()).map_err(|e| err("series_read_failed", e))? {
                let child = child.map_err(|e| err("series_read_failed", e))?;
                if child
                    .file_type()
                    .map_err(|e| err("series_read_failed", e))?
                    .is_file()
                {
                    files.push(child.path());
                }
            }
        }
        if files.len() > 10000 {
            return Err(err(
                "series_too_large",
                "Series search is limited to 10000 files.",
            ));
        }
    }
    files.sort();
    let mut matches = Vec::new();
    for file in files {
        if file == target_file
            || !file
                .extension()
                .and_then(|v| v.to_str())
                .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "yaml" | "yml" | "json"))
        {
            continue;
        }
        let Ok((_, _, source)) = read(&file) else {
            continue;
        };
        for (i, cue) in p.cues.iter().enumerate() {
            if cue.kind != CueKind::Speech
                || filter
                    .as_ref()
                    .is_some_and(|id| id != &cue.id && cue.line_id.as_ref() != Some(id))
            {
                continue;
            }
            let Some(text) = cue.text.as_deref().filter(|s| !s.trim().is_empty()) else {
                continue;
            };
            for (j, other) in source.cues.iter().enumerate() {
                if other.kind != CueKind::Speech
                    || other.placeholder
                    || other.asset.is_none()
                    || !other.text.as_deref().is_some_and(|s| same_text(text, s))
                    || compatible(&p, &source, i, j).is_err()
                {
                    continue;
                }
                if asset_path(&file, other.asset.as_ref().unwrap()).is_err() {
                    continue;
                }
                matches.push(json!({"line":cue.id,"source_project":file,"source_episode":source.episode_id,"source_line":other.id,"speaker":cue.speaker}));
            }
        }
    }
    Ok(json!({"episode_id":p.episode_id,"matches":matches,"search_scope":root}))
}

fn reuse_apply(args: &[String]) -> Result<Value, Value> {
    if args.len() < 4 {
        return Err(err(
            "usage",
            "reuse apply <project> <line> <source-project> <source-line> --reason <text> --approved-by <name> [--start-word <key> --end-word <key>] [--apply]",
        ));
    }
    let target = Path::new(&args[0]);
    let source_path = Path::new(&args[2]);
    let opts = &args[4..];
    let dry = flags(
        opts,
        &["--reason", "--approved-by", "--start-word", "--end-word"],
        &["--apply", "--dry-run"],
    )?;
    let reason = required(opts, "--reason")?;
    let approved = required(opts, "--approved-by")?;
    let first = option(opts, "--start-word")?;
    let last = option(opts, "--end-word")?;
    if first.is_some() != last.is_some() {
        return Err(err("usage", "Specify both --start-word and --end-word."));
    }
    let (format, original, p) = read(target)?;
    let (_, _, source) = read(source_path)?;
    let idx = find_cue(&p, &args[1], CueKind::Speech)?;
    let src = find_cue(&source, &args[3], CueKind::Speech)?;
    compatible(&p, &source, idx, src)?;
    let cue = &source.cues[src];
    if cue.placeholder {
        return Err(err("source_unavailable", "Source is a placeholder."));
    }
    let file = asset_path(
        source_path,
        cue.asset
            .as_deref()
            .ok_or_else(|| err("source_unavailable", "Source has no audio asset."))?,
    )?;
    let duration = probe::duration_ms(&file).map_err(|e| json!(e))?;
    if duration != cue.duration_ms {
        return Err(err(
            "source_duration_mismatch",
            "Source duration differs from its declared duration.",
        ));
    }
    let mut next = p.clone();
    let mut asset = file.clone();
    let mut selected_marks = cue.word_marks_ms.clone();
    let mut range = None;
    if let (Some(first), Some(last)) = (first, last) {
        let mut ordered: Vec<_> = cue
            .word_marks_ms
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        ordered.sort_by_key(|(_, time)| *time);
        let a = ordered
            .iter()
            .position(|(k, _)| k == &first)
            .ok_or_else(|| err("unknown_word", "Start word mark not found."))?;
        let b = ordered
            .iter()
            .position(|(k, _)| k == &last)
            .ok_or_else(|| err("unknown_word", "End word mark not found."))?;
        if a > b {
            return Err(err("invalid_trim", "End word precedes start word."));
        }
        let start = ordered[a].1;
        let end = ordered.get(b + 1).map(|(_, t)| *t).unwrap_or(duration);
        if end <= start || end > duration {
            return Err(err("invalid_trim", "Word range has an invalid duration."));
        }
        let phrase = ordered[a..=b]
            .iter()
            .map(|(k, _)| k.split('#').next().unwrap_or(k))
            .collect::<Vec<_>>()
            .join(" ");
        if !p.cues[idx]
            .text
            .as_deref()
            .is_some_and(|s| same_text(s, &phrase))
        {
            return Err(err(
                "text_mismatch",
                "Target text must match the selected source words.",
            ));
        }
        selected_marks = ordered[a..=b]
            .iter()
            .map(|(k, v)| (k.clone(), *v - start))
            .collect();
        let mut hash = 0xcbf29ce484222325u64;
        for byte in file.to_string_lossy().as_bytes() {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
        }
        let parent = fs::canonicalize(
            target
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )
        .map_err(|e| err("path_invalid", e))?;
        asset = parent.join(format!(".scenechime-reuse-{hash:016x}-{start}-{end}.wav"));
        range = Some((start, end));
    } else if !p.cues[idx]
        .text
        .as_deref()
        .zip(cue.text.as_deref())
        .is_some_and(|(a, b)| same_text(a, b))
    {
        return Err(err("text_mismatch", "Source and target text differ."));
    }
    let length = range.map(|(a, b)| b - a).unwrap_or(duration);
    next.cues[idx].duration_ms = length;
    next.cues[idx].asset = Some(asset_string(target, &asset)?);
    next.cues[idx].word_marks_ms = selected_marks;
    next.cues[idx].placeholder = false;
    next.cues[idx].source = Some(format!("reuse:{}/{}", source.episode_id, cue.id));
    let line = next.cues[idx]
        .line_id
        .clone()
        .unwrap_or_else(|| next.cues[idx].id.clone());
    exception(&mut next, line, "reuse", reason.clone(), approved.clone());
    let plan = diff(&p, &next, &p.cues[idx].id)?;
    let mut artifact = Value::Null;
    if !dry {
        if let Some((start, end)) = range {
            let metadata = fs::metadata(&file).map_err(|e| err("audio_file_invalid", e))?;
            let temp = tempfile::NamedTempFile::new_in(asset.parent().unwrap())
                .map_err(|e| err("trim_failed", e))?
                .into_temp_path();
            let time = |ms: u64| format!("{}.{:03}", ms / 1000, ms % 1000);
            let output = Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-protocol_whitelist",
                    "file",
                    "-format_whitelist",
                    "wav,mp3,flac,ogg,aac,mov,matroska,webm,aiff,caf,w64,ape,wv,opus",
                    "-i",
                ])
                .arg(&file)
                .args([
                    "-ss",
                    &time(start),
                    "-t",
                    &time(end - start),
                    "-map",
                    "0:a:0",
                    "-c:a",
                    "pcm_s16le",
                    "-f",
                    "wav",
                    "-y",
                ])
                .arg(&temp)
                .output()
                .map_err(|e| err("trim_failed", e))?;
            if !output.status.success() {
                return Err(err(
                    "trim_failed",
                    "ffmpeg could not create the trimmed take.",
                ));
            }
            let now = fs::metadata(&file).map_err(|e| err("audio_file_invalid", e))?;
            if metadata.len() != now.len() || metadata.modified().ok() != now.modified().ok() {
                return Err(err("source_changed", "Source changed while trimming."));
            }
            let measured = probe::duration_ms(&temp).map_err(|e| json!(e))?;
            if measured != length {
                return Err(err(
                    "trim_duration_mismatch",
                    "Rendered trim duration differs from the preview; no file was published.",
                ));
            }
            let bytes = fs::read(&temp).map_err(|e| err("trim_failed", e))?;
            artifact = backup::create_or_same(&asset, &bytes, false)?;
        }
    }
    let write = save(target, format, &original, &next, dry).map_err(|mut e| {
        if !artifact.is_null() {
            e["retained_asset"] = json!(asset);
        }
        e
    })?;
    Ok(
        json!({"plan":plan,"source":next.cues[idx].source,"reason":reason,"approved_by":approved,"trim_ms":range,"asset_write":artifact,"write":write}),
    )
}
/// Dispatch full argument vectors, including their command name.
pub fn run(args: &[String]) -> Result<Value, Value> {
    let mut result = match args.first().map(String::as_str) {
        Some("plan") => compare(&args[1..]),
        Some("song") if args.get(1).map(String::as_str) == Some("align-words") => {
            alignment(&args[2..])
        }
        Some("line") if args.get(1).map(String::as_str) == Some("replace") => {
            line_replace(&args[2..])
        }
        Some("line") if args.get(1).map(String::as_str) == Some("retarget-speaker") => {
            retarget(&args[2..])
        }
        Some("reuse") if args.get(1).map(String::as_str) == Some("find") => reuse_find(&args[2..]),
        Some("reuse") if args.get(1).map(String::as_str) == Some("apply") => {
            reuse_apply(&args[2..])
        }
        _ => Err(err(
            "usage",
            "Expected plan --compare-songs, song align-words, line replace/retarget-speaker, or reuse find/apply.",
        )),
    }?;
    result["ok"] = json!(true);
    Ok(result)
}
