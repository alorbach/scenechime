//! Timeline-based, two-pass audio mixing through FFmpeg.
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use serde_json::{Value, json};

use crate::{
    backup, load_project,
    model::{CueKind, Project},
    timeline::{self, Timeline},
};

const SAMPLE_RATE: u64 = 48_000;
const FRAMES_PER_MS: u64 = SAMPLE_RATE / 1000;
const FRAME_BYTES: u64 = 8; // two little-endian f32 channels
const BLOCK: usize = 480; // 10 ms
const MEDIA_FORMATS: &str = "wav,mp3,flac,ogg,aac,mov,matroska,webm,aiff,caf,w64,ac3,ape,wv,opus";
const LOUDNESS_TOLERANCE_LU: f64 = 0.1;
const MAX_ENCODE_ATTEMPTS: usize = 4;

#[derive(Clone, Copy)]
enum Variant {
    Music,
    NoMusic,
}

impl Variant {
    fn name(self) -> &'static str {
        match self {
            Self::Music => "mit-musik",
            Self::NoMusic => "ohne-musik",
        }
    }

    fn includes_beds(self) -> bool {
        matches!(self, Self::Music)
    }

    fn parse(name: &str) -> Option<Vec<Self>> {
        Some(match name {
            "mit-musik" => vec![Self::Music],
            "ohne-musik" => vec![Self::NoMusic],
            "beide" => vec![Self::Music, Self::NoMusic],
            _ => return None,
        })
    }
}

fn failure(code: &'static str, message: &'static str) -> Value {
    json!({"code":code, "message":message})
}

fn io_failure(_: std::io::Error) -> Value {
    failure("mix_io_failed", "Cannot read or write mix data.")
}

fn usage() -> Value {
    failure(
        "invalid_arguments",
        "Usage: mix <project> [--variant mit-musik|ohne-musik|beide] [--output-dir <dir>] [--timeline] [--dry-run]",
    )
}

fn cue_failure(code: &'static str, message: &'static str, id: &str) -> Value {
    json!({"code":code, "message":message, "cue_id":id})
}

fn is_network_or_device(path: &Path) -> bool {
    let path = path.to_string_lossy().replace('/', "\\");
    match path.strip_prefix("\\\\?\\") {
        Some(rest) => !matches!(
            rest.as_bytes(),
            [b'A'..=b'Z' | b'a'..=b'z', b':', b'\\', ..]
        ),
        None => path.starts_with("\\\\"),
    }
}

fn local_path(path: &Path) -> Result<PathBuf, Value> {
    let denied = || {
        failure(
            "mix_nonlocal_path",
            "Mix paths must use local files and directories.",
        )
    };
    if is_network_or_device(path) {
        return Err(denied());
    }
    let canonical = fs::canonicalize(path).map_err(io_failure)?;
    if is_network_or_device(&canonical) {
        return Err(denied());
    }
    Ok(canonical)
}

struct Options<'a> {
    project: &'a Path,
    output_dir: Option<&'a Path>,
    variants: Vec<Variant>,
    dry_run: bool,
    human_timeline: bool,
}

impl<'a> Options<'a> {
    fn parse(args: &'a [String]) -> Result<Self, Value> {
        let (file, mut rest) = args.split_first().ok_or_else(usage)?;
        let mut options = Self {
            project: Path::new(file),
            output_dir: None,
            variants: vec![Variant::Music, Variant::NoMusic],
            dry_run: false,
            human_timeline: false,
        };
        let mut variant_set = false;
        while let Some((flag, tail)) = rest.split_first() {
            rest = tail;
            match flag.as_str() {
                "--dry-run" if !options.dry_run => options.dry_run = true,
                "--timeline" if !options.human_timeline => options.human_timeline = true,
                "--variant" if !variant_set => {
                    let (value, tail) = rest.split_first().ok_or_else(usage)?;
                    options.variants = Variant::parse(value).ok_or_else(usage)?;
                    rest = tail;
                    variant_set = true;
                }
                "--output-dir" if options.output_dir.is_none() => {
                    let (value, tail) = rest.split_first().ok_or_else(usage)?;
                    options.output_dir = Some(Path::new(value));
                    rest = tail;
                }
                _ => return Err(usage()),
            }
        }
        Ok(options)
    }
}

struct Clip {
    id: String,
    path: PathBuf,
    kind: CueKind,
    start: u64,
    end: u64,
    gain: f32,
    fade_in: u64,
    fade_out: u64,
    loop_audio: bool,
    duck_gain: f32,
    hold_ms: u64,
}

fn linear_gain(db: f64) -> f32 {
    10f32.powf((db / 20.0) as f32)
}

fn clips(
    project: &Project,
    timeline: &Timeline,
    directory: &Path,
    include_beds: bool,
) -> Result<Vec<Clip>, Value> {
    let by_id: HashMap<_, _> = project
        .cues
        .iter()
        .map(|cue| (cue.id.as_str(), cue))
        .collect();
    timeline.cues.iter().filter_map(|resolved| {
        let cue = by_id[resolved.id.as_str()];
        if !(matches!(cue.kind, CueKind::Speech | CueKind::Sfx | CueKind::Song)
            || include_beds && cue.kind == CueKind::MusicBed)
            || resolved.start_ms == resolved.end_ms
        {
            return None;
        }
        let missing = || cue_failure("mix_missing_audio", "Audio cue is missing a readable local file.", &cue.id);
        let invalid = || cue_failure("mix_invalid_gain", "Gain must be finite and between -120 and +24 dB. Ducking depth must be between 0 and 120 dB.", &cue.id);
        Some((|| {
            if cue.placeholder {
                return Err(cue_failure("mix_placeholder", "Replace the audio placeholder before rendering.", &cue.id));
            }
            let name = cue.asset.as_deref().filter(|name| !name.trim().is_empty()).ok_or_else(missing)?;
            let raw = Path::new(name);
            if is_network_or_device(raw) {
                return Err(cue_failure("mix_nonlocal_path", "Audio cue must use a local file.", &cue.id));
            }
            let path = local_path(&directory.join(raw)).map_err(|error| {
                if error["code"] == "mix_nonlocal_path" {
                    cue_failure("mix_nonlocal_path", "Audio cue must use a local file.", &cue.id)
                } else {
                    missing()
                }
            })?;
            if !path.is_file() {
                return Err(missing());
            }
            let gain = cue.gain_db.unwrap_or(0.0);
            let duck_depth = cue.duck.as_ref().map_or(2.5, |duck| duck.depth_db);
            if !(-120.0..=24.0).contains(&gain) || !(0.0..=120.0).contains(&duck_depth.abs()) {
                return Err(invalid());
            }
            Ok(Clip {
                id: cue.id.clone(), path, kind: cue.kind,
                start: resolved.start_ms * FRAMES_PER_MS, end: resolved.end_ms * FRAMES_PER_MS,
                gain: linear_gain(gain),
                fade_in: cue.fade_in_ms.unwrap_or(0).min(cue.duration_ms) * FRAMES_PER_MS,
                fade_out: cue.fade_out_ms.unwrap_or(0).min(cue.duration_ms) * FRAMES_PER_MS,
                loop_audio: cue.loop_audio.unwrap_or(false),
                duck_gain: linear_gain(-duck_depth.abs()),
                hold_ms: cue.duck.as_ref().map_or(1150, |duck| duck.hold_ms),
            })
        })())
    }).collect()
}

fn ffmpeg() -> Command {
    let mut command = Command::new("ffmpeg");
    command.env_remove("FFREPORT").stdin(Stdio::null()).args([
        "-nostdin",
        "-hide_banner",
        "-nostats",
        "-n",
    ]);
    command
}

fn execute(mut command: Command, stage: &'static str) -> Result<Output, Value> {
    let output = command.output().map_err(ffmpeg_start_error)?;
    if !output.status.success() {
        return Err(
            json!({"code":"ffmpeg_failed", "stage":stage, "exit_status":output.status.code()}),
        );
    }
    Ok(output)
}

fn ffmpeg_start_error(error: io::Error) -> Value {
    if error.kind() == io::ErrorKind::NotFound {
        failure("ffmpeg_not_found", "Install FFmpeg and add it to PATH.")
    } else {
        failure("ffmpeg_start_failed", "Failed to start FFmpeg.")
    }
}

fn decode(clip: &Clip, path: &Path) -> Result<u64, Value> {
    let mut command = ffmpeg();
    let duration = (clip.end - clip.start) / FRAMES_PER_MS;
    command
        .args([
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            MEDIA_FORMATS,
            "-i",
        ])
        .arg(&clip.path)
        .args([
            "-map",
            "0:a:0",
            "-t",
            &format!("{:.3}", duration as f64 / 1000.0),
            "-c:a",
            "pcm_f32le",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-f",
            "f32le",
        ])
        .arg(path);
    execute(command, "decode").map_err(|mut error| {
        error["cue_id"] = json!(clip.id);
        error
    })?;
    let frames = fs::metadata(path).map_err(io_failure)?.len() / FRAME_BYTES;
    if frames == 0 {
        return Err(cue_failure(
            "mix_empty_audio",
            "Audio cue has no decoded samples.",
            &clip.id,
        ));
    }
    Ok(frames.min(clip.end - clip.start))
}

struct Active<'a> {
    clip: &'a Clip,
    path: &'a Path,
    samples: Option<BufReader<File>>,
    frames: u64,
    cursor: u64,
    hold_until: u64,
}

impl<'a> Active<'a> {
    fn open(clip: &'a Clip, path: &'a Path, frames: u64) -> Self {
        Self {
            clip,
            path,
            samples: None,
            frames,
            cursor: 0,
            hold_until: 0,
        }
    }

    fn accumulate(&mut self, start: u64, output: &mut [[f32; 2]], gain: f32) -> Result<(), Value> {
        let first = self.clip.start.max(start);
        let last = self.clip.end.min(start + output.len() as u64);
        if first >= last {
            return Ok(());
        }
        let mut buffer = [0u8; BLOCK * FRAME_BYTES as usize];
        let mut at = first;
        while at < last {
            if self.cursor == self.frames {
                if !self.clip.loop_audio {
                    self.samples = None;
                    break;
                }
                self.samples = None;
                self.cursor = 0;
            }
            if self.samples.is_none() {
                self.samples = Some(BufReader::new(File::open(self.path).map_err(io_failure)?));
            }
            let count = (last - at).min(self.frames - self.cursor) as usize;
            let bytes = &mut buffer[..count * FRAME_BYTES as usize];
            self.samples
                .as_mut()
                .unwrap()
                .read_exact(bytes)
                .map_err(io_failure)?;
            let index = (at - start) as usize;
            for (offset, raw) in bytes.chunks_exact(FRAME_BYTES as usize).enumerate() {
                let frame = at + offset as u64;
                let fade_in = ramp(frame - self.clip.start, self.clip.fade_in);
                let fade_out = ramp(self.clip.end - frame - 1, self.clip.fade_out);
                let scale = gain * self.clip.gain * fade_in.min(fade_out);
                for (channel, sample) in output[index + offset].iter_mut().enumerate() {
                    let pos = channel * 4;
                    let value = f32::from_le_bytes(raw[pos..pos + 4].try_into().unwrap());
                    if value.is_finite() {
                        *sample += value * scale;
                    }
                }
            }
            self.cursor += count as u64;
            at += count as u64;
        }
        Ok(())
    }
}

fn ramp(position: u64, frames: u64) -> f32 {
    if position >= frames || frames <= 1 {
        1.0
    } else {
        position as f32 / (frames - 1) as f32
    }
}

fn peak(samples: &[[f32; 2]]) -> f32 {
    samples
        .iter()
        .flatten()
        .map(|sample| sample.abs())
        .fold(0.0, f32::max)
}

fn render_pcm(
    clips: &[Clip],
    scratch: &Path,
    duration_ms: u64,
    variants: &[Variant],
    sfx_ceiling_db: f64,
) -> Result<Vec<f32>, Value> {
    let mut decoded = Vec::new();
    for (index, clip) in clips.iter().enumerate() {
        let path = scratch.join(format!("clip-{index}.pcm"));
        let frames = decode(clip, &path)?;
        decoded.push((path, frames));
    }
    let mut writers = variants
        .iter()
        .map(|v| File::create(scratch.join(format!("{}.pcm", v.name()))).map(BufWriter::new))
        .collect::<Result<Vec<_>, _>>()
        .map_err(io_failure)?;
    let mut peak_levels = vec![0.0f32; variants.len()];
    let duration = duration_ms * FRAMES_PER_MS;
    let limit = linear_gain(sfx_ceiling_db);
    let voice_threshold = linear_gain(-46.0);
    let mut active = Vec::new();
    let mut waiting = clips.iter().zip(&decoded).peekable();
    for start in (0..duration).step_by(BLOCK) {
        let length = (duration - start).min(BLOCK as u64) as usize;
        let mut voice = [[0.0; 2]; BLOCK];
        let mut fx = [[0.0; 2]; BLOCK];
        let mut song = [[0.0; 2]; BLOCK];
        let mut bed = [[0.0; 2]; BLOCK];
        let end = start + length as u64;
        while waiting.peek().is_some_and(|(clip, _)| clip.start < end) {
            let (clip, (path, frames)) = waiting.next().unwrap();
            active.push(Active::open(clip, path, *frames));
        }
        for item in &mut active {
            let destination = match item.clip.kind {
                CueKind::Speech => &mut voice,
                CueKind::Sfx => &mut fx,
                CueKind::Song => &mut song,
                _ => continue,
            };
            item.accumulate(start, &mut destination[..length], 1.0)?;
        }
        let voice_peak = peak(&voice[..length]);
        let has_voice = voice_peak > voice_threshold;
        let fx_peak = peak(&fx[..length]);
        let fx_gain = if has_voice && fx_peak > 0.0 {
            ((limit - voice_peak).max(0.0) / fx_peak).min(1.0)
        } else {
            1.0
        };
        for item in active
            .iter_mut()
            .filter(|item| item.clip.kind == CueKind::MusicBed)
        {
            if has_voice {
                item.hold_until =
                    end.saturating_add(item.clip.hold_ms.saturating_mul(FRAMES_PER_MS));
            }
            let gain = if start < item.hold_until {
                item.clip.duck_gain
            } else {
                1.0
            };
            item.accumulate(start, &mut bed[..length], gain)?;
        }
        active.retain(|item| item.clip.end > end);
        let mut output = [0u8; BLOCK * FRAME_BYTES as usize];
        for (index, (writer, variant)) in writers.iter_mut().zip(variants).enumerate() {
            for frame in 0..length {
                for channel in 0..2 {
                    let mut sample =
                        voice[frame][channel] + fx[frame][channel] * fx_gain + song[frame][channel];
                    if variant.includes_beds() {
                        sample += bed[frame][channel];
                    }
                    peak_levels[index] = peak_levels[index].max(sample.abs());
                    let at = frame * FRAME_BYTES as usize + channel * 4;
                    output[at..at + 4].copy_from_slice(&sample.to_le_bytes());
                }
            }
            writer
                .write_all(&output[..length * FRAME_BYTES as usize])
                .map_err(io_failure)?;
        }
    }
    for mut writer in writers {
        writer.flush().map_err(io_failure)?;
    }
    Ok(peak_levels)
}

#[derive(Clone, Copy)]
struct Target {
    lufs: f64,
    true_peak: f64,
}

impl Target {
    fn new(project: &Project) -> Result<Self, Value> {
        let target = project.loudness.as_ref().map_or(
            Self {
                lufs: -16.0,
                true_peak: -1.5,
            },
            |mix| Self {
                lufs: mix.lufs,
                true_peak: mix.true_peak,
            },
        );
        if !(-70.0..=-5.0).contains(&target.lufs) || !(-9.0..=0.0).contains(&target.true_peak) {
            return Err(failure(
                "mix_invalid_loudness",
                "Loudness must be between -70 and -5 LUFS. True peak must be between -9 and 0 dBTP.",
            ));
        }
        Ok(target)
    }

    fn filter(self) -> String {
        format!("loudnorm=I={}:TP={}:LRA=11", self.lufs, self.true_peak)
    }
}

struct Measurement {
    integrated: Option<f64>,
    range: Option<f64>,
    true_peak: Option<f64>,
    threshold: Option<f64>,
    offset: Option<f64>,
}

fn input_command(path: &Path, raw: bool) -> Command {
    let mut command = ffmpeg();
    command.args(["-loglevel", "info", "-protocol_whitelist", "file"]);
    if raw {
        command.args(["-f", "f32le", "-ar", "48000", "-ac", "2"]);
    } else {
        command.args(["-f", "mp3"]);
    }
    command.arg("-i").arg(path).args(["-map", "0:a:0"]);
    command
}

fn with_gain(filter: &str, gain_db: f64) -> String {
    if gain_db == 0.0 {
        return filter.to_owned();
    }
    let gain = format!("volume={gain_db:.6}dB");
    if filter.is_empty() {
        gain
    } else {
        format!("{gain},{filter}")
    }
}

fn measure(path: &Path, raw: bool, target: Target, gain_db: f64) -> Result<Measurement, Value> {
    let mut command = input_command(path, raw);
    command.args([
        "-af",
        &with_gain(&format!("{}:print_format=json", target.filter()), gain_db),
        "-f",
        "null",
        "-",
    ]);
    let output = execute(command, "measure")?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let response: Value = stderr
        .rfind('{')
        .and_then(|start| {
            let body = &stderr[start..];
            body.find('}')
                .and_then(|end| serde_json::from_str(&body[..=end]).ok())
        })
        .ok_or_else(|| {
            failure(
                "mix_invalid_measurement",
                "FFmpeg loudnorm did not return valid measurements.",
            )
        })?;
    let metric = |key: &str| {
        response[key]
            .as_str()
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|value| value.is_finite())
    };
    Ok(Measurement {
        integrated: metric("input_i"),
        range: metric("input_lra"),
        true_peak: metric("input_tp"),
        threshold: metric("input_thresh"),
        offset: metric("target_offset"),
    })
}

fn decoded_frames(path: &Path) -> Result<u64, Value> {
    const STEREO_S16_FRAME_BYTES: u64 = 4;
    let mut child = input_command(path, false)
        .args([
            "-loglevel",
            "error",
            "-c:a",
            "pcm_s16le",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-f",
            "s16le",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(ffmpeg_start_error)?;
    // Count decoded PCM bytes directly. FFmpeg progress timestamps for the
    // null muxer can be zero, and MP3 container duration includes padding.
    let mut stdout = child.stdout.take().expect("FFmpeg stdout is piped");
    let bytes = io::copy(&mut stdout, &mut io::sink());
    if bytes.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(io_failure)?;
    let bytes = bytes.map_err(io_failure)?;
    if !status.success() {
        return Err(json!({"code":"ffmpeg_failed","stage":"duration","exit_status":status.code()}));
    }
    if bytes % STEREO_S16_FRAME_BYTES != 0 {
        return Err(failure(
            "mix_invalid_measurement",
            "Decoded audio does not contain whole stereo sample frames.",
        ));
    }
    Ok(bytes / STEREO_S16_FRAME_BYTES)
}

fn normalization_filter(measured: &Measurement, encoder_target: Target) -> Option<String> {
    match (
        measured.integrated,
        measured.range,
        measured.true_peak,
        measured.threshold,
        measured.offset,
    ) {
        (Some(i), Some(lra), Some(tp), Some(thresh), Some(offset)) => Some(format!(
            "{}:measured_I={i}:measured_LRA={lra}:measured_TP={tp}:measured_thresh={thresh}:offset={offset}:linear=true",
            encoder_target.filter()
        )),
        _ => None,
    }
}

fn encode_mp3(pcm: &Path, mp3: &Path, gain_db: f64) -> Result<(), Value> {
    let mut command = input_command(pcm, true);
    if gain_db != 0.0 {
        command.args(["-af", &with_gain("", gain_db)]);
    }
    command
        .args([
            "-map_metadata",
            "-1",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "192k",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-threads",
            "1",
        ])
        .arg(mp3);
    execute(command, "encode")?;
    Ok(())
}

fn loudness_needs_correction(delta: f64) -> bool {
    // FFmpeg reports measurements to a hundredth of a decibel. Keep the
    // closed tolerance interval despite rounding in binary floating point.
    delta.abs() > LOUDNESS_TOLERANCE_LU + 1e-9
}

fn correction_gain(measured: &Measurement, target: Target) -> Option<f64> {
    let margin = target.true_peak - measured.true_peak?;
    let delta = measured.integrated.map(|i| target.lufs - i);
    if margin < 0.0 {
        // MP3 coefficients can change slightly on the next encode. Add
        // some reserve when a candidate already exceeds the ceiling.
        return Some(delta.unwrap_or(0.0).min(margin - 0.05));
    }
    let delta = delta.filter(|d| loudness_needs_correction(*d))?;
    let correction = delta.min(margin - 0.02);
    // When the available headroom is exhausted, a gain increase would
    // require additional limiting. Keep the peak-compliant result.
    (correction.signum() == delta.signum() && correction.abs() >= 0.02).then_some(correction)
}

fn delivered_loudness_error(measured: &Measurement, target: Target) -> f64 {
    if measured
        .true_peak
        .is_some_and(|peak| peak <= target.true_peak)
    {
        measured
            .integrated
            .map_or(f64::INFINITY, |lufs| (lufs - target.lufs).abs())
    } else {
        f64::INFINITY
    }
}

fn master(
    pcm: &Path,
    mp3: &Path,
    timeline_ms: u64,
    target: Target,
    premix_peak: f32,
) -> Result<Value, Value> {
    // The raw float sum preserves samples above full scale. Bring the
    // whole mix below full scale before both normalization passes.
    let premix_gain_db = (-1.0 - 20.0 * f64::from(premix_peak).log10()).min(0.0);
    let encoder_target = Target {
        true_peak: (target.true_peak - 0.2).max(-9.0),
        ..target
    };
    let measured = measure(pcm, true, encoder_target, premix_gain_db)?;
    let statistics = normalization_filter(&measured, encoder_target);
    let filter = with_gain(statistics.as_deref().unwrap_or_default(), premix_gain_db);
    let normalized = mp3.with_extension("f32le");
    let mut command = input_command(pcm, true);
    if !filter.is_empty() {
        command.args(["-af", &filter]);
    }
    command
        .args([
            "-c:a",
            "pcm_f32le",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-f",
            "f32le",
        ])
        .arg(&normalized);
    execute(command, "normalize")?;

    // Measure the delivered format, including changes introduced by the
    // encoder. Every attempt starts from the same uncompressed master.
    let best_mp3 = mp3.with_extension("candidate.mp3");
    let mut best = None::<(Measurement, f64)>;
    let mut gain_db = 0.0;
    let mut attempt = 1;
    let mastered = loop {
        encode_mp3(&normalized, mp3, gain_db)?;
        let candidate = measure(mp3, false, target, 0.0)?;
        let error = delivered_loudness_error(&candidate, target);
        if let Some(adjustment) =
            correction_gain(&candidate, target).filter(|_| attempt < MAX_ENCODE_ATTEMPTS)
        {
            let best_error = best.as_ref().map_or(f64::INFINITY, |(previous, _)| {
                delivered_loudness_error(previous, target)
            });
            if error < best_error {
                fs::rename(mp3, &best_mp3).map_err(io_failure)?;
                best = Some((candidate, gain_db));
            } else {
                fs::remove_file(mp3).map_err(io_failure)?;
            }
            gain_db += adjustment;
            attempt += 1;
            continue;
        }
        if let Some((previous, previous_gain)) = best {
            if delivered_loudness_error(&previous, target) < error {
                fs::rename(best_mp3, mp3).map_err(io_failure)?;
                gain_db = previous_gain;
                break previous;
            }
            fs::remove_file(best_mp3).map_err(io_failure)?;
        }
        break candidate;
    };
    fs::remove_file(normalized).map_err(io_failure)?;
    if mastered.true_peak.is_some_and(|tp| tp > target.true_peak) {
        return Err(json!({
            "code":"mix_true_peak_above_target",
            "true_peak_dbtp":mastered.true_peak,
            "target_true_peak_dbtp":target.true_peak,
            "encode_attempts":attempt,
        }));
    }
    let frames = decoded_frames(mp3)?;
    let decoded_ms = (frames + FRAMES_PER_MS / 2) / FRAMES_PER_MS;
    if frames.abs_diff(timeline_ms * FRAMES_PER_MS) > 10 * FRAMES_PER_MS {
        return Err(
            json!({"code":"mix_duration_mismatch","expected_ms":timeline_ms,"decoded_ms":decoded_ms}),
        );
    }
    let mut warnings = Vec::new();
    if statistics.is_none() || mastered.integrated.is_none() || mastered.true_peak.is_none() {
        warnings.push("loudness_measurement_unavailable");
    }
    if mastered
        .integrated
        .is_some_and(|i| loudness_needs_correction(i - target.lufs))
    {
        warnings.push("loudness_outside_tolerance");
    }
    Ok(json!({
        "duration_ms":decoded_ms,
        "lufs":mastered.integrated,
        "lra":mastered.range,
        "true_peak_dbtp":mastered.true_peak,
        "loudness_delta_lu":mastered.integrated.map(|i| i-target.lufs),
        "premix_gain_db":premix_gain_db,
        "encoder_gain_db":gain_db,
        "encode_attempts":attempt,
        "warnings":warnings,
    }))
}

fn basename(id: &str) -> Result<&str, Value> {
    // An episode ID becomes a filename component, never a path.
    if id.is_empty()
        || id.starts_with('.')
        || id.len() > 120
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return Err(failure(
            "mix_invalid_episode_id",
            "Mix filenames require an episode ID with letters, digits, dots, underscores or hyphens.",
        ));
    }
    Ok(id)
}

fn output_names(id: &str, variants: &[Variant], pretty: bool) -> Vec<String> {
    let mut names: Vec<_> = variants
        .iter()
        .map(|variant| format!("{id}-{}.mp3", variant.name()))
        .collect();
    names.push(format!("{id}-mix-report.json"));
    if pretty {
        names.push(format!("{id}-timeline.md"));
    }
    names
}

fn verify_outputs(
    dir: &Path,
    names: &[String],
    project: &Path,
    clips: &[Clip],
) -> Result<(), Value> {
    for name in names {
        let path = dir.join(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => {
                let target = local_path(&path)?;
                if target == project || clips.iter().any(|clip| clip.path == target) {
                    return Err(failure(
                        "mix_output_conflict",
                        "A mix target is also a project input.",
                    ));
                }
            }
            Ok(_) => {
                return Err(failure(
                    "mix_output_conflict",
                    "Mix targets must be regular files.",
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_failure(error)),
        }
    }
    Ok(())
}

fn human_timeline(timeline: &Timeline) -> String {
    use std::fmt::Write as _;
    let mut markdown = String::from(
        "# Audio timeline\n\n| Cue | Start (ms) | End (ms) |\n| --- | ---: | ---: |\n",
    );
    for cue in &timeline.cues {
        let id = cue.id.replace(['\r', '\n', '|', '<', '>'], " ");
        let _ = writeln!(markdown, "| {id} | {} | {} |", cue.start_ms, cue.end_ms);
    }
    markdown
}

pub(crate) fn render_lock_dir() -> Result<PathBuf, Value> {
    let override_dir = std::env::var_os("SCENECHIME_LOCK_DIR").map(PathBuf::from);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};

        unsafe extern "C" {
            fn geteuid() -> u32;
        }

        // POSIX geteuid takes no arguments and returns the process user ID.
        let uid = unsafe { geteuid() };
        let directory =
            override_dir.unwrap_or_else(|| Path::new("/tmp").join(format!("scenechime-{uid}")));
        if !directory.is_absolute() || is_network_or_device(&directory) {
            return Err(failure(
                "render_lock_invalid",
                "The render lock directory must be an absolute local path.",
            ));
        }
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        match builder.create(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(io_failure(error)),
        }
        let metadata = fs::symlink_metadata(&directory).map_err(io_failure)?;
        if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
            return Err(failure(
                "render_lock_invalid",
                "The render lock directory must be private and owned by the current user.",
            ));
        }
        local_path(&directory)
    }
    #[cfg(not(unix))]
    {
        let directory = match override_dir {
            Some(path) => path,
            None => {
                let profile = std::env::var_os("LOCALAPPDATA").ok_or_else(|| {
                    failure(
                        "render_lock_invalid",
                        "Set LOCALAPPDATA or SCENECHIME_LOCK_DIR to a local directory.",
                    )
                })?;
                PathBuf::from(profile).join("SceneChime").join("locks")
            }
        };
        if !directory.is_absolute() || is_network_or_device(&directory) {
            return Err(failure(
                "render_lock_invalid",
                "The render lock directory must be an absolute local path.",
            ));
        }
        fs::create_dir_all(&directory).map_err(io_failure)?;
        if !fs::symlink_metadata(&directory)
            .map_err(io_failure)?
            .is_dir()
        {
            return Err(failure(
                "render_lock_invalid",
                "The render lock directory must be a regular directory.",
            ));
        }
        local_path(&directory)
    }
}

/// Hold the returned file for the duration of a render. SceneChime processes
/// share the same per-user lock directory independently of temporary storage.
pub fn acquire_render_lock() -> Result<File, Value> {
    let path = render_lock_dir()?.join(".scenechime-render.scenechime.lock");
    let invalid = || {
        failure(
            "render_lock_invalid",
            "The render lock must be a regular file.",
        )
    };
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() => return Err(invalid()),
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(io_failure(error));
        }
        _ => {}
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(io_failure)?;
    fs2::FileExt::try_lock_exclusive(&file).map_err(|error| {
        if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
            failure("render_busy", "A SceneChime render is already running.")
        } else {
            failure(
                "render_lock_failed",
                "Could not acquire the SceneChime render lock.",
            )
        }
    })?;
    Ok(file)
}

/// Mix a declarative project and return a compact report for the CLI and MCP.
pub fn run(args: &[String]) -> Result<Value, Value> {
    let options = Options::parse(args)?;
    let project_path = local_path(options.project)?;
    let project = load_project(&project_path).map_err(|error| json!(error))?;
    let timeline = timeline::resolve(&project).map_err(|error| json!(error))?;
    if timeline.audio_duration_ms == 0
        || timeline
            .audio_duration_ms
            .checked_mul(FRAMES_PER_MS * FRAME_BYTES)
            .is_none()
    {
        return Err(failure(
            "mix_invalid_duration",
            "The audio timeline must have a positive, representable duration.",
        ));
    }
    let directory = project_path.parent().ok_or_else(usage)?;
    let output_dir = local_path(options.output_dir.unwrap_or(directory))?;
    if !output_dir.is_dir() {
        return Err(failure(
            "mix_output_dir_invalid",
            "The mix output directory must already exist.",
        ));
    }
    let id = basename(&project.episode_id)?;
    let names = output_names(id, &options.variants, options.human_timeline);
    let clips = clips(
        &project,
        &timeline,
        directory,
        options.variants.iter().any(|v| v.includes_beds()),
    )?;
    verify_outputs(&output_dir, &names, &project_path, &clips)?;
    let target = Target::new(&project)?;
    let sfx_ceiling_db = project.sfx_ceiling_db.unwrap_or(-1.6);
    if !(-120.0..=0.0).contains(&sfx_ceiling_db) {
        return Err(failure(
            "mix_invalid_sfx_ceiling",
            "SFX ceiling must be between -120 and 0 dBFS.",
        ));
    }
    if options.dry_run {
        let planned: Vec<_> = names.iter().map(|name| json!({"file":output_dir.join(name),"replaces":output_dir.join(name).exists()})).collect();
        return Ok(
            json!({"ok":true,"dry_run":true,"duration_ms":timeline.audio_duration_ms,"estimated_credits":0,"audio_cues":clips.len(),"outputs":planned}),
        );
    }

    let temp_root = local_path(&std::env::temp_dir())?;
    let _guard = acquire_render_lock()?;
    verify_outputs(&output_dir, &names, &project_path, &clips)?;
    let needed = clips
        .iter()
        .map(|clip| (clip.end - clip.start).saturating_mul(FRAME_BYTES))
        .fold(0u64, u64::saturating_add)
        .saturating_add(
            timeline
                .audio_duration_ms
                .saturating_mul(FRAMES_PER_MS * FRAME_BYTES)
                .saturating_mul(options.variants.len() as u64 + 1),
        )
        .saturating_add(
            timeline
                .audio_duration_ms
                .saturating_mul(30)
                .saturating_mul(options.variants.len() as u64 + 1),
        );
    if fs2::available_space(&temp_root).map_err(io_failure)? < needed {
        return Err(failure(
            "mix_space_insufficient",
            "The temporary directory has insufficient space for mix data.",
        ));
    }
    let scratch = tempfile::tempdir_in(&temp_root).map_err(io_failure)?;
    let peak_levels = render_pcm(
        &clips,
        scratch.path(),
        timeline.audio_duration_ms,
        &options.variants,
        sfx_ceiling_db,
    )?;
    let mut results = Vec::new();
    for (index, variant) in options.variants.iter().enumerate() {
        let pcm = scratch.path().join(format!("{}.pcm", variant.name()));
        let mut result = master(
            &pcm,
            &scratch.path().join(&names[index]),
            timeline.audio_duration_ms,
            target,
            peak_levels[index],
        )?;
        result["variant"] = json!(variant.name());
        result["file"] = json!(names[index]);
        results.push(result);
    }

    let by_id: HashMap<_, _> = project
        .cues
        .iter()
        .map(|cue| (cue.id.as_str(), cue))
        .collect();
    let line_starts: serde_json::Map<String, Value> = timeline
        .cues
        .iter()
        .filter(|cue| cue.kind == CueKind::Speech)
        .map(|cue| {
            (
                by_id[cue.id.as_str()]
                    .line_id
                    .as_deref()
                    .unwrap_or(&cue.id)
                    .to_owned(),
                json!(cue.start_ms),
            )
        })
        .collect();
    let report = json!({
        "schema_version":1,
        "episode_id":id,
        "audio_duration_ms":timeline.audio_duration_ms,
        "targets":{"lufs":target.lufs,"true_peak_dbtp":target.true_peak,"sfx_ceiling_db":sfx_ceiling_db},
        "variants":results,
        "line_starts_ms":line_starts,
        "timeline":timeline
    });
    let count = options.variants.len();
    let report_bytes = serde_json::to_vec_pretty(&report).map_err(|_| {
        failure(
            "serialization_failed",
            "Could not serialize the mix report.",
        )
    })?;
    let mut writes = Vec::new();
    for name in &names[..count] {
        let data = fs::read(scratch.path().join(name)).map_err(io_failure)?;
        writes.push(backup::write(&output_dir.join(name), &data, false)?);
    }
    if options.human_timeline {
        writes.push(backup::write(
            &output_dir.join(&names[count + 1]),
            human_timeline(&timeline).as_bytes(),
            false,
        )?);
    }
    let report_path = output_dir.join(&names[count]);
    writes.push(backup::write(&report_path, &report_bytes, false)?);
    Ok(
        json!({"ok":true,"duration_ms":timeline.audio_duration_ms,"variants":results,"report":report_path,"writes":writes}),
    )
}
