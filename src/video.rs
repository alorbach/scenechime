//! Sequential FFmpeg video rendering and Spotify profile verification.

use std::{
    collections::HashMap,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use serde_json::{Value, json};

use crate::{backup, load_project, mix, model::CueKind, probe, timeline};

const FPS: u64 = 30;
const WIDTH: u64 = 1920;
const HEIGHT: u64 = 1080;
const VIDEO_BPS: u64 = 4_500_000;
const MIN_AUDIO_BPS: u64 = 192_000;
const AUDIO_BPS: u64 = 256_000;
const AUDIO_FORMATS: &str = "wav,mp3,flac,ogg,aac,mov,matroska,webm,aiff,caf,w64,ape,wv,opus";
const IMAGE_FORMATS: &str = "image2,png_pipe,jpeg_pipe,webp_pipe";
const MAX_IMAGE_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_IMAGE_SIDE: u64 = 8192;
const MAX_IMAGE_BYTES: u64 = 128 * 1024 * 1024;

struct Options {
    source: PathBuf,
    audio: Option<PathBuf>,
    output: Option<PathBuf>,
    dry_run: bool,
    keep_segments: bool,
}

struct Still {
    id: String,
    path: PathBuf,
    duration_frames: u64,
    start_frame: u64,
    anchor_frame: u64,
    logical_duration_frames: u64,
    transition_frames: u64,
}

struct Caption {
    start_ms: u64,
    end_ms: u64,
    text: String,
    title: bool,
}

pub fn run(args: &[String]) -> Result<Value, Value> {
    let (command, args) = args.split_first().ok_or_else(usage)?;
    let options = parse_options(args)?;
    match command.as_str() {
        "render-video" => render(options),
        "verify-video"
            if options.output.is_none() && !options.dry_run && !options.keep_segments =>
        {
            let video = local_file(&options.source, "video_file_invalid")?;
            let mix = options.audio.as_deref().ok_or_else(usage)?;
            let mix = local_file(mix, "audio_file_invalid")?;
            checked_report(&video, audio_duration(&mix)?)
        }
        _ => Err(usage()),
    }
}

fn error(code: &'static str, message: &'static str) -> Value {
    json!({ "code": code, "message": message })
}

fn usage() -> Value {
    error(
        "invalid_arguments",
        "Use render-video <project> [--profile spotify] [--audio <mix>] [--output <mp4>] [--dry-run] [--keep-seg], or verify-video <mp4> --audio <mix> [--profile spotify].",
    )
}

fn parse_options(args: &[String]) -> Result<Options, Value> {
    let (source, mut rest) = args.split_first().ok_or_else(usage)?;
    let mut options = Options {
        source: source.into(),
        audio: None,
        output: None,
        dry_run: false,
        keep_segments: false,
    };
    let mut profile = None;
    while let Some((flag, tail)) = rest.split_first() {
        rest = tail;
        match flag.as_str() {
            "--dry-run" if !options.dry_run => options.dry_run = true,
            "--keep-seg" if !options.keep_segments => options.keep_segments = true,
            "--profile" | "--audio" | "--output" => {
                let (value, tail) = rest.split_first().ok_or_else(usage)?;
                if value.starts_with("--") {
                    return Err(usage());
                }
                rest = tail;
                match flag.as_str() {
                    "--profile" if profile.is_none() => profile = Some(value.as_str()),
                    "--audio" if options.audio.is_none() => options.audio = Some(value.into()),
                    "--output" if options.output.is_none() => options.output = Some(value.into()),
                    _ => return Err(usage()),
                }
            }
            _ => return Err(usage()),
        }
    }
    if profile.is_some_and(|profile| profile != "spotify") {
        return Err(error(
            "unknown_video_profile",
            "Supported video profile is spotify.",
        ));
    }
    Ok(options)
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|directory| !directory.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn reject_peripheral_path(path: &Path) -> bool {
    let spelling = path.to_string_lossy().replace('/', "\\");
    if let Some(local) = spelling.strip_prefix(r"\\?\") {
        let bytes = local.as_bytes();
        return !(bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\');
    }
    spelling.starts_with(r"\\")
}

fn local_file(path: &Path, code: &'static str) -> Result<PathBuf, Value> {
    let invalid = || error(code, "Expected a readable local file.");
    if reject_peripheral_path(path) {
        return Err(invalid());
    }
    let path = path.canonicalize().map_err(|_| invalid())?;
    if reject_peripheral_path(&path) || !path.is_file() {
        return Err(invalid());
    }
    Ok(path)
}

fn audio_duration(audio: &Path) -> Result<u64, Value> {
    probe::duration_ms(audio).map_err(|err| json!(err))
}

fn frame(ms: u64) -> u64 {
    ((u128::from(ms) * u128::from(FPS) + 500) / 1000) as u64
}

fn time_argument(milliseconds: u64) -> String {
    format!("{}.{:03}", milliseconds / 1000, milliseconds % 1000)
}

fn supported_image_dimensions(width: u64, height: u64) -> bool {
    (1..=MAX_IMAGE_SIDE).contains(&width)
        && (1..=MAX_IMAGE_SIDE).contains(&height)
        && width * height <= MAX_IMAGE_PIXELS
}

fn image_dimensions(path: &Path) -> Result<(u64, u64), Value> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            IMAGE_FORMATS,
            "-f",
            "image2",
            "-pattern_type",
            "none",
            "-max_pixels",
            &MAX_IMAGE_PIXELS.to_string(),
            "-threads",
            "1",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "json",
            "-i",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| {
            error(
                "ffprobe_start_failed",
                "Could not start ffprobe. Make sure it is on PATH.",
            )
        })?;
    let invalid = || {
        error(
            "scene_image_invalid",
            "Could not read image dimensions within the supported size limits.",
        )
    };
    if !output.status.success() {
        return Err(invalid());
    }
    let data: Value = serde_json::from_slice(&output.stdout).map_err(|_| invalid())?;
    data["streams"][0]["width"]
        .as_u64()
        .zip(data["streams"][0]["height"].as_u64())
        .filter(|&(width, height)| width > 0 && height > 0)
        .ok_or_else(invalid)
}

fn image(directory: &Path, asset: Option<&str>, id: &str) -> Result<PathBuf, Value> {
    let asset = asset.ok_or_else(|| {
        json!({"code":"missing_scene_image","message":"Supply an image for this scene.","cue_id":id})
    })?;
    let path = local_file(&directory.join(asset), "scene_image_invalid").map_err(|mut value| {
        value["cue_id"] = json!(id);
        value
    })?;
    if !path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "jpg" | "jpeg" | "png" | "webp"
        )
    }) {
        return Err(json!({
            "code":"unsupported_image_format",
            "message":"Scene images must be PNG, JPEG or WebP.",
            "cue_id":id
        }));
    }

    let too_large = || {
        json!({
            "code": "scene_image_too_large",
            "message": "Use images of at most 16,777,216 pixels, 8192 pixels on either side and 128 MiB per file.",
            "cue_id": id,
        })
    };
    let size = fs::metadata(&path)
        .map_err(|_| json!({"code": "scene_image_invalid", "cue_id": id}))?
        .len();
    if size > MAX_IMAGE_BYTES {
        return Err(too_large());
    }
    let (width, height) = image_dimensions(&path).map_err(|mut value| {
        value["cue_id"] = json!(id);
        value
    })?;
    if !supported_image_dimensions(width, height) {
        return Err(too_large());
    }
    Ok(path)
}

fn stills(
    project: &crate::model::Project,
    timeline: &timeline::Timeline,
    directory: &Path,
    frames: u64,
) -> Result<Vec<Still>, Value> {
    let mut references = Vec::new();
    let scene_assets: HashMap<_, _> = project
        .scenes
        .iter()
        .map(|scene| (scene.id.as_str(), scene.image.as_deref()))
        .collect();
    let cues: HashMap<_, _> = project
        .cues
        .iter()
        .map(|cue| (cue.id.as_str(), cue))
        .collect();
    for cue in &timeline.cues {
        if cue.kind == CueKind::Image {
            references.push((
                frame(cue.start_ms),
                cue.id.as_str(),
                cues[cue.id.as_str()].asset.as_deref(),
            ));
        }
    }
    for scene in &timeline.scenes {
        references.push((
            frame(scene.start_ms),
            scene.id.as_str(),
            scene_assets[scene.id.as_str()],
        ));
    }
    references.sort_by_key(|(start, _, _)| *start);
    if references.first().is_none_or(|(start, _, _)| *start > 0) {
        if let Some(cover) = project
            .metadata
            .as_ref()
            .and_then(|data| data.cover.as_deref())
        {
            references.insert(0, (0, "cover", Some(cover)));
        }
    }
    if references.is_empty() {
        return Err(error(
            "no_video_images",
            "Provide at least one scene image or a cover.",
        ));
    }
    if references[0].0 > 0 {
        // Extend the first image back to frame zero so there is no black gap.
        references[0].0 = 0;
    }
    let mut starts = Vec::with_capacity(references.len());
    let mut transitions = Vec::with_capacity(references.len());
    for (index, &(anchor, id, _)) in references.iter().enumerate() {
        let next = references.get(index + 1).map_or(frames, |item| item.0);
        if anchor >= next || next > frames {
            return Err(
                json!({"code":"invalid_scene_timing","message":"Each picture needs at least one frame within the audio duration.","cue_id":id}),
            );
        }
        let half = if index > 0 && id.starts_with("legacy.scene.") {
            9.min((anchor - references[index - 1].0) / 2)
                .min((next - anchor) / 2)
        } else {
            0
        };
        starts.push(anchor - half);
        transitions.push(if index == 0 {
            0
        } else if id.starts_with("legacy.scene.") {
            half * 2
        } else {
            18
        });
    }
    references
        .iter()
        .enumerate()
        .map(|(index, &(anchor, id, asset))| {
            let start = starts[index];
            let end = starts.get(index + 1).copied().unwrap_or(frames);
            let logical_end = references.get(index + 1).map_or(frames, |next| next.0);
            Ok(Still {
                id: id.into(),
                path: image(directory, asset, id)?,
                duration_frames: end - start,
                start_frame: start,
                anchor_frame: anchor,
                logical_duration_frames: logical_end - anchor,
                transition_frames: transitions[index],
            })
        })
        .collect()
}

fn captions(
    project: &crate::model::Project,
    timeline: &timeline::Timeline,
    duration: u64,
) -> Vec<Caption> {
    let by_id: HashMap<_, _> = project
        .cues
        .iter()
        .map(|cue| (cue.id.as_str(), cue))
        .collect();
    let mut captions = Vec::new();
    for cue in &timeline.cues {
        if cue.kind != CueKind::Subtitle || cue.start_ms >= duration || cue.start_ms >= cue.end_ms {
            continue;
        }
        if let Some(text) = by_id[cue.id.as_str()]
            .text
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            captions.push(Caption {
                start_ms: cue.start_ms,
                end_ms: cue.end_ms.min(duration),
                text: text.to_owned(),
                title: false,
            });
        }
    }
    if let Some(card) = project
        .metadata
        .as_ref()
        .and_then(|m| m.title_card.as_ref())
    {
        if card.start_ms < card.end_ms.min(duration) && !card.lines.is_empty() {
            captions.push(Caption {
                start_ms: card.start_ms,
                end_ms: card.end_ms.min(duration),
                text: card.lines.join("\n"),
                title: true,
            });
        }
    }
    captions.sort_by_key(|caption| caption.start_ms);
    captions
}

fn timestamp_srt(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn timestamp_ass(ms: u64) -> String {
    format!(
        "{}:{:02}:{:02}.{:02}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms / 10 % 100
    )
}

fn subtitles(captions: &[Caption]) -> (String, String) {
    use std::fmt::Write as _;
    let mut srt = String::new();
    let mut ass = String::from(
        "[Script Info]\nScriptType: v4.00+\nPlayResX: 1920\nPlayResY: 1080\nWrapStyle: 0\n\n\
        [V4+ Styles]\n\
        Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
        Style: Default,Arial,52,&H00FFFFFF,&H000000FF,&H00000000,&H90000000,0,0,0,0,100,100,0,0,1,3,1,2,70,70,65,1\n\
        Style: Title,Arial,70,&H00FFFFFF,&H000000FF,&H68000000,&H68000000,-1,0,0,0,100,100,0,0,3,14,0,2,90,90,210,1\n\n\
        [Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
    );
    for (index, cue) in captions.iter().enumerate() {
        let lines: Vec<_> = cue
            .text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let plain = lines.join("\n").replace(['\0', '\u{feff}'], "");
        let _ = writeln!(
            srt,
            "{}\n{} --> {}\n{}\n",
            index + 1,
            timestamp_srt(cue.start_ms),
            timestamp_srt(cue.end_ms),
            plain.replace('<', "‹").replace('>', "›"),
        );
        let _ = writeln!(
            ass,
            "Dialogue: 0,{},{},{},,0,0,0,,{}",
            timestamp_ass(cue.start_ms),
            timestamp_ass(cue.end_ms.saturating_add(9)),
            if cue.title { "Title" } else { "Default" },
            plain
                .replace('\\', "＼")
                .replace('{', "｛")
                .replace('}', "｝")
                .replace('\n', r"\N"),
        );
    }
    (srt, ass)
}

fn safe_episode_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn output_path(
    options: &Options,
    project: &crate::model::Project,
    directory: &Path,
) -> Result<PathBuf, Value> {
    let path = if let Some(path) = &options.output {
        path.clone()
    } else {
        if !safe_episode_id(&project.episode_id) {
            return Err(error(
                "unsafe_episode_id",
                "Supply --output for this episode ID.",
            ));
        }
        directory.join(format!("{}-spotify.mp4", project.episode_id))
    };
    if reject_peripheral_path(&path)
        || !path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
    {
        return Err(error(
            "invalid_video_output",
            "Video output must be a local .mp4 path.",
        ));
    }
    let directory = parent(&path).canonicalize().map_err(|_| {
        error(
            "invalid_video_output",
            "Create the video output directory before rendering.",
        )
    })?;
    if reject_peripheral_path(&directory) {
        return Err(error(
            "invalid_video_output",
            "Video output must be in a local directory.",
        ));
    }
    Ok(directory.join(path.file_name().ok_or_else(usage)?))
}

fn render(options: Options) -> Result<Value, Value> {
    let source = local_file(&options.source, "project_read_failed")?;
    let project = load_project(&source).map_err(|err| json!(err))?;
    let resolved = timeline::resolve(&project).map_err(|err| json!(err))?;
    let directory = parent(&source);
    let output = output_path(&options, &project, directory)?;
    if options.audio.is_none() && !safe_episode_id(&project.episode_id) {
        return Err(error(
            "unsafe_episode_id",
            "Supply --audio for this episode ID.",
        ));
    }
    let audio = options
        .audio
        .clone()
        .unwrap_or_else(|| directory.join(format!("{}-mit-musik.mp3", project.episode_id)));
    let audio = local_file(&audio, "audio_file_invalid")?;
    let srt_path = output.with_extension("srt");
    let ass_path = output.with_extension("ass");
    let report_path = output.with_extension("report.json");
    for destination in [&output, &srt_path, &ass_path, &report_path] {
        let existing = destination.canonicalize().ok();
        if destination == &source
            || destination == &audio
            || existing
                .as_ref()
                .is_some_and(|path| path == &source || path == &audio)
        {
            return Err(error(
                "video_output_conflict",
                "Video and sidecar outputs cannot overwrite their input files.",
            ));
        }
    }
    let duration = audio_duration(&audio)?;
    let frames = frame(duration);
    if frames < 2 {
        return Err(error("mix_too_short", "Video needs at least two frames."));
    }
    let _lock = if options.dry_run {
        None
    } else {
        Some(mix::acquire_render_lock()?)
    };
    let stills = stills(&project, &resolved, directory, frames)?;
    let captions = captions(&project, &resolved, duration);
    let long_stills: Vec<_> = stills
        .iter()
        .filter(|still| still.logical_duration_frames > 30 * FPS)
        .collect();
    let warnings: Vec<_> = long_stills.iter().take(5).map(|still| json!({"code":"image_gap_over_30s","cue_id":still.id,"duration_ms":still.logical_duration_frames.saturating_mul(1000)/FPS})).collect();
    let mut plan = json!({
        "ok": true,
        "profile": "spotify",
        "dry_run": options.dry_run,
        "audio_duration_ms": duration,
        "expected_video_frames": frames,
        "image_count": stills.len(),
        "caption_count": captions.len(),
        "output": output,
        "warnings": warnings,
        "warning_count": long_stills.len(),
    });
    if options.dry_run {
        return Ok(plan);
    }
    // Keep segments and the final two-pass output on the same local filesystem.
    let workspace = tempfile::Builder::new()
        .prefix(".scenechime-video-")
        .tempdir_in(parent(&output))
        .map_err(|_| {
            error(
                "video_workspace_failed",
                "Could not create render workspace.",
            )
        })?;
    let work = workspace.path();
    let (srt, ass) = subtitles(&captions);
    backup::write(&srt_path, srt.as_bytes(), true)?;
    backup::write(&ass_path, ass.as_bytes(), true)?;
    fs::write(work.join("captions.ass"), ass.as_bytes())
        .map_err(|_| error("video_workspace_failed", "Could not stage subtitles."))?;
    render_segments(work, &stills)?;
    encode_video(work, &audio, duration, frames, !captions.is_empty())?;
    let candidate = work.join("video.mp4");
    let verification = checked_report(&candidate, duration)?;
    // Verification has passed before any published file is changed.
    let write = backup::write_from_file(&output, &candidate)?;
    backup::write(&srt_path, srt.as_bytes(), false)?;
    backup::write(&ass_path, ass.as_bytes(), false)?;
    let scene_times: Vec<_> = stills.iter().map(|still| {
        json!({"id":still.id,"start_frame":still.anchor_frame,"frames":still.logical_duration_frames,"transition_start_frame":still.start_frame,"transition_frames":still.transition_frames})
    }).collect();
    let report = json!({
        "profile":"spotify","scenes":scene_times,"cues":resolved.cues.len(),
        "caption_count":captions.len(),"verification":verification,"warnings": warnings,"warning_count":long_stills.len(),
    });
    let bytes = serde_json::to_vec_pretty(&report)
        .map_err(|_| error("serialization_failed", "Could not serialize video report."))?;
    backup::write(&report_path, &bytes, false)?;
    plan["write"] = write;
    plan["verification"] = verification;
    plan["srt"] = json!(srt_path);
    plan["ass"] = json!(ass_path);
    plan["report"] = json!(report_path);
    if options.keep_segments {
        plan["segments_directory"] = json!(workspace.keep());
    }
    Ok(plan)
}

fn ffmpeg(directory: Option<&Path>) -> Command {
    let mut command = Command::new("ffmpeg");
    command.args([
        "-hide_banner",
        "-nostdin",
        "-nostats",
        "-loglevel",
        "error",
        "-filter_threads",
        "1",
        "-filter_complex_threads",
        "1",
    ]);
    command.stdin(Stdio::null());
    if let Some(directory) = directory {
        command.current_dir(directory);
    }
    command
}

fn execute(command: &mut Command, code: &'static str, message: &'static str) -> Result<(), Value> {
    let result = command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| {
            error(
                "ffmpeg_start_failed",
                "Could not start FFmpeg. Make sure it is on PATH.",
            )
        })?;
    if !result.success() {
        return Err(error(code, message));
    }
    Ok(())
}

fn add_still(command: &mut Command, path: &Path) {
    command
        .args([
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            IMAGE_FORMATS,
            "-f",
            "image2",
            "-pattern_type",
            "none",
            "-loop",
            "1",
            "-max_pixels",
            &MAX_IMAGE_PIXELS.to_string(),
            "-framerate",
            "30",
            "-threads",
            "1",
            "-i",
        ])
        .arg(path);
}

fn picture_filter(zoom: &str) -> String {
    format!(
        "scale={WIDTH}:{HEIGHT}:force_original_aspect_ratio=decrease:out_range=tv,pad={WIDTH}:{HEIGHT}:(ow-iw)/2:(oh-ih)/2,setsar=1,format=yuv420p,setparams=range=limited,zoompan=z='{zoom}':x='iw/2-iw/zoom/2':y='ih/2-ih/zoom/2':d=1:s={WIDTH}x{HEIGHT}:fps={FPS}"
    )
}

fn zoom_amount(frames: u64) -> f64 {
    (frames as f64 * 0.00007).min(0.045)
}

fn render_segments(work: &Path, stills: &[Still]) -> Result<(), Value> {
    use std::fmt::Write as _;
    let mut manifest = String::from("ffconcat version 1.0\n");
    let zoom = picture_filter("min(1.045,1+on*0.00007)");
    for (index, still) in stills.iter().enumerate() {
        let name = format!("segment-{index:06}.mp4");
        let mut command = ffmpeg(Some(work));
        add_still(&mut command, &still.path);
        let filter = if let Some(previous) = index
            .checked_sub(1)
            .map(|i| &stills[i])
            .filter(|_| still.transition_frames > 0)
        {
            add_still(&mut command, &previous.path);
            let held = picture_filter(&format!(
                "{:.6}",
                1.0 + zoom_amount(previous.duration_frames)
            ));
            let transition_seconds = still.transition_frames as f64 / FPS as f64;
            format!(
                "[0:v]{zoom}[next];[1:v]{held}[prev];[next][prev]blend=all_expr='B*(1-min(T/{transition_seconds},1))+A*min(T/{transition_seconds},1)':enable='lt(t,{transition_seconds})'[v]"
            )
        } else {
            format!("[0:v]{zoom}[v]")
        };
        command
            .args([
                "-filter_complex",
                &filter,
                "-map",
                "[v]",
                "-an",
                "-frames:v",
            ])
            .arg(still.duration_frames.to_string())
            .args([
                "-c:v",
                "libx264",
                "-threads",
                "2",
                "-preset",
                "ultrafast",
                "-crf",
                "15",
                "-pix_fmt",
                "yuv420p",
                "-color_range",
                "tv",
                "-video_track_timescale",
                "30000",
            ])
            .arg(&name);
        execute(
            &mut command,
            "video_segment_failed",
            "FFmpeg could not render a picture segment.",
        )
        .map_err(|mut value| {
            value["cue_id"] = json!(still.id);
            value
        })?;
        let _ = writeln!(
            manifest,
            "file '{name}'\nduration {:.9}",
            still.duration_frames as f64 / FPS as f64
        );
    }
    fs::write(work.join("segments.ffconcat"), manifest).map_err(|_| {
        error(
            "video_workspace_failed",
            "Could not write the segment index.",
        )
    })
}

fn encode_video(
    work: &Path,
    audio: &Path,
    duration_ms: u64,
    frames: u64,
    subtitles: bool,
) -> Result<(), Value> {
    for pass in ["1", "2"] {
        let mut command = ffmpeg(Some(work));
        command.args([
            "-protocol_whitelist",
            "file",
            "-f",
            "concat",
            "-safe",
            "1",
            "-threads",
            "1",
            "-i",
            "segments.ffconcat",
        ]);
        if pass == "2" {
            command
                .args([
                    "-protocol_whitelist",
                    "file",
                    "-format_whitelist",
                    AUDIO_FORMATS,
                    "-threads",
                    "1",
                    "-i",
                ])
                .arg(audio);
        }
        command.args(["-map", "0:v:0", "-map_metadata", "-1", "-vf"]);
        command.arg(if subtitles {
            "fps=30,scale=iw:ih:out_range=tv,format=yuv420p,ass=captions.ass,setparams=range=limited"
        } else {
            "fps=30,scale=iw:ih:out_range=tv,format=yuv420p,setparams=range=limited"
        });
        command.args([
            "-frames:v",
            &frames.to_string(),
            "-c:v",
            "libx264",
            "-profile:v",
            "high",
            "-pix_fmt",
            "yuv420p",
            "-color_range",
            "tv",
            "-preset",
            "veryfast",
            "-threads",
            "2",
            "-g",
            "30",
            "-keyint_min",
            "30",
            "-sc_threshold",
            "0",
            "-b:v",
            "4500k",
            "-minrate",
            "4500k",
            "-maxrate",
            "4500k",
            "-bufsize",
            "4500k",
            "-x264-params",
            "nal-hrd=vbr:filler=1:force-cfr=1",
            "-pass",
            pass,
            "-passlogfile",
            "encode",
        ]);
        if pass == "1" {
            command.args(["-an", "-f", "null", "-"]);
        } else {
            command.args([
                "-map",
                "1:a:0",
                "-c:a",
                "aac",
                "-profile:a",
                "aac_low",
                "-b:a",
                "256k",
                "-ar",
                "48000",
                "-ac",
                "2",
                "-af",
                &format!("apad,atrim=duration={}", time_argument(duration_ms)),
                "-movflags",
                "+faststart",
                "-video_track_timescale",
                "30000",
                "video.mp4",
            ]);
        }
        execute(
            &mut command,
            "video_encode_failed",
            "FFmpeg could not encode the video.",
        )?;
    }
    Ok(())
}

fn ffprobe(input: &Path, options: &[&str]) -> Result<Value, Value> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-f",
            "mov",
            "-threads",
            "1",
        ])
        .args(options)
        .args(["-of", "json", "-i"])
        .arg(input)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| {
            error(
                "ffprobe_start_failed",
                "Could not start ffprobe. Make sure it is on PATH.",
            )
        })?;
    parse_probe(output)
}

fn parse_probe(output: Output) -> Result<Value, Value> {
    let invalid = || {
        error(
            "video_probe_failed",
            "Could not read the exported video with ffprobe.",
        )
    };
    if !output.status.success() {
        return Err(invalid());
    }
    serde_json::from_slice(&output.stdout).map_err(|_| invalid())
}

fn number(value: &Value) -> Option<f64> {
    let number = value.as_f64().or_else(|| value.as_str()?.parse().ok())?;
    number.is_finite().then_some(number)
}

fn integer(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn framerate(value: &Value) -> Option<f64> {
    let (numerator, denominator) = value.as_str()?.split_once('/')?;
    let rate = numerator.parse::<f64>().ok()? / denominator.parse::<f64>().ok()?;
    rate.is_finite().then_some(rate)
}

fn black_segments(path: &Path) -> Result<usize, Value> {
    let output = ffmpeg(None)
        .args([
            "-loglevel",
            "info",
            "-protocol_whitelist",
            "file",
            "-f",
            "mov",
            "-threads",
            "1",
            "-i",
        ])
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-an",
            "-vf",
            "blackdetect=d=0:pic_th=0.98:pix_th=0.10",
            "-f",
            "null",
            "-",
        ])
        .stdout(Stdio::null())
        .output()
        .map_err(|_| {
            error(
                "ffmpeg_start_failed",
                "Could not start FFmpeg for black-frame checking.",
            )
        })?;
    if !output.status.success() {
        return Err(error(
            "blackdetect_failed",
            "FFmpeg could not scan video frames.",
        ));
    }
    Ok(String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter(|line| line.contains("black_start:"))
        .count())
}

fn checked_report(path: &Path, mix_duration_ms: u64) -> Result<Value, Value> {
    let report = verify(path, mix_duration_ms)?;
    if report["passed"] == true {
        Ok(report)
    } else {
        Err(json!({
            "code":"video_verification_failed",
            "message":"The video did not pass the Spotify profile checks.",
            "report":report,
        }))
    }
}

fn verify(path: &Path, mix_duration_ms: u64) -> Result<Value, Value> {
    let info = ffprobe(
        path,
        &[
            "-show_entries",
            "stream=codec_type,codec_name,profile,width,height,pix_fmt,avg_frame_rate,duration,bit_rate,nb_frames",
        ],
    )?;
    let streams = info["streams"]
        .as_array()
        .ok_or_else(|| error("video_probe_failed", "Video has no streams."))?;
    let find_stream = |kind: &str| streams.iter().find(|stream| stream["codec_type"] == kind);
    let video = find_stream("video")
        .ok_or_else(|| error("video_stream_missing", "File has no video stream."))?;
    let audio = find_stream("audio")
        .ok_or_else(|| error("video_audio_missing", "File has no audio stream."))?;
    let mix = mix_duration_ms as f64 / 1000.0;
    let video_duration = number(&video["duration"]);
    let audio_duration = number(&audio["duration"]);
    let rate = framerate(&video["avg_frame_rate"]);
    let video_bps = integer(&video["bit_rate"]);
    let audio_bps = integer(&audio["bit_rate"]);
    let size = fs::metadata(path)
        .map_err(|_| error("video_file_invalid", "Could not inspect video size."))?
        .len();
    let frame_count = integer(&video["nb_frames"]);
    let blacks = black_segments(path)?;
    let frame_info = ffprobe(
        path,
        &[
            "-select_streams",
            "v:0",
            "-skip_frame",
            "nokey",
            "-show_frames",
            "-show_entries",
            "frame=best_effort_timestamp_time",
        ],
    )?;
    let key_times: Vec<_> = frame_info["frames"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| number(&f["best_effort_timestamp_time"]))
        .collect();
    let frame_tolerance = 1.0 / FPS as f64 + 0.000_1;
    let keyframes = key_times.first().is_some_and(|time| time.abs() <= 0.001)
        && key_times
            .windows(2)
            .all(|pair| ((pair[1] - pair[0]) - 1.0).abs() <= 0.001)
        && video_duration
            .zip(key_times.last())
            .is_some_and(|(duration, last)| duration - last <= 1.001 && duration > *last);
    // Sub-second videos have less time for rate control to reach its target.
    let (lower, upper) = if mix < 3.0 {
        (0.50, 1.50)
    } else {
        (0.80, 1.20)
    };
    let expected_size = (VIDEO_BPS + AUDIO_BPS) as f64 * mix / 8.0;
    let checks = json!({
        "video_codec":{"passed":video["codec_name"]=="h264" && video["profile"]=="High" && video["pix_fmt"]=="yuv420p","actual":video["codec_name"],"profile":video["profile"],"pixel_format":video["pix_fmt"]},
        "video_size":{"passed":video["width"]==WIDTH && video["height"]==HEIGHT,"width":video["width"],"height":video["height"]},
        "fps":{"passed":rate.is_some_and(|r|(r-FPS as f64).abs()<0.001),"actual":rate,"frames":frame_count},
        "keyframes":{"passed":keyframes,"count":key_times.len(),"expected_interval_ms":1000},
        "video_duration":{"passed":video_duration.is_some_and(|d|(d-mix).abs()<=frame_tolerance),"seconds":video_duration,"expected_seconds":mix,"tolerance_ms":1000.0*frame_tolerance},
        "audio_duration":{"passed":audio_duration.is_some_and(|d|(d-mix).abs()<=0.010_001),"seconds":audio_duration,"expected_seconds":mix,"tolerance_ms":10},
        "audio_codec":{"passed":audio["codec_name"]=="aac" && audio["profile"]=="LC","actual":audio["codec_name"],"profile":audio["profile"]},
        "audio_bitrate":{"passed":audio_bps.is_some_and(|b|b>=MIN_AUDIO_BPS),"actual_bps":audio_bps,"minimum_bps":MIN_AUDIO_BPS},
        "video_bitrate":{"passed":video_bps.is_some_and(|b|(lower..=upper).contains(&(b as f64/VIDEO_BPS as f64))),"actual_bps":video_bps,"target_bps":VIDEO_BPS},
        "file_size":{"passed":(lower..=upper).contains(&(size as f64/expected_size)),"actual_bytes":size,"expected_bytes":expected_size.round() as u64},
        "black_frames":{"passed":blacks==0,"segments":blacks},
    });
    let failures: Vec<_> = checks
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, check)| check["passed"] != true)
        .map(|(name, _)| name)
        .collect();
    Ok(json!({
        "ok":failures.is_empty(),"passed":failures.is_empty(),"profile":"spotify",
        "checks":checks,"failures":failures,
    }))
}

#[cfg(test)]
mod tests {
    use super::{Caption, subtitles, supported_image_dimensions};

    #[test]
    fn image_size_limits_admit_4k_and_bound_pixel_count_and_sides() {
        assert!(supported_image_dimensions(3840, 2160));
        assert!(supported_image_dimensions(4096, 4096));
        assert!(!supported_image_dimensions(6000, 3000));
        assert!(!supported_image_dimensions(9000, 1600));
        assert!(!supported_image_dimensions(0, 1080));
    }

    #[test]
    fn title_uses_centered_lower_third_backplate() {
        let (_, ass) = subtitles(&[Caption {
            start_ms: 0,
            end_ms: 900,
            text: "Title\nEpisode".into(),
            title: true,
        }]);
        let title: Vec<_> = ass
            .lines()
            .find_map(|line| line.strip_prefix("Style: Title,"))
            .unwrap()
            .split(',')
            .collect();
        let subtitle: Vec<_> = ass
            .lines()
            .find_map(|line| line.strip_prefix("Style: Default,"))
            .unwrap()
            .split(',')
            .collect();
        assert_eq!(title[14], "3", "ASS boxed background");
        assert_eq!(title[4], "&H68000000", "translucent black outline");
        assert_eq!(title[5], "&H68000000", "translucent black background");
        assert_eq!(title[17], "2", "bottom center");
        let title_margin = title[20].parse::<u32>().unwrap();
        let subtitle_margin = subtitle[20].parse::<u32>().unwrap();
        assert!((180..=240).contains(&title_margin));
        assert!(title_margin >= subtitle_margin + 100);
        assert!(ass.contains(r",Title,,0,0,0,,Title\NEpisode"));
    }
}
