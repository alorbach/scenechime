//! Credit-gated ElevenLabs synthesis and a local take ledger.
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    ProjectFormat, backup,
    model::{CastMember, Cue, CueKind, Project},
    timeline,
};

const KEY: &str = "ELEVENLABS_API_KEY";
const ORIGIN: &str = "https://api.elevenlabs.io";
const MAX_TEXT: usize = 5_000;
const DEFAULT_BUDGET: u64 = 1_000;
const MAX_WAV: u64 = 64 * 1024 * 1024;

fn error(code: &'static str, message: &'static str) -> Value {
    json!({"code":code,"message":message})
}

fn usage() -> Value {
    error(
        "invalid_arguments",
        "Use tts <project> [--lines id,id | --retake id --reason text [--fallback text]] [--max-credits N] [--retry-uncertain] [--dry-run | --apply].",
    )
}

#[derive(Default)]
struct Options {
    apply: bool,
    budget: Option<u64>,
    lines: BTreeSet<String>,
    retake: Option<String>,
    reason: Option<String>,
    fallback: Option<String>,
    retry_uncertain: bool,
}

impl Options {
    fn parse(flags: &[String]) -> Result<Self, Value> {
        let mut options = Self::default();
        let mut seen = BTreeSet::new();
        let mut flags = flags.iter().map(String::as_str);
        while let Some(flag) = flags.next() {
            if !seen.insert(flag) {
                return Err(usage());
            }
            match flag {
                "--apply" => options.apply = true,
                "--dry-run" => {}
                "--retry-uncertain" => options.retry_uncertain = true,
                "--max-credits" => {
                    options.budget = Some(
                        flags
                            .next()
                            .and_then(|v| v.parse().ok())
                            .ok_or_else(usage)?,
                    );
                }
                "--lines" => {
                    for line in flags.next().ok_or_else(usage)?.split(',') {
                        let line = line.trim();
                        if line.is_empty() || !options.lines.insert(line.to_owned()) {
                            return Err(usage());
                        }
                    }
                }
                "--retake" => options.retake = Some(flag_value(flags.next())?),
                "--reason" => options.reason = Some(flag_value(flags.next())?),
                "--fallback" => options.fallback = Some(flag_value(flags.next())?),
                _ => return Err(usage()),
            }
        }
        if (options.apply && seen.contains("--dry-run"))
            || (options.retake.is_some() && !options.lines.is_empty())
            || options.retake.is_some() != options.reason.is_some()
            || (options.fallback.is_some() && options.retake.is_none())
        {
            return Err(usage());
        }
        if let Some(retake) = &options.retake {
            options.lines.insert(retake.clone());
        }
        Ok(options)
    }
}

fn flag_value(input: Option<&str>) -> Result<String, Value> {
    input
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with("--") && s.len() <= MAX_TEXT)
        .map(str::to_owned)
        .ok_or_else(usage)
}

fn forbidden_path(path: &Path) -> bool {
    let path = path.to_string_lossy();
    path.starts_with("//") || path.starts_with("\\\\")
}

fn safe_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn project_file(path: &Path) -> Result<PathBuf, Value> {
    let invalid = || {
        error(
            "project_read_failed",
            "Expected a regular local project file.",
        )
    };
    if forbidden_path(path) || !fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        return Err(invalid());
    }
    let canonical = fs::canonicalize(path).map_err(|_| invalid())?;
    // Windows canonical paths use the extended-length prefix. Strip it for local drive paths.
    #[cfg(windows)]
    let canonical = {
        let string = canonical.to_string_lossy();
        match string.strip_prefix("\\\\?\\") {
            Some(path) if path.as_bytes().get(1) == Some(&b':') => PathBuf::from(path),
            _ => canonical,
        }
    };
    if forbidden_path(&canonical) {
        return Err(invalid());
    }
    Ok(canonical)
}

fn fingerprint(bytes: &[u8]) -> String {
    // Collision checks compare the full request stored in the ledger.
    let hash = bytes.iter().fold(0xcbf29ce484222325u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
    });
    format!("{hash:016x}")
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Request {
    cue: String,
    speaker: String,
    original: String,
    spoken: String,
    voice: String,
    model: String,
    settings: Value,
    reason: Option<String>,
    fallback: bool,
}

impl Request {
    fn fingerprint(&self) -> String {
        fingerprint(&serde_json::to_vec(self).expect("serializable request"))
    }

    fn characters(&self) -> usize {
        self.spoken.chars().count()
    }

    fn reserve(&self) -> u64 {
        // Count UTF-8 bytes to reserve at least one credit for each submitted character.
        self.spoken.len() as u64
    }

    fn payload(&self) -> Value {
        let mut payload = json!({"text":self.spoken,"model_id":self.model});
        if !self
            .settings
            .as_object()
            .is_some_and(serde_json::Map::is_empty)
        {
            payload["voice_settings"] = self.settings.clone();
        }
        payload
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn pronounce(text: &str, cast: &CastMember) -> String {
    let mut result = String::new();
    let mut offset = 0;
    while offset < text.len() {
        let suffix = &text[offset..];
        let substitution = if text[..offset].chars().next_back().is_some_and(is_word) {
            None
        } else {
            cast.pronunciation
                .iter()
                .filter(|(from, _)| {
                    !from.is_empty()
                        && suffix
                            .strip_prefix(from.as_str())
                            .is_some_and(|rest| !rest.chars().next().is_some_and(is_word))
                })
                .max_by_key(|(from, _)| from.len())
        };
        if let Some((from, to)) = substitution {
            result.push_str(to);
            offset += from.len();
        } else {
            let c = suffix.chars().next().expect("nonempty suffix");
            result.push(c);
            offset += c.len_utf8();
        }
    }
    result
}

fn request(
    project: &Project,
    cue: &Cue,
    options: &Options,
    fallback: bool,
) -> Result<Request, Value> {
    let invalid_cast = || {
        error(
            "tts_cast_invalid",
            "Set an ElevenLabs voice ID and valid settings for every selected speaker.",
        )
    };
    let speaker = cue.speaker.as_deref().ok_or_else(invalid_cast)?;
    let cast = project.cast.get(speaker).ok_or_else(invalid_cast)?;
    if !matches!(cast.provider.as_deref(), None | Some("elevenlabs")) {
        return Err(error(
            "tts_provider_unsupported",
            "The configured speech provider is unsupported.",
        ));
    }
    let voice = cast
        .voice_id
        .as_deref()
        .filter(|v| safe_token(v))
        .ok_or_else(invalid_cast)?;
    let model = cast.model.as_deref().unwrap_or("eleven_multilingual_v2");
    if !matches!(
        model,
        "eleven_multilingual_v2"
            | "eleven_v3"
            | "eleven_v4"
            | "eleven_v4_turbo"
            | "eleven_flash_v2_5"
            | "eleven_turbo_v2_5"
    ) {
        return Err(error(
            "tts_model_unsupported",
            "Choose a supported ElevenLabs model with a known credit rate.",
        ));
    }
    let original = cue
        .text
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| error("tts_text_missing", "A selected speech cue has no text."))?;
    let wording = if fallback {
        options.fallback.as_deref().expect("selected fallback")
    } else {
        original
    };
    let mut spoken = pronounce(wording, cast);
    if !cast.tags.is_empty() && matches!(model, "eleven_v3" | "eleven_v4" | "eleven_v4_turbo") {
        let mut prefix = String::new();
        for tag in &cast.tags {
            let tag = tag.trim();
            if tag.is_empty() || tag.contains(['[', ']', '\r', '\n']) {
                return Err(invalid_cast());
            }
            prefix.push_str(&format!("[{tag}] "));
        }
        spoken.insert_str(0, &prefix);
    }
    if spoken.trim().is_empty() || spoken.len() > MAX_TEXT {
        return Err(error(
            "tts_text_limit",
            "Keep each spoken line between 1 and 5000 UTF-8 bytes, including text substitutions and tags.",
        ));
    }
    let mut settings = BTreeMap::new();
    if let Some(config) = &cast.settings {
        for (name, value, low, high) in [
            ("stability", config.stability, 0.0, 1.0),
            ("similarity_boost", config.similarity, 0.0, 1.0),
            ("style", config.style, 0.0, 1.0),
            ("speed", config.speed, 0.7, 1.2),
        ] {
            if let Some(value) = value {
                if !(low..=high).contains(&value) {
                    return Err(invalid_cast());
                }
                settings.insert(name, value);
            }
        }
    }
    Ok(Request {
        cue: cue.id.clone(),
        speaker: speaker.to_owned(),
        original: original.to_owned(),
        spoken,
        voice: voice.to_owned(),
        model: model.to_owned(),
        settings: json!(settings),
        reason: options.reason.clone(),
        fallback,
    })
}

struct Job {
    cue: usize,
    primary: Request,
    fallback: Option<Request>,
}

fn jobs(project: &Project, directory: &Path, options: &Options) -> Result<Vec<Job>, Value> {
    let mut jobs = Vec::new();
    let mut matched = BTreeSet::new();
    for (index, cue) in project
        .cues
        .iter()
        .enumerate()
        .filter(|(_, c)| c.kind == CueKind::Speech)
    {
        if !options.lines.is_empty() {
            let selected: Vec<_> = options
                .lines
                .iter()
                .filter(|id| **id == cue.id || cue.line_id.as_ref() == Some(*id))
                .collect();
            if selected.is_empty() {
                continue;
            }
            matched.extend(selected.into_iter().cloned());
        }
        if options.retake.is_none()
            && !cue.placeholder
            && cue.asset.as_ref().is_some_and(|asset| {
                let asset = directory.join(asset);
                // Treat remote references as already assigned, without probing them.
                forbidden_path(&asset) || asset.is_file()
            })
        {
            continue;
        }
        jobs.push(Job {
            cue: index,
            primary: request(project, cue, options, false)?,
            fallback: options
                .fallback
                .as_ref()
                .map(|_| request(project, cue, options, true))
                .transpose()?,
        });
    }
    if matched != options.lines {
        return Err(error(
            "tts_line_not_found",
            "A selected speech cue does not exist.",
        ));
    }
    Ok(jobs)
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Pending,
    Ready,
    Denied,
    Rejected,
    Unusable,
}

#[derive(Clone, Serialize, Deserialize)]
struct Take {
    request: Request,
    asset: String,
    text_hash: String,
    audio_hash: Option<String>,
    state: State,
    duration_ms: Option<u64>,
    actual_credits: Option<u64>,
    reserved_credits: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Ledger {
    takes: BTreeMap<String, Vec<Take>>,
}

struct Store {
    directory: PathBuf,
    asset_directory: String,
    ledger: Ledger,
}

impl Store {
    fn open(project: &Path, apply: bool) -> Result<Self, Value> {
        let invalid = || {
            error(
                "tts_store_failed",
                "The take directory or ledger is not accessible.",
            )
        };
        let parent = project.parent().ok_or_else(invalid)?;
        let name = project
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(invalid)?;
        let asset_directory = format!("takes/{}", fingerprint(name.as_bytes()));
        let mut directory = parent.to_path_buf();
        for part in asset_directory.split('/') {
            directory.push(part);
            match fs::symlink_metadata(&directory) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => return Err(invalid()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if apply {
                        match fs::create_dir(&directory) {
                            Ok(()) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                                if !fs::symlink_metadata(&directory).is_ok_and(|m| m.is_dir()) {
                                    return Err(invalid());
                                }
                            }
                            Err(_) => return Err(invalid()),
                        }
                    }
                }
                Err(_) => return Err(invalid()),
            }
        }
        let ledger_path = directory.join("ledger.json");
        let ledger = match fs::symlink_metadata(&ledger_path) {
            Ok(m) if m.is_file() => fs::read(&ledger_path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .ok_or_else(invalid)?,
            Ok(_) => return Err(invalid()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ledger::default(),
            Err(_) => return Err(invalid()),
        };
        Ok(Self {
            directory,
            asset_directory,
            ledger,
        })
    }

    fn save(&self) -> Result<(), Value> {
        let bytes = serde_json::to_vec_pretty(&self.ledger)
            .map_err(|_| error("tts_store_failed", "Could not serialize the take ledger."))?;
        backup::write(&self.directory.join("ledger.json"), &bytes, false)?;
        Ok(())
    }

    fn path(&self, key: &str, index: usize) -> PathBuf {
        self.directory.join(format!("{key}-{index:03}.wav"))
    }

    fn latest(&self, req: &Request) -> Result<Option<(usize, &Take)>, Value> {
        let Some(attempts) = self.ledger.takes.get(&req.fingerprint()) else {
            return Ok(None);
        };
        if attempts.iter().any(|take| take.request != *req) {
            return Err(error(
                "tts_take_conflict",
                "A local take key belongs to a different request.",
            ));
        }
        Ok(attempts.iter().enumerate().next_back())
    }
}

#[derive(Clone, Copy)]
enum Planned {
    Generate(u64),
    Reuse,
    Rejected,
}

fn plan(store: &Store, req: &Request, options: &Options) -> Result<Planned, Value> {
    let Some((index, take)) = store.latest(req)? else {
        return Ok(Planned::Generate(req.reserve()));
    };
    let is_present = fs::symlink_metadata(store.path(&req.fingerprint(), index))
        .is_ok_and(|m| m.is_file() && m.len() > 44 && m.len() <= MAX_WAV);
    match take.state {
        State::Ready if is_present => Ok(Planned::Reuse),
        State::Ready => Err(error(
            "tts_take_missing",
            "Restore the take recorded in the ledger or request a new retake with a distinct reason.",
        )),
        State::Denied => Ok(Planned::Generate(req.reserve())),
        State::Pending if is_present => Ok(Planned::Reuse),
        State::Pending if options.retry_uncertain => Ok(Planned::Generate(req.reserve())),
        State::Pending => Err(error(
            "tts_request_uncertain",
            "A prior attempt may have charged credits. Review the ledger and use --retry-uncertain to start a fresh attempt.",
        )),
        State::Rejected | State::Unusable => Ok(Planned::Rejected),
    }
}

fn reserve(planned: Planned) -> u64 {
    match planned {
        Planned::Generate(credits) => credits,
        _ => 0,
    }
}

struct Response {
    status: u16,
    credits: Option<u64>,
}

trait Provider {
    fn remaining(&mut self, work: &Path) -> Result<u64, Value>;
    fn synthesize(&mut self, request: &Request, body: &Path) -> Result<Response, Value>;
}

struct ElevenLabs {
    key: String,
}

fn config_value(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    format!("\"{escaped}\"")
}

impl ElevenLabs {
    fn http(
        &self,
        endpoint: &str,
        payload: Option<&Value>,
        response: &Path,
    ) -> Result<Response, Value> {
        let unavailable = || {
            error(
                "tts_transport_failed",
                "Could not complete the ElevenLabs request. Check curl and connectivity before retrying.",
            )
        };

        let mut child = Command::new("curl")
            .args([
                "--disable",
                "--silent",
                "--globoff",
                "--proto",
                "=https",
                "--noproxy",
                "*",
                "--connect-timeout",
                "15",
                "--max-time",
                "180",
                "--max-filesize",
                "16000000",
                "--write-out",
                "\n%{http_code}\n",
                "--config",
                "-",
            ])
            .arg("--output")
            .arg(response)
            .args(["--dump-header", "-"])
            .arg(format!("{ORIGIN}{endpoint}"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_remove(KEY)
            .env_remove("SSLKEYLOGFILE")
            .spawn()
            .map_err(|_| unavailable())?;
        let mut config = format!(
            "header = {}\n",
            config_value(&format!("xi-api-key: {}", self.key))
        );
        if let Some(payload) = payload {
            config.push_str("header = \"Content-Type: application/json\"\n");
            config.push_str(&format!(
                "data-binary = {}\n",
                config_value(&payload.to_string())
            ));
        }
        let sent = child
            .stdin
            .take()
            .is_some_and(|mut stdin| stdin.write_all(config.as_bytes()).is_ok());
        let output = child.wait_with_output().map_err(|_| unavailable())?;
        if !sent || !output.status.success() {
            return Err(unavailable());
        }
        let content = std::str::from_utf8(&output.stdout).map_err(|_| unavailable())?;
        let status = content
            .lines()
            .next_back()
            .and_then(|value| value.trim().parse::<u16>().ok())
            .ok_or_else(unavailable)?;
        let credits = content
            .lines()
            .filter_map(|line| {
                let (name, value) = line.split_once(':')?;
                if !name.eq_ignore_ascii_case("character-cost") {
                    return None;
                }
                let cost: f64 = value.trim().parse().ok()?;
                (cost.is_finite() && (0.0..=1e9).contains(&cost)).then_some(cost.ceil() as u64)
            })
            .next_back();
        Ok(Response { status, credits })
    }
}

fn response_error(status: u16, body: &Path) -> Value {
    let report = fs::read(body)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or_default();
    let codes = [
        "/detail/status",
        "/detail/code",
        "/error/code",
        "/error/type",
        "/status",
    ];
    let has = |names: &[&str]| {
        codes
            .iter()
            .filter_map(|p| report.pointer(p).and_then(Value::as_str))
            .any(|value| names.contains(&value))
    };
    if status == 402
        || has(&[
            "quota_exceeded",
            "insufficient_credits",
            "credit_limit_exceeded",
        ])
    {
        error(
            "credits_exhausted",
            "ElevenLabs has insufficient credits. Completed takes are retained for resume.",
        )
    } else if matches!(status, 401 | 403)
        || has(&[
            "invalid_api_key",
            "missing_api_key",
            "missing_permissions",
            "authentication_error",
        ])
    {
        error(
            "tts_auth_failed",
            "Check ELEVENLABS_API_KEY and the required subscription and synthesis permissions.",
        )
    } else if status == 429 {
        error(
            "tts_rate_limited",
            "ElevenLabs rate-limited the request. Resume after the rate limit clears.",
        )
    } else if matches!(status, 400 | 404 | 422) {
        error(
            "tts_speech_rejected",
            "ElevenLabs rejected the synthesis request. Check the voice, model, settings and wording.",
        )
    } else {
        error(
            "tts_provider_failed",
            "ElevenLabs did not complete the request. Check the take ledger before retrying.",
        )
    }
}

impl Provider for ElevenLabs {
    fn remaining(&mut self, work: &Path) -> Result<u64, Value> {
        let contents = work.join("subscription.json");
        let response = self.http("/v1/user/subscription", None, &contents)?;
        if response.status != 200 {
            return Err(response_error(response.status, &contents));
        }
        let unavailable = || {
            error(
                "tts_credits_unavailable",
                "Could not verify the included ElevenLabs credit balance.",
            )
        };
        let contents = fs::read(contents)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .ok_or_else(unavailable)?;
        let used = contents["character_count"]
            .as_u64()
            .ok_or_else(unavailable)?;
        let limit = contents["character_limit"]
            .as_u64()
            .ok_or_else(unavailable)?;
        Ok(limit.saturating_sub(used))
    }

    fn synthesize(&mut self, request: &Request, body: &Path) -> Result<Response, Value> {
        self.http(
            &format!(
                "/v1/text-to-speech/{}?output_format=mp3_44100_128",
                request.voice
            ),
            Some(&request.payload()),
            body,
        )
    }
}

fn prepare_audio(input: &Path, output: &Path) -> Result<u64, Value> {
    let invalid = || {
        error(
            "tts_audio_unusable",
            "Could not decode speech or find a usable signal after trimming.",
        )
    };
    let edge = "silenceremove=start_periods=1:start_duration=0.01:start_threshold=-42dB:start_silence=0.05";
    let success = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-y",
            "-f",
            "mp3",
            "-i",
        ])
        .arg(input)
        .args([
            "-vn",
            "-af",
            &format!("{edge},areverse,{edge},areverse"),
            "-ac",
            "1",
            "-ar",
            "44100",
            "-c:a",
            "pcm_s16le",
            "-fs",
            "67108864",
        ])
        .arg(output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove(KEY)
        .status()
        .map_err(|_| {
            error(
                "tts_tools_unavailable",
                "FFmpeg must be available to prepare the generated take.",
            )
        })?;
    if !success.success() {
        return Err(invalid());
    }
    duration(output)
}

fn duration(path: &Path) -> Result<u64, Value> {
    let invalid = || {
        error(
            "tts_audio_unusable",
            "The local take has no measurable audio duration.",
        )
    };
    if !fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() > 44 && m.len() <= MAX_WAV)
    {
        return Err(invalid());
    }
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-f",
            "wav",
            "-show_entries",
            "stream=duration",
            "-of",
            "csv=p=0",
            "-i",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .env_remove(KEY)
        .output()
        .map_err(|_| {
            error(
                "tts_tools_unavailable",
                "ffprobe is required to measure the local take.",
            )
        })?;
    let seconds = std::str::from_utf8(&output.stdout)
        .ok()
        .and_then(|text| text.trim().parse::<f64>().ok())
        .ok_or_else(invalid)?;
    if output.status.success() && seconds.is_finite() && (0.001..=800.0).contains(&seconds) {
        Ok((1000.0 * seconds).round() as u64)
    } else {
        Err(invalid())
    }
}

fn media_tools(require_ffmpeg: bool) -> Result<(), Value> {
    for tool in ["ffprobe", "ffmpeg"]
        .into_iter()
        .take(if require_ffmpeg { 2 } else { 1 })
    {
        if !Command::new(tool)
            .arg("-version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .env_remove(KEY)
            .status()
            .is_ok_and(|status| status.success())
        {
            return Err(error(
                "tts_tools_unavailable",
                "Install FFmpeg and ffprobe before generating speech.",
            ));
        }
    }
    Ok(())
}

struct Session<'a> {
    store: &'a mut Store,
    provider: &'a mut dyn Provider,
    options: &'a Options,
    work: &'a Path,
    used: u64,
}

struct ResultTake {
    asset: String,
    duration_ms: u64,
    cached: bool,
}

impl Session<'_> {
    fn get_take(&mut self, req: &Request) -> Result<ResultTake, Value> {
        let key = req.fingerprint();
        if let Planned::Reuse = plan(self.store, req, self.options)? {
            let (index, prior) = self.store.latest(req)?.expect("reusable take");
            let recorded = prior.duration_ms;
            let path = self.store.path(&key, index);
            let ms = duration(&path)?;
            let bytes = fs::read(&path)
                .map_err(|_| error("tts_take_missing", "Could not read the previous take."))?;
            let hash = fingerprint(&bytes);
            if recorded.is_some_and(|value| value != ms)
                || prior
                    .audio_hash
                    .as_ref()
                    .is_some_and(|value| value != &hash)
            {
                return Err(error(
                    "tts_take_changed",
                    "A cached take changed on disk. Restore that take or request a fresh retake.",
                ));
            }
            let take = &mut self.store.ledger.takes.get_mut(&key).expect("attempts")[index];
            if take.state == State::Pending {
                take.duration_ms = Some(ms);
                take.state = State::Ready;
                take.audio_hash = Some(hash);
                self.store.save()?;
            }
            return Ok(self.reference(&key, index, ms, true));
        }
        if matches!(plan(self.store, req, self.options)?, Planned::Rejected) {
            return Err(error(
                "tts_speech_rejected",
                "The take failed earlier. Adjust the request or choose a new retake reason.",
            ));
        }
        let cap = self.options.budget.unwrap_or(DEFAULT_BUDGET);
        if self.used.saturating_add(req.reserve()) > cap {
            return Err(local_budget(self.used.saturating_add(req.reserve()), cap));
        }

        let attempts = self.store.ledger.takes.entry(key.clone()).or_default();
        let index = attempts.len();
        let target = self.store.path(&key, index);
        let asset = self.reference(&key, index, 0, false).asset;
        if !matches!(fs::symlink_metadata(&target), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(error(
                "tts_take_conflict",
                "The next take output is already occupied.",
            ));
        }
        self.store
            .ledger
            .takes
            .get_mut(&key)
            .expect("attempts")
            .push(Take {
                request: req.clone(),
                asset,
                text_hash: fingerprint(req.original.as_bytes()),
                audio_hash: None,
                state: State::Pending,
                duration_ms: None,
                actual_credits: None,
                reserved_credits: req.reserve(),
            });
        self.store.save()?;

        let response = self.work.join("speech.download");
        let audio = self.work.join("prepared.wav");
        let result = self.provider.synthesize(req, &response)?;
        if result.status != 200 {
            let error = response_error(result.status, &response);
            let take = &mut self.store.ledger.takes.get_mut(&key).expect("attempts")[index];
            match error["code"].as_str() {
                Some("tts_speech_rejected") => take.state = State::Rejected,
                Some("credits_exhausted" | "tts_auth_failed" | "tts_rate_limited") => {
                    take.state = State::Denied
                }
                _ => {}
            }
            take.actual_credits = result.credits;
            self.used = self.used.saturating_add(result.credits.unwrap_or(0));
            self.store.save()?;
            return Err(error);
        }
        {
            let take = &mut self.store.ledger.takes.get_mut(&key).expect("attempts")[index];
            take.actual_credits = result.credits;
        }
        self.used = self
            .used
            .saturating_add(result.credits.unwrap_or(req.reserve()));
        self.store.save()?;
        let ms = match prepare_audio(&response, &audio) {
            Ok(ms) => ms,
            Err(error) if error["code"] == "tts_audio_unusable" => {
                self.store.ledger.takes.get_mut(&key).expect("attempts")[index].state =
                    State::Unusable;
                self.store.save()?;
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        let bytes = fs::read(audio)
            .map_err(|_| error("tts_store_failed", "Could not read the prepared take."))?;
        backup::create_or_same(&target, &bytes, false)?;
        let take = &mut self.store.ledger.takes.get_mut(&key).expect("attempts")[index];
        take.state = State::Ready;
        take.duration_ms = Some(ms);
        take.audio_hash = Some(fingerprint(&bytes));
        self.store.save()?;
        Ok(self.reference(&key, index, ms, false))
    }

    fn reference(&self, key: &str, index: usize, duration_ms: u64, cached: bool) -> ResultTake {
        ResultTake {
            asset: format!("{}/{key}-{index:03}.wav", self.store.asset_directory),
            duration_ms,
            cached,
        }
    }
}

fn local_budget(need: u64, available: u64) -> Value {
    json!({"code":"tts_credit_limit","message":"The conservative reservation exceeds --max-credits.","required_credits":need,"max_credits":available})
}

fn report_jobs(
    jobs: &[Job],
    store: &Store,
    options: &Options,
) -> Result<(u64, BTreeMap<String, Value>), Value> {
    let mut by_speaker: BTreeMap<String, Value> = BTreeMap::new();
    let mut required = 0u64;
    for job in jobs {
        let first = plan(store, &job.primary, options)?;
        let mut upper = reserve(first);
        let mut characters = if matches!(first, Planned::Generate(_)) {
            job.primary.characters()
        } else {
            0
        };
        if !matches!(first, Planned::Reuse) {
            if let Some(fallback) = &job.fallback {
                let second = plan(store, fallback, options)?;
                upper += reserve(second);
                if matches!(second, Planned::Generate(_)) {
                    characters += fallback.characters();
                }
            } else if matches!(first, Planned::Rejected) {
                return Err(error(
                    "tts_speech_rejected",
                    "A selected take failed earlier. Adjust its request or choose a distinct retake reason.",
                ));
            }
        }
        required = required.saturating_add(upper);
        let stats = by_speaker
            .entry(job.primary.speaker.clone())
            .or_insert(json!({"lines":0,"characters_to_reserve":0,"estimated_credits":0}));
        stats["lines"] = json!(stats["lines"].as_u64().unwrap_or(0) + 1);
        stats["characters_to_reserve"] =
            json!(stats["characters_to_reserve"].as_u64().unwrap_or(0) + characters as u64);
        stats["estimated_credits"] =
            json!(stats["estimated_credits"].as_u64().unwrap_or(0) + upper);
    }
    Ok((required, by_speaker))
}

fn apply_take(
    project: &mut Project,
    cue: usize,
    request: &Request,
    take: &ResultTake,
    format: ProjectFormat,
    path: &Path,
    source: &mut Vec<u8>,
) -> Result<(), Value> {
    let item = &mut project.cues[cue];
    if item.asset.as_deref() != Some(&take.asset) {
        item.word_marks_ms.clear();
    }
    item.asset = Some(take.asset.clone());
    item.take = Some(take.asset.clone());
    item.source = Some("tts".to_owned());
    item.text_hash = Some(fingerprint(request.original.as_bytes()));
    item.placeholder = false;
    item.duration_ms = take.duration_ms;
    timeline::resolve(project).map_err(|_| {
        error(
            "tts_timing_invalid",
            "The recorded take was saved. Review anchors before linking it to the project.",
        )
    })?;
    let destination = match format {
        ProjectFormat::Json => serde_json::to_vec_pretty(project).ok(),
        ProjectFormat::Yaml => serde_yaml_ng::to_string(project)
            .ok()
            .map(String::into_bytes),
    }
    .ok_or_else(|| error("serialization_failed", "Could not serialize the project."))?;
    backup::write_locked(path, &destination, source)?;
    *source = destination;
    Ok(())
}

fn execute(
    path: &Path,
    options: &Options,
    secret: Option<&str>,
    provider: Option<&mut dyn Provider>,
) -> Result<Value, Value> {
    let format = ProjectFormat::from_path(path).map_err(|_| {
        error(
            "unsupported_project_format",
            "Expected a YAML or JSON project.",
        )
    })?;
    let path = project_file(path)?;
    let _lock = if options.apply {
        Some(backup::lock(&path)?)
    } else {
        None
    };
    let directory = path.parent().expect("canonical project parent");
    let mut source =
        fs::read(&path).map_err(|_| error("project_read_failed", "Could not read the project."))?;
    let raw = std::str::from_utf8(&source)
        .map_err(|_| error("project_parse_failed", "Expected UTF-8 project text."))?;
    if secret.is_some_and(|secret| {
        raw.contains(secret)
            || options
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains(secret))
            || options
                .fallback
                .as_deref()
                .is_some_and(|text| text.contains(secret))
    }) {
        return Err(error(
            "tts_secret_in_input",
            "Remove credentials from the project and command arguments.",
        ));
    }
    let mut project = format
        .parse(raw)
        .map_err(|_| error("project_parse_failed", "Could not parse the project."))?;
    timeline::resolve(&project).map_err(|_| {
        error(
            "tts_timing_invalid",
            "Validate the project timeline before generating speech.",
        )
    })?;
    let jobs = jobs(&project, directory, options)?;
    let mut store = Store::open(&path, false)?;
    let (required, by_speaker) = report_jobs(&jobs, &store, options)?;
    let budget = options.budget.unwrap_or(DEFAULT_BUDGET);
    if !options.apply || jobs.is_empty() {
        return Ok(
            json!({"ok":true,"dry_run":!options.apply,"lines":jobs.len(),"estimated_credits":required,
            "max_credits":budget,"within_limit":required<=budget,"by_speaker":by_speaker}),
        );
    }
    if required > budget {
        return Err(local_budget(required, budget));
    }
    // A changed recording cannot safely retain timestamps from a prior take.
    let mut preview = project.clone();
    for job in &jobs {
        let cue = &mut preview.cues[job.cue];
        let can_keep = store.latest(&job.primary)?.is_some_and(|(index, take)| {
            take.state == State::Ready
                && cue.asset.as_deref()
                    == Some(
                        format!(
                            "{}/{}-{index:03}.wav",
                            store.asset_directory,
                            job.primary.fingerprint()
                        )
                        .as_str(),
                    )
        });
        if !can_keep {
            cue.word_marks_ms.clear();
        }
    }
    timeline::resolve(&preview).map_err(|_| error("tts_word_marks_required", "Resolve word anchors on the selected old takes before generating replacement recordings."))?;
    let workspace = tempfile::tempdir_in(directory).map_err(|_| {
        error(
            "tts_store_failed",
            "Could not create a temporary synthesis directory.",
        )
    })?;
    struct CachedOnly;
    impl Provider for CachedOnly {
        fn remaining(&mut self, _: &Path) -> Result<u64, Value> {
            Ok(0)
        }
        fn synthesize(&mut self, _: &Request, _: &Path) -> Result<Response, Value> {
            Err(error(
                "tts_auth_failed",
                "Set ELEVENLABS_API_KEY in the process environment.",
            ))
        }
    }
    let mut cached = CachedOnly;
    let provider = if required == 0 {
        &mut cached as &mut dyn Provider
    } else {
        provider.ok_or_else(|| {
            error(
                "tts_auth_failed",
                "Set a valid ELEVENLABS_API_KEY in the process environment.",
            )
        })?
    };
    if required != 0 {
        let remaining = provider.remaining(workspace.path())?;
        if remaining < required {
            return Err(
                json!({"code":"credits_exhausted","message":"The included ElevenLabs balance cannot cover the reserved credits.","available_credits":remaining,"required_credits":required}),
            );
        }
    }
    media_tools(required != 0)?;
    store = Store::open(&path, true)?;
    let mut session = Session {
        store: &mut store,
        provider,
        options,
        work: workspace.path(),
        used: 0,
    };
    let mut results = Vec::new();
    for job in &jobs {
        let (request, take) = match session.get_take(&job.primary) {
            Ok(take) => (&job.primary, take),
            Err(error)
                if matches!(
                    error["code"].as_str(),
                    Some("tts_speech_rejected" | "tts_audio_unusable")
                ) && job.fallback.is_some() =>
            {
                let fallback = job.fallback.as_ref().expect("supplied fallback");
                (fallback, session.get_take(fallback)?)
            }
            Err(error) => return Err(error),
        };
        apply_take(
            &mut project,
            job.cue,
            request,
            &take,
            format,
            &path,
            &mut source,
        )?;
        results.push(
            json!({"id":request.cue,"asset":take.asset,"duration_ms":take.duration_ms,
            "cached":take.cached,"fallback":request.fallback}),
        );
    }
    Ok(
        json!({"ok":true,"dry_run":false,"lines":results,"estimated_credits":required,
        "used_credits_or_reserve":session.used,"ledger":format!("{}/ledger.json", session.store.asset_directory)}),
    )
}

pub fn run(args: &[String]) -> Result<Value, Value> {
    let (project, flags) = args.split_first().ok_or_else(usage)?;
    let options = Options::parse(flags)?;
    let key = env::var(KEY).ok().filter(|key| !key.is_empty());
    if key.as_ref().is_some_and(|key| project.contains(key)) {
        return Err(error(
            "tts_secret_in_input",
            "Remove credentials from the project path.",
        ));
    }
    let mut provider = key
        .as_ref()
        .filter(|key| safe_token(key))
        .map(|key| ElevenLabs {
            key: key.to_owned(),
        });
    execute(
        Path::new(project),
        &options,
        key.as_deref(),
        provider.as_mut().map(|p| p as &mut dyn Provider),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct OfflineProvider {
        calls: usize,
        balance: u64,
        mp3: Option<PathBuf>,
    }

    impl Provider for OfflineProvider {
        fn remaining(&mut self, _: &Path) -> Result<u64, Value> {
            Ok(self.balance)
        }

        fn synthesize(&mut self, _: &Request, body: &Path) -> Result<Response, Value> {
            self.calls += 1;
            if self.calls == 2 {
                fs::write(
                    body,
                    br#"{"detail":{"status":"quota_exceeded","message":"DUMMY_NOT_FOR_OUTPUT"}}"#,
                )
                .unwrap();
                Ok(Response {
                    status: 401,
                    credits: None,
                })
            } else {
                fs::copy(self.mp3.as_ref().expect("offline audio"), body).unwrap();
                Ok(Response {
                    status: 200,
                    credits: Some(5),
                })
            }
        }
    }

    fn two_lines(directory: &Path) -> PathBuf {
        let path = directory.join("project.json");
        fs::write(&path, serde_json::to_vec_pretty(&json!({
            "schema_version":2, "episode_id":"offline-speech",
            "cast":{"Ada":{"voice_id":"fake_voice"}},
            "cues":[
              {"id":"voice.1","kind":"speech","speaker":"Ada","text":"Hello","duration_ms":0,"start":{"type":"absolute","at_ms":0}},
              {"id":"voice.2","kind":"speech","speaker":"Ada","text":"Echo","duration_ms":0,"start":{"type":"cue_end","cue":"voice.1"}}
            ]
        })).unwrap()).unwrap();
        path
    }

    #[test]
    fn zero_provider_credits_stop_before_synthesis() {
        let dir = tempfile::tempdir().unwrap();
        let project = two_lines(dir.path());
        let initial = fs::read(&project).unwrap();
        let mut provider = OfflineProvider {
            calls: 0,
            balance: 0,
            mp3: None,
        };
        let options = Options {
            apply: true,
            ..Options::default()
        };
        let error = execute(&project, &options, None, Some(&mut provider)).unwrap_err();
        assert_eq!(error["code"], "credits_exhausted");
        assert_eq!(provider.calls, 0);
        assert_eq!(fs::read(project).unwrap(), initial);
        assert!(!dir.path().join("takes").exists());
    }

    #[test]
    fn ambiguous_transport_failure_requires_explicit_retry() {
        struct LostResponse {
            calls: usize,
        }

        impl Provider for LostResponse {
            fn remaining(&mut self, _: &Path) -> Result<u64, Value> {
                Ok(500)
            }

            fn synthesize(&mut self, _: &Request, _: &Path) -> Result<Response, Value> {
                self.calls += 1;
                Err(error("tts_transport_failed", "The response was lost."))
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let path = two_lines(dir.path());
        let project = crate::load_project(&path).unwrap();
        let apply = Options::parse(&["--apply".into()]).unwrap();
        let retry = Options::parse(&["--apply".into(), "--retry-uncertain".into()]).unwrap();
        let request = request(&project, &project.cues[0], &apply, false).unwrap();
        let mut provider = LostResponse { calls: 0 };
        let attempt = |options: &Options, provider: &mut LostResponse| {
            let mut store = Store::open(&path, true).unwrap();
            let mut session = Session {
                store: &mut store,
                provider,
                options,
                work: dir.path(),
                used: 0,
            };
            session.get_take(&request).err().unwrap()
        };
        let assert_pending = |count: usize| {
            let store = Store::open(&path, false).unwrap();
            let attempts = &store.ledger.takes[&request.fingerprint()];
            assert_eq!(attempts.len(), count);
            assert!(attempts.iter().all(|take| take.state == State::Pending));
        };

        assert_eq!(
            attempt(&apply, &mut provider)["code"],
            "tts_transport_failed"
        );
        assert_pending(1);

        assert_eq!(
            attempt(&apply, &mut provider)["code"],
            "tts_request_uncertain"
        );
        assert_pending(1);
        assert_eq!(provider.calls, 1);

        assert_eq!(
            attempt(&retry, &mut provider)["code"],
            "tts_transport_failed"
        );
        assert_pending(2);
        assert_eq!(provider.calls, 2);
    }

    #[test]
    #[ignore = "requires FFmpeg and ffprobe"]
    fn paid_audio_is_retained_and_the_next_invocation_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let project = two_lines(dir.path());
        let mp3 = dir.path().join("mock.mp3");
        assert!(
            Command::new("ffmpeg")
                .args([
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-nostdin",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=duration=0.16",
                    "-af",
                    "adelay=200,apad=pad_dur=0.2",
                    "-c:a",
                    "libmp3lame"
                ])
                .arg(&mp3)
                .status()
                .unwrap()
                .success()
        );
        let mut provider = OfflineProvider {
            calls: 0,
            balance: 500,
            mp3: Some(mp3),
        };
        let options = Options {
            apply: true,
            ..Options::default()
        };
        let error = execute(&project, &options, None, Some(&mut provider)).unwrap_err();
        assert_eq!(error["code"], "credits_exhausted");
        assert!(!error.to_string().contains("DUMMY_NOT_FOR_OUTPUT"));
        let partial = crate::load_project(&project).unwrap();
        assert!(partial.cues[0].duration_ms > 100 && partial.cues[0].duration_ms < 390);
        assert!(
            dir.path()
                .join(partial.cues[0].asset.as_ref().unwrap())
                .is_file()
        );
        assert!(partial.cues[1].asset.is_none());
        let wav = dir.path().join(partial.cues[0].asset.as_ref().unwrap());
        let ledger: Ledger =
            serde_json::from_slice(&fs::read(wav.parent().unwrap().join("ledger.json")).unwrap())
                .unwrap();
        let receipt = ledger
            .takes
            .values()
            .flatten()
            .find(|take| take.state == State::Ready)
            .unwrap();
        assert_eq!(receipt.actual_credits, Some(5));
        assert_eq!(receipt.asset, *partial.cues[0].asset.as_ref().unwrap());
        assert_eq!(receipt.text_hash, fingerprint(b"Hello"));
        assert_eq!(
            receipt.audio_hash,
            Some(fingerprint(&fs::read(wav).unwrap()))
        );

        let result = execute(&project, &options, None, Some(&mut provider)).unwrap();
        assert_eq!(result["used_credits_or_reserve"], 5);
        assert_eq!(provider.calls, 3);
        let done = crate::load_project(&project).unwrap();
        assert_eq!(done.cues[0].asset, partial.cues[0].asset);
        assert!(done.cues[1].asset.is_some());
        assert_eq!(execute(&project, &options, None, None).unwrap()["lines"], 0);
    }
}
