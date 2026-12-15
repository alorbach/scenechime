//! Local transcription, audio diagnostics, and cue word marks.
use crate::{
    ProjectFormat, backup,
    model::{Cue, CueKind, Project},
    timeline,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const MAX_TRANSCRIPT_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TOKENS: usize = 2048;
const WINDOW_SAMPLES: usize = 960;
const SAMPLE_RATE: u64 = 48_000;
const MUTE_DB: f64 = -55.0;

fn error(code: &'static str, message: &'static str) -> Value {
    json!({"code":code,"message":message})
}

fn usage() -> Value {
    error(
        "invalid_arguments",
        "Use qa <project> or align <project> <cue>, with --transcripts/--words or --model.",
    )
}

#[derive(Default)]
struct Options {
    values: BTreeMap<String, String>,
    flags: BTreeSet<String>,
}

impl Options {
    fn parse(args: &[String], values: &[&str], flags: &[&str]) -> Result<Self, Value> {
        let mut options = Self::default();
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            if values.contains(&arg.as_str()) {
                let value = iter
                    .next()
                    .filter(|value| !value.is_empty() && !value.starts_with("--"))
                    .ok_or_else(usage)?;
                if options.values.insert(arg.clone(), value.clone()).is_some() {
                    return Err(usage());
                }
            } else if !flags.contains(&arg.as_str()) || !options.flags.insert(arg.clone()) {
                return Err(usage());
            }
        }
        if options.has("--apply") && options.has("--dry-run") {
            return Err(usage());
        }
        if !matches!(options.get("--device"), None | Some("cpu" | "cuda")) {
            return Err(usage());
        }
        Ok(options)
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    fn has(&self, name: &str) -> bool {
        self.flags.contains(name)
    }
}

fn local_syntax(path: &Path) -> bool {
    let path = path.to_string_lossy().replace('\\', "/");
    !path.starts_with("//")
        || path.strip_prefix("//?/").is_some_and(|p| {
            let b = p.as_bytes();
            b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/'
        })
}

fn local(path: &Path, file: bool) -> Result<PathBuf, Value> {
    let invalid = || {
        error(
            "qa_input_invalid",
            "Expected an accessible local file or directory.",
        )
    };
    if !local_syntax(path) {
        return Err(invalid());
    }
    let resolved = fs::canonicalize(path).map_err(|_| invalid())?;
    if !local_syntax(&resolved) || (file && !resolved.is_file()) || (!file && !resolved.is_dir()) {
        return Err(invalid());
    }
    Ok(resolved)
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn asset(path: &Path, cue: &Cue) -> Result<PathBuf, Value> {
    let relative = cue
        .asset
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| error("qa_audio_missing", "The cue does not have a recorded take."))?;
    local(&parent(path).join(relative), true)
}

fn project(path: &Path) -> Result<(ProjectFormat, Vec<u8>, Project), Value> {
    let path = local(path, true)?;
    let format = ProjectFormat::from_path(&path).map_err(|e| json!(e))?;
    let original =
        fs::read(&path).map_err(|_| error("project_read_failed", "Could not read the project."))?;
    let original_text = std::str::from_utf8(&original)
        .map_err(|_| error("project_parse_failed", "Project is not UTF-8."))?;
    let parsed = format
        .parse(original_text)
        .map_err(|_| error("project_parse_failed", "Could not parse the project."))?;
    timeline::resolve(&parsed).map_err(|e| json!(e))?;
    Ok((format, original, parsed))
}

fn read_data(path: &Path) -> Result<Value, Value> {
    let path = local(path, true)?;
    let file = File::open(path)
        .map_err(|_| error("qa_input_invalid", "Could not read transcript JSON."))?;
    let mut bytes = Vec::new();
    file.take(MAX_TRANSCRIPT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| error("qa_input_invalid", "Could not read transcript JSON."))?;
    if bytes.len() as u64 > MAX_TRANSCRIPT_BYTES {
        return Err(error("qa_input_invalid", "Transcript JSON exceeds 32 MiB."));
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| error("qa_input_invalid", "Could not parse transcript JSON."))
}

#[derive(Clone, Debug, Deserialize)]
struct TimedWord {
    word: String,
    start: f64,
    end: f64,
}

#[derive(Clone, Default, Deserialize)]
struct Transcript {
    #[serde(default)]
    text: String,
    #[serde(default)]
    words: Vec<TimedWord>,
}

fn transcript(value: Value) -> Result<Transcript, Value> {
    if let Some(text) = value.as_str() {
        return Ok(Transcript {
            text: text.to_owned(),
            ..Transcript::default()
        });
    }
    let mut transcript: Transcript = serde_json::from_value(value)
        .map_err(|_| error("qa_input_invalid", "Invalid transcript record."))?;
    let mut previous = 0.0;
    for word in &transcript.words {
        if !word.start.is_finite()
            || !word.end.is_finite()
            || word.start < previous
            || word.end < word.start
        {
            return Err(error(
                "qa_input_invalid",
                "Transcript timestamps are invalid.",
            ));
        }
        previous = word.start;
    }
    if transcript.text.is_empty() && !transcript.words.is_empty() {
        transcript.text = transcript
            .words
            .iter()
            .map(|w| w.word.trim())
            .collect::<Vec<_>>()
            .join(" ");
    }
    Ok(transcript)
}

fn transcripts(value: Value) -> Result<BTreeMap<String, Transcript>, Value> {
    value
        .get("lines")
        .unwrap_or(&value)
        .as_object()
        .ok_or_else(|| {
            error(
                "qa_input_invalid",
                "Expected a lines object keyed by cue ID or line ID.",
            )
        })?
        .iter()
        .map(|(id, item)| Ok((id.clone(), transcript(item.clone())?)))
        .collect()
}

const WHISPER: &str = r#"
import hashlib
import json
import platform
import re
import sys
from pathlib import Path
from importlib.metadata import PackageNotFoundError, version
from faster_whisper import WhisperModel
from faster_whisper.audio import decode_audio
import numpy as np

def package_version(name):
    try:
        value = version(name)
    except PackageNotFoundError:
        return None
    return value if re.fullmatch(r"[0-9][A-Za-z0-9.+!_-]{0,63}", value) else None

def cpu_flags():
    if sys.platform != "linux":
        return None
    allowed = {
        "sse4_1", "sse4_2", "avx", "avx2", "avx512f", "avx512_vnni",
        "avx512_bf16", "avx_vnni", "f16c", "fma", "amx_int8",
        "neon", "asimd", "asimddp", "dotprod", "sve", "sve2", "i8mm", "bf16",
    }
    common = None
    try:
        with open("/proc/cpuinfo", encoding="ascii", errors="ignore") as cpu:
            for line in cpu:
                field, _, values = line.partition(":")
                if field.strip().lower() in {"flags", "features"}:
                    flags = allowed.intersection(values.split())
                    common = flags if common is None else common.intersection(flags)
    except OSError:
        return None
    return sorted(common) if common is not None else None

def stream_hash(stream):
    digest = hashlib.sha256()
    for block in iter(lambda: stream.read(1024 * 1024), b""):
        digest.update(block)
    return digest.hexdigest()

def file_hash(file):
    try:
        with file.open("rb") as stream:
            return stream_hash(stream)
    except OSError:
        return None

job = json.load(sys.stdin)
path = Path(job["model"])
model_files = ("model.bin", "config.json", "tokenizer.json")
assert path.is_dir() and all((path / file).is_file() for file in model_files)
settings = dict(device=job["device"], compute_type="int8" if job["device"] == "cpu" else "float16",
                cpu_threads=4, num_workers=1, local_files_only=True)
decoder = dict(language="de", beam_size=5, temperature=0.0, word_timestamps=True,
               condition_on_previous_text=False, vad_filter=False)
prompt = job.get("cast_prompt") or None
retry = job.get("retry", False)
pad_samples = 8000
sample_rate = 16000
padding = pad_samples / sample_rate
model = WhisperModel(str(path), **settings)
environment = None
if job.get("include_environment", False):
    platform_names = {"linux": "linux", "win32": "windows", "darwin": "macos"}
    arch_names = {"amd64": "x86_64", "x86_64": "x86_64", "arm64": "aarch64",
                  "aarch64": "aarch64", "i386": "x86", "i686": "x86", "x86": "x86"}
    compute = getattr(getattr(model, "model", None), "compute_type", None)
    known_compute = {"int8", "int8_float32", "int8_float16", "int8_bfloat16",
                     "int16", "float32", "float16", "bfloat16"}
    optional_files = ("preprocessor_config.json", "vocabulary.json", "vocabulary.txt")
    environment = {
        "python": platform.python_version(),
        "packages": {name: package_version(name) for name in
                     ("faster-whisper", "ctranslate2", "av", "numpy")},
        "os": platform_names.get(sys.platform),
        "arch": arch_names.get(platform.machine().lower()),
        "cpu_flags": cpu_flags(),
        "model_sha256": {file: file_hash(path / file) for file in
                         model_files + optional_files if (path / file).is_file()},
        "audio_sha256": {},
        "decoded_pcm_sha256": {},
        "cast_prompt_sha256": hashlib.sha256(prompt.encode("utf-8")).hexdigest() if prompt else None,
        "settings": {**settings, **decoder,
                     "compute_type_actual": compute if compute in known_compute else None,
                     "retry_padding_ms_per_side": int(padding * 1000)},
    }
result = {}
for key, audio in job["audio"].items():
    text = []
    words = []
    with open(audio, "rb") as media:
        record_input = environment is not None and key != job.get("mix_input_key")
        if record_input:
            environment["audio_sha256"][key] = stream_hash(media)
            media.seek(0)
        samples = decode_audio(media, sampling_rate=sample_rate)
        if record_input:
            pcm = np.ascontiguousarray(samples, dtype="<f4")
            environment["decoded_pcm_sha256"][key] = hashlib.sha256(pcm).hexdigest()
        duration = len(samples) / sample_rate if retry else 0
        source = np.pad(samples, (pad_samples, pad_samples)) if retry else samples
        segments, _ = model.transcribe(source, **decoder, initial_prompt=prompt)
        for segment in segments:
            text.append(segment.text)
            words.extend({"word": w.word, "start": max(0.0, min(duration, w.start - padding)) if retry else w.start, "end": max(0.0, min(duration, w.end - padding)) if retry else w.end} for w in segment.words or [] if not retry or (w.end > padding and w.start < duration + padding))
    result[key] = {"text": " ".join(text).strip(), "words": words}
output = {"lines": result, "whisper_environment": environment} if environment is not None else result
json.dump(output, sys.stdout, ensure_ascii=True)
"#;

fn whisper_binary() -> Value {
    let target_env = if cfg!(target_env = "musl") {
        Some("musl")
    } else if cfg!(target_env = "gnu") {
        Some("gnu")
    } else if cfg!(target_env = "msvc") {
        Some("msvc")
    } else {
        None
    };
    let libc = if cfg!(all(target_os = "linux", target_env = "musl")) {
        Some("musl")
    } else if cfg!(all(target_os = "linux", target_env = "gnu")) {
        Some("glibc")
    } else {
        None
    };
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "target_env": target_env,
        "libc": libc,
    })
}

fn whisper_error(reason: &'static str, message: &'static str) -> Value {
    json!({"code":"qa_whisper_failed","reason":reason,"message":message})
}

fn python_missing() -> Value {
    whisper_error(
        "python_not_found",
        "Python was not found. Activate the environment containing Python and faster-whisper before running SceneChime.",
    )
}

fn whisper_stderr_tail(mut reader: impl Read) -> Vec<u8> {
    const LIMIT: usize = 8192;
    let mut tail = Vec::with_capacity(LIMIT);
    let mut chunk = [0; LIMIT];
    loop {
        let count = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => count,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let overflow = (tail.len() + count).saturating_sub(LIMIT);
        tail.drain(..overflow);
        tail.extend_from_slice(&chunk[..count]);
    }
    tail
}

fn whisper_exit_error(stderr: &[u8]) -> Value {
    // Return only fixed messages. Tracebacks can include project data and access credentials.
    for line in String::from_utf8_lossy(stderr).lines().rev().map(str::trim) {
        if line.starts_with("Python was not found") {
            return python_missing();
        }
        if let Some(module) = line
            .strip_prefix("ModuleNotFoundError: No module named '")
            .and_then(|message| message.split_once('\'').map(|(name, _)| name))
        {
            return match module {
                "faster_whisper" => whisper_error(
                    "faster_whisper_missing",
                    "The isolated Python interpreter cannot import faster-whisper. Install it in the active virtual environment or in Python's system site-packages.",
                ),
                "av" => whisper_error(
                    "pyav_missing",
                    "The isolated Python interpreter cannot import PyAV. Repair the faster-whisper dependencies in the active Python environment.",
                ),
                _ => whisper_error(
                    "python_dependency_missing",
                    "A Python dependency could not be imported. Check faster-whisper dependencies in the active Python environment.",
                ),
            };
        }
        if (line.starts_with("ImportError:")
            || line.starts_with("AttributeError:")
            || (line.starts_with("TypeError:") && line.contains("unexpected keyword argument")))
            && line.contains("metadata_errors")
        {
            return whisper_error(
                "pyav_incompatible",
                "PyAV and faster-whisper are incompatible. Install a PyAV version compatible with the installed faster-whisper release in the active Python environment.",
            );
        }
        if line.starts_with("ImportError:") {
            return whisper_error(
                "python_import_failed",
                "A Python dependency failed during import. Check faster-whisper, PyAV, CTranslate2 and their native libraries in the active Python environment.",
            );
        }
        if line.starts_with("RuntimeError:")
            && ["CUDA", "cublas", "cudnn"]
                .iter()
                .any(|name| line.contains(name))
        {
            return whisper_error(
                "cuda_failed",
                "faster-whisper could not use CUDA. Check the CUDA and cuDNN installation or run with --device cpu.",
            );
        }
    }
    whisper_error(
        "python_exit_failed",
        "Local faster-whisper exited unsuccessfully. Check the active Python environment and local model files.",
    )
}

fn whisper(
    model: &str,
    device: &str,
    audio: &BTreeMap<String, PathBuf>,
    cast_prompt: &str,
    retry: bool,
) -> Result<BTreeMap<String, Transcript>, Value> {
    whisper_with_environment(model, device, audio, cast_prompt, retry, false, None)
        .map(|result| result.lines)
}

#[derive(Default)]
struct WhisperResult {
    lines: BTreeMap<String, Transcript>,
    environment: Option<Value>,
}

fn whisper_with_environment(
    model: &str,
    device: &str,
    audio: &BTreeMap<String, PathBuf>,
    cast_prompt: &str,
    retry: bool,
    include_environment: bool,
    mix_input_key: Option<&str>,
) -> Result<WhisperResult, Value> {
    if audio.is_empty() {
        return Ok(WhisperResult::default());
    }
    let model = local(Path::new(model), false)?;
    for file in ["model.bin", "config.json", "tokenizer.json"] {
        local(&model.join(file), true)?;
    }
    let request = json!({
        "model": model, "device": device, "audio": audio, "cast_prompt": cast_prompt,
        "retry": retry, "include_environment": include_environment, "mix_input_key": mix_input_key,
    })
    .to_string();
    let python = if cfg!(windows) { "python" } else { "python3" };
    let failed = || {
        whisper_error(
            "python_io_failed",
            "SceneChime could not exchange transcription data with Python.",
        )
    };
    // File-backed stdout avoids deadlocking against stdin while passing a batch.
    let mut stdout = tempfile::tempfile().map_err(|_| failed())?;
    let mut child = Command::new(python)
        .args(["-I", "-B", "-c", WHISPER])
        .env("HF_HUB_OFFLINE", "1")
        .env("TRANSFORMERS_OFFLINE", "1")
        .env_remove("HF_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::from(stdout.try_clone().map_err(|_| failed())?))
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => python_missing(),
            _ => whisper_error(
                "python_start_failed",
                "Python could not be started. Check the active interpreter and its permissions.",
            ),
        })?;
    // Drain stderr while writing stdin so startup failures can report their cause
    // even if the child exits before consuming the batch.
    let stderr_reader = child
        .stderr
        .take()
        .map(|stderr| std::thread::spawn(move || whisper_stderr_tail(stderr)));
    let sent = child
        .stdin
        .take()
        .ok_or_else(failed)
        .and_then(|mut stdin| stdin.write_all(request.as_bytes()).map_err(|_| failed()));
    let status = child.wait().map_err(|_| failed())?;
    let stderr = stderr_reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    if !status.success() {
        return Err(whisper_exit_error(&stderr));
    }
    sent?;
    use std::io::{Seek, SeekFrom};
    stdout.seek(SeekFrom::Start(0)).map_err(|_| failed())?;
    let mut result = Vec::new();
    stdout
        .take(MAX_TRANSCRIPT_BYTES + 1)
        .read_to_end(&mut result)
        .map_err(|_| failed())?;
    if result.len() as u64 > MAX_TRANSCRIPT_BYTES {
        return Err(failed());
    }
    let value: Value = serde_json::from_slice(&result).map_err(|_| failed())?;
    let environment = if include_environment {
        value
            .get("whisper_environment")
            .filter(|item| item.is_object())
            .cloned()
    } else {
        None
    };
    Ok(WhisperResult {
        lines: transcripts(value)?,
        environment,
    })
}

fn number(n: u32) -> String {
    const SMALL: [&str; 20] = [
        "null",
        "eins",
        "zwei",
        "drei",
        "vier",
        "fünf",
        "sechs",
        "sieben",
        "acht",
        "neun",
        "zehn",
        "elf",
        "zwölf",
        "dreizehn",
        "vierzehn",
        "fünfzehn",
        "sechzehn",
        "siebzehn",
        "achtzehn",
        "neunzehn",
    ];
    const TENS: [&str; 10] = [
        "", "", "zwanzig", "dreißig", "vierzig", "fünfzig", "sechzig", "siebzig", "achtzig",
        "neunzig",
    ];
    if n < 20 {
        return SMALL[n as usize].into();
    }
    if n < 100 {
        let tens = TENS[(n / 10) as usize];
        return match n % 10 {
            0 => tens.into(),
            1 => format!("einund{tens}"),
            x => format!("{}und{tens}", SMALL[x as usize]),
        };
    }
    let divisor = if n < 1000 { 100 } else { 1000 };
    let compound = if divisor == 100 { "hundert" } else { "tausend" };
    let prefix = if n / divisor == 1 {
        "ein".into()
    } else {
        number(n / divisor)
    };
    let suffix = if n % divisor == 0 {
        String::new()
    } else {
        number(n % divisor)
    };
    format!("{prefix}{compound}{suffix}")
}

fn tokens(text: &str) -> Vec<String> {
    let words: Vec<String> = text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(|part| {
            part.parse::<u32>()
                .ok()
                .filter(|n| *n <= 999_999)
                .map_or_else(|| part.to_owned(), number)
        })
        .collect();
    let mut out = Vec::new();
    let mut words = words.into_iter().peekable();
    while let Some(word) = words.next() {
        // Restrict spelling corrections to known words, preserving e.g. Maße/Masse.
        if word == "daß" {
            out.push("dass".into());
            continue;
        }
        if word == "nr" {
            out.push("nummer".into());
            continue;
        }
        if word == "wär" && words.peek().is_some_and(|next| next == "s") {
            words.next();
            out.push("wäre".into());
            out.push("es".into());
            continue;
        }
        // Normalize the German numeric adverb only when its prefix is an
        // actual number, so ordinary words ending in "mal" stay intact.
        if let Some(prefix) = word.strip_suffix("mal") {
            if let Ok(value) = prefix.parse::<u32>() {
                if value <= 999_999 {
                    out.push(number(value));
                    out.push("mal".into());
                    continue;
                }
            }
            if (0..=999).any(|n| number(n) == prefix) {
                out.push(prefix.to_string());
                out.push("mal".into());
                continue;
            }
        }
        out.push(word);
    }
    out
}

fn subtitle_artifact(expected: &[String], heard: &[String]) -> bool {
    const CREDITS: &[&[&str]] = &[
        &["untertitelung"],
        &["untertitel", "von", "amara", "org"],
        &["untertitel", "im", "auftrag", "des", "zdf"],
    ];
    CREDITS.iter().any(|credit| {
        heard == *credit && !expected.windows(credit.len()).any(|words| words == *credit)
    })
}

fn repeated_transcript(expected: &[String], heard: &[String]) -> bool {
    const REPEATS: usize = 4;
    for words in 1..=4 {
        for repeated in heard.windows(words * REPEATS) {
            let first = &repeated[..words];
            if repeated
                .chunks_exact(words)
                .skip(1)
                .all(|part| part == first)
                && !expected
                    .windows(repeated.len())
                    .any(|script| script == repeated)
            {
                return true;
            }
        }
    }
    false
}

fn transcript_artifacts(
    script: &str,
    text: &str,
    expected: &[String],
    heard: &[String],
) -> Vec<&'static str> {
    let mut artifacts = Vec::new();
    if script
        .chars()
        .filter(|c| c.is_alphabetic())
        .all(is_latin_letter)
        && text
            .chars()
            .any(|c| c.is_alphabetic() && !is_latin_letter(c))
    {
        artifacts.push("non_latin_transcript");
    }
    if repeated_transcript(expected, heard) {
        artifacts.push("transcript_repetition");
    }
    if subtitle_artifact(expected, heard) {
        artifacts.push("transcription_artifact");
    }
    artifacts
}

const SPEECH_TAG_FORMS: [(&str, &str); 7] = [
    ("sagte", "sagt"),
    ("fragte", "fragt"),
    ("antwortete", "antwortet"),
    ("seufzte", "seufzt"),
    ("flüsterte", "flüstert"),
    ("murmelte", "murmelt"),
    ("rief", "rif"),
];

fn reduced_speech_tag(verb: &str) -> Option<&'static str> {
    SPEECH_TAG_FORMS
        .iter()
        .find_map(|&(past, reduced)| (past == verb).then_some(reduced))
}

fn short_speech_tag(expected: &[String]) -> bool {
    matches!(expected, [verb, _, ..] if expected.len() <= 3 && reduced_speech_tag(verb).is_some())
}

fn single_word_cast_subject(expected: &[String], project: &Project) -> bool {
    matches!(expected, [_, subject] if project.cast.keys().any(|name| {
        tokens(name).as_slice() == std::slice::from_ref(subject)
    }))
}

fn concrete_speech_tag_mismatch(expected: &[String], heard: &[String], project: &Project) -> bool {
    // A recognizable narration verb leaves usable evidence for changes to
    // the verb or subject, including subjects outside the named cast.
    heard.first().is_some_and(|verb| {
        SPEECH_TAG_FORMS
            .iter()
            .any(|&(past, reduced)| verb == past || verb == reduced)
    }) || project.cast.keys().any(|name| {
        let name = tokens(name);
        contains(heard, &name) && !contains(expected, &name)
    }) || expected.iter().chain(heard).any(|word| {
        matches!(
            word.as_str(),
            "nicht"
                | "nie"
                | "niemals"
                | "nichts"
                | "nein"
                | "niemand"
                | "weder"
                | "ohne"
                | "kein"
                | "keine"
                | "keinen"
                | "keinem"
                | "keiner"
                | "keines"
                | "keineswegs"
                | "ein"
                | "eine"
                | "eins"
        ) || word.chars().any(char::is_numeric)
            || (0..20).any(|value| number(value) == *word)
            || ["zig", "ßig", "hundert", "tausend", "million", "milliarde"]
                .iter()
                .any(|marker| word.contains(marker))
    })
}

fn speech_tag_variant(expected: &[String], heard: &[String], cast_subject: bool) -> bool {
    let ([verb, subject @ ..], [spoken, rest @ ..]) = (expected, heard) else {
        return false;
    };
    if subject.is_empty() {
        return false;
    }
    // A small set of German narration verbs keeps fuzzy matching away from
    // names, negation, and numbers. Require the exact remaining script words.
    let Some(reduced) = reduced_speech_tag(verb) else {
        return false;
    };
    if cast_subject && rest.is_empty() {
        if let [name] = subject {
            return spoken.strip_prefix(reduced) == Some(name.as_str())
                || spoken.strip_prefix(verb) == Some(name.as_str());
        }
    }
    if spoken != reduced && spoken != verb {
        return false;
    }
    if rest == subject {
        return true;
    }
    // Whisper can insert an article before a character's name. Other nouns
    // generally use an article and could point to a different person.
    if cast_subject {
        if let [article, remainder @ ..] = rest {
            if remainder == subject && matches!(article.as_str(), "der" | "die" | "das") {
                return true;
            }
        }
    }
    // Whisper can split an elided ending and mistake the following pronoun
    // for a detached article.
    subject == ["er"] && rest == ["s", "der"] && spoken == reduced
}

fn partial_speech_tag(expected: &[String], heard: &[String]) -> bool {
    matches!(expected, [verb, subject]
        if reduced_speech_tag(verb).is_some() && heard == std::slice::from_ref(subject))
}

fn is_latin_letter(c: char) -> bool {
    c.is_ascii_alphabetic()
        || ('\u{00c0}'..='\u{024f}').contains(&c)
        || ('\u{1e00}'..='\u{1eff}').contains(&c)
}

#[derive(Default)]
struct Comparison {
    edits: usize,
    missing: Vec<String>,
    added: Vec<String>,
    matches: Vec<(usize, usize)>,
}

fn compare(expected: &[String], heard: &[String]) -> Result<Comparison, Value> {
    if expected.len() > MAX_TOKENS || heard.len() > MAX_TOKENS {
        return Err(error(
            "qa_comparison_too_long",
            "A single cue has too many words to compare.",
        ));
    }
    let columns = heard.len() + 1;
    let mut grid = vec![0u16; (expected.len() + 1) * columns];
    for (i, row) in grid.chunks_exact_mut(columns).enumerate() {
        row[0] = i as u16;
    }
    for (j, cell) in grid[..columns].iter_mut().enumerate() {
        *cell = j as u16;
    }
    for (i, expected_word) in expected.iter().enumerate() {
        for (j, heard_word) in heard.iter().enumerate() {
            let index = (i + 1) * columns + j + 1;
            grid[index] = (grid[index - columns - 1] + u16::from(expected_word != heard_word))
                .min(grid[index - columns] + 1)
                .min(grid[index - 1] + 1);
        }
    }
    let mut out = Comparison {
        edits: usize::from(*grid.last().unwrap()),
        ..Comparison::default()
    };
    let (mut i, mut j) = (expected.len(), heard.len());
    while i != 0 || j != 0 {
        let index = i * columns + j;
        if i > 0 && j > 0 {
            let equal = expected[i - 1] == heard[j - 1];
            if grid[index] == grid[index - columns - 1] + u16::from(!equal) {
                if equal {
                    out.matches.push((i - 1, j - 1));
                } else {
                    out.missing.push(expected[i - 1].clone());
                    out.added.push(heard[j - 1].clone());
                }
                i -= 1;
                j -= 1;
                continue;
            }
        }
        if i > 0 && grid[index] == grid[index - columns] + 1 {
            out.missing.push(expected[i - 1].clone());
            i -= 1;
        } else {
            out.added.push(heard[j - 1].clone());
            j -= 1;
        }
    }
    out.missing.reverse();
    out.added.reverse();
    out.matches.reverse();
    Ok(out)
}

fn similarity(expected: &[String], heard: &[String], cmp: &Comparison) -> f64 {
    1.0 - cmp.edits as f64 / expected.len().max(heard.len()).max(1) as f64
}

/// An explicit, local list of accepted transcript variants. A replacement is
/// applied to whole phrases once, with longer matches taking priority.
#[derive(Default)]
struct Aliases(Vec<(Vec<String>, Vec<String>)>);

impl Aliases {
    fn load(path: &Path) -> Result<Self, Value> {
        let data = read_data(path)?;
        let invalid = || {
            error(
                "qa_aliases_invalid",
                "Aliases must be a JSON object mapping heard phrases to canonical phrases.",
            )
        };
        let object = data.as_object().ok_or_else(invalid)?;
        if object.len() > 512 {
            return Err(invalid());
        }
        let mut pairs = BTreeMap::new();
        for (from, to) in object {
            let from = tokens(from);
            let to = tokens(to.as_str().ok_or_else(invalid)?);
            if from.is_empty() || to.is_empty() || from.len() > 16 || to.len() > 16 {
                return Err(invalid());
            }
            if pairs.insert(from, to).is_some() {
                return Err(invalid());
            }
        }
        let mut pairs: Vec<_> = pairs.into_iter().collect();
        pairs.sort_by_key(|(from, _)| std::cmp::Reverse(from.len()));
        Ok(Self(pairs))
    }

    fn apply(&self, tokens: &[String]) -> (Vec<String>, usize) {
        let mut out = Vec::new();
        let mut count = 0;
        let mut rest = tokens;
        while !rest.is_empty() {
            if let Some((from, to)) = self.0.iter().find(|(from, _)| rest.starts_with(from)) {
                out.extend_from_slice(to);
                count += usize::from(from != to);
                rest = &rest[from.len()..];
            } else {
                out.push(rest[0].clone());
                rest = &rest[1..];
            }
        }
        (out, count)
    }
}

fn character_similarity(expected: &[String], heard: &[String]) -> Option<f64> {
    const MAX_CHARS: usize = 4096;
    let chars = |words: &[String]| {
        words
            .iter()
            .flat_map(|word| word.chars())
            .take(MAX_CHARS + 1)
            .collect::<Vec<_>>()
    };
    let expected = chars(expected);
    let heard = chars(heard);
    if expected.len() > MAX_CHARS || heard.len() > MAX_CHARS {
        return None;
    }
    if expected == heard {
        return Some(1.0);
    }
    let longest = expected.len().max(heard.len());
    let prefix = expected
        .iter()
        .zip(&heard)
        .take_while(|(a, b)| a == b)
        .count();
    let expected = &expected[prefix..];
    let heard = &heard[prefix..];
    let suffix = expected
        .iter()
        .rev()
        .zip(heard.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let expected = &expected[..expected.len() - suffix];
    let heard = &heard[..heard.len() - suffix];
    let mut row: Vec<_> = (0..=heard.len()).collect();
    for (i, ch) in expected.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, other) in heard.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (diagonal + usize::from(ch != other))
                .min(above + 1)
                .min(row[j] + 1);
            diagonal = above;
        }
    }
    Some(1.0 - row[heard.len()] as f64 / longest as f64)
}

fn scores(expected: &[String], heard: &[String], cmp: &Comparison) -> (f64, Option<f64>, f64) {
    let word = similarity(expected, heard, cmp);
    let character = character_similarity(expected, heard);
    (word, character, word.max(character.unwrap_or(0.0)))
}

fn contains(tokens: &[String], phrase: &[String]) -> bool {
    !phrase.is_empty() && tokens.windows(phrase.len()).any(|part| part == phrase)
}

#[derive(Default)]
struct Signal {
    total: u64,
    energy: f64,
    peak: f64,
    clipped: u64,
    high_windows: u64,
    voiced_windows: u64,
    silence: u64,
    leading: u64,
    longest: u64,
    noise_windows: u64,
    quiet_windows: u64,
    noise_run: u64,
    longest_noise_run: u64,
    last_window_db: f64,
    previous: f64,
    high_pass: f64,
}

fn db(power: f64) -> f64 {
    10.0 * power.max(1e-12).log10()
}

impl Signal {
    fn window(&mut self, data: &[u8]) {
        let mut energy = 0.0;
        let mut high_energy = 0.0;
        let samples = (data.len() / 4) as u64;
        for bytes in data.chunks_exact(4) {
            let value = f64::from(f32::from_le_bytes(bytes.try_into().unwrap()));
            if !value.is_finite() {
                continue;
            }
            energy += value * value;
            self.peak = self.peak.max(value.abs());
            self.clipped += u64::from(value.abs() >= 0.9995);
            // A one-pole high-pass estimate for annotating suspect sibilance.
            self.high_pass = 0.55 * (self.high_pass + value - self.previous);
            self.previous = value;
            high_energy += self.high_pass * self.high_pass;
        }
        let level = db(energy / samples.max(1) as f64);
        if level < MUTE_DB {
            self.silence += samples;
            if self.voiced_windows == 0 {
                self.leading += samples;
            }
            self.longest = self.longest.max(self.silence);
        } else {
            self.voiced_windows += 1;
            self.silence = 0;
            if level > -30.0 && high_energy > 0.42 * energy {
                self.high_windows += 1;
            }
        }
        if level < -32.0 {
            self.quiet_windows += 1;
        }
        if (-49.0..-32.0).contains(&level) {
            self.noise_windows += 1;
            self.noise_run = if (self.last_window_db - level).abs() <= 4.0 {
                self.noise_run + samples
            } else {
                samples
            };
            self.longest_noise_run = self.longest_noise_run.max(self.noise_run);
        } else {
            self.noise_run = 0;
        }
        self.last_window_db = level;
        self.total += samples;
        self.energy += energy;
    }

    fn duration_ms(&self) -> u64 {
        ms(self.total)
    }

    fn rms(&self) -> f64 {
        db(self.energy / self.total.max(1) as f64)
    }

    fn values(&self) -> Value {
        json!({
            "duration_ms":self.duration_ms(), "rms_dbfs":self.rms(),
            "peak_dbfs":db(self.peak*self.peak), "possible_clipped_samples":self.clipped,
            "leading_silence_ms":ms(self.leading), "trailing_silence_ms":ms(self.silence),
            "longest_silence_ms":ms(self.longest), "high_frequency_windows":self.high_windows,
            "quiet_windows_with_noise":self.noise_windows,
            "longest_possible_noise_ms":ms(self.longest_noise_run),
        })
    }

    fn findings(&self, declared: u64) -> Vec<(&'static str, &'static str)> {
        let mut findings = Vec::new();
        if self.voiced_windows == 0 {
            return vec![("silence", "fail")];
        }
        if self.clipped >= 3 {
            findings.push(("possible_clipping", "warn"));
        }
        if self.duration_ms() >= 1500
            && self.high_windows >= 3
            && self.high_windows * 8 >= self.voiced_windows
        {
            findings.push(("possible_hiss", "warn"));
        }
        if self.noise_windows >= 25
            && ms(self.longest_noise_run) >= 320
            && self.noise_windows * 3 >= self.quiet_windows * 2
        {
            findings.push(("possible_noise", "warn"));
        }
        if ms(self.leading) >= 500 || ms(self.silence) >= 950 || ms(self.longest) >= 1500 {
            findings.push(("unusual_silence", "warn"));
        }
        if declared != 0 && self.duration_ms().abs_diff(declared) >= (declared / 5).max(400) {
            findings.push(("duration_outlier", "info"));
        }
        findings
    }
}

fn ms(samples: u64) -> u64 {
    (samples.saturating_mul(1000) + SAMPLE_RATE / 2) / SAMPLE_RATE
}

fn read_signal(path: &Path) -> Result<Signal, Value> {
    let mut child = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-i",
        ])
        .arg(path)
        .args([
            "-map", "0:a:0", "-vn", "-sn", "-dn", "-ac", "1", "-ar", "48000", "-f", "f32le",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| {
            error(
                "qa_ffmpeg_unavailable",
                "FFmpeg is required for audio diagnostics.",
            )
        })?;
    let failed = || error("qa_audio_invalid", "Could not decode the recording.");
    let mut reader = BufReader::new(child.stdout.take().ok_or_else(failed)?);
    let mut signal = Signal::default();
    let mut buffer = [0; WINDOW_SAMPLES * 4];
    loop {
        let mut filled = 0;
        while filled < buffer.len() {
            match reader.read(&mut buffer[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(failed());
                }
            }
        }
        if filled % 4 != 0 {
            let _ = child.kill();
            let _ = child.wait();
            return Err(failed());
        }
        if filled != 0 {
            signal.window(&buffer[..filled]);
        }
        if filled < buffer.len() {
            break;
        }
    }
    let status = child.wait().map_err(|_| failed())?;
    if !status.success() || signal.total == 0 {
        return Err(failed());
    }
    Ok(signal)
}

fn line_id(cue: &Cue) -> &str {
    cue.line_id.as_deref().unwrap_or(&cue.id)
}

fn known_exception(project: &Project, cue: &Cue, code: &str) -> bool {
    project.exceptions.iter().any(|entry| {
        (entry.line_id == line_id(cue) || entry.line_id == cue.id)
            && !entry.reason.trim().is_empty()
            && !entry.approved_by.trim().is_empty()
            && entry.code.as_deref().is_none_or(|value| value == code)
    })
}

struct TranscriptEvidence {
    heard: Vec<String>,
    score: f64,
    artifacts: Vec<&'static str>,
    matches: bool,
    exact_match: bool,
    exact_before_trailing_noise: bool,
    short_variant: bool,
    partial_tag: bool,
}

impl TranscriptEvidence {
    fn is_artifact(&self) -> bool {
        !self.artifacts.is_empty()
    }

    fn plausible_with_artifact(&self) -> bool {
        self.is_artifact() || self.supports_script()
    }

    fn supports_script(&self) -> bool {
        self.exact_before_trailing_noise
            || (!self.is_artifact() && (self.matches || self.short_variant || self.partial_tag))
    }

    fn uncertain_tag_mismatch(&self, expected: &[String], project: &Project) -> bool {
        !self.matches
            && !self.short_variant
            && !self.partial_tag
            && !self.heard.is_empty()
            && !concrete_speech_tag_mismatch(expected, &self.heard, project)
    }
}

struct Line<'a> {
    cue: &'a Cue,
    audio: Option<PathBuf>,
    signal: Option<Signal>,
    hypothesis: Option<Transcript>,
    second_hypothesis: Option<Transcript>,
    second_similarity: Option<f64>,
    similarity: Option<f64>,
    word_score: Option<f64>,
    char_score: Option<f64>,
    wer: Option<f64>,
    normalized_wer: Option<f64>,
    alias_count: usize,
    missing: Vec<String>,
    added: Vec<String>,
    findings: BTreeMap<&'static str, &'static str>,
}

impl<'a> Line<'a> {
    fn new(cue: &'a Cue, audio: Option<PathBuf>) -> Self {
        Self {
            cue,
            audio,
            signal: None,
            hypothesis: None,
            second_hypothesis: None,
            second_similarity: None,
            similarity: None,
            word_score: None,
            char_score: None,
            wer: None,
            normalized_wer: None,
            alias_count: 0,
            missing: Vec::new(),
            added: Vec::new(),
            findings: BTreeMap::new(),
        }
    }

    fn inspect(&mut self, project: &Project, minimum: f64, aliases: &Aliases) -> Result<(), Value> {
        if let Some(path) = self.audio.as_deref() {
            match read_signal(path) {
                Ok(signal) => {
                    self.findings.extend(signal.findings(self.cue.duration_ms));
                    self.signal = Some(signal);
                }
                Err(failure) if failure["code"] == "qa_ffmpeg_unavailable" => return Err(failure),
                Err(_) => {
                    self.findings.insert("audio_invalid", "fail");
                }
            }
        } else {
            self.findings.insert("audio_missing", "fail");
        }

        let Some(expected) = self
            .cue
            .text
            .as_deref()
            .filter(|text| !text.trim().is_empty())
        else {
            self.findings.insert("script_text_missing", "fail");
            return Ok(());
        };
        let Some(found) = &self.hypothesis else {
            self.findings.insert("transcript_missing", "fail");
            return Ok(());
        };

        let expected = tokens(expected);
        if expected.is_empty() {
            self.findings.insert("script_text_missing", "fail");
            return Ok(());
        }
        let raw_heard = tokens(&found.text);
        let raw = compare(&expected, &raw_heard)?;
        let (heard, alias_count) = aliases.apply(&raw_heard);
        let cmp = compare(&expected, &heard)?;
        let (word_score, char_score, score) = scores(&expected, &heard, &cmp);
        self.similarity = Some(score);
        self.word_score = Some(word_score);
        self.char_score = char_score;
        self.wer = Some(raw.edits as f64 / expected.len() as f64);
        self.normalized_wer = Some(cmp.edits as f64 / expected.len() as f64);
        self.alias_count = alias_count;
        if score < minimum || heard.is_empty() {
            self.findings.insert("transcript_mismatch", "fail");
        } else if cmp.edits != 0 && char_score != Some(1.0) {
            self.findings.insert("transcript_variation", "warn");
        }
        if heard.len() >= 2
            && heard.len() < expected.len()
            && expected.starts_with(&heard)
            && self.signal.as_ref().is_some_and(|signal| {
                signal.last_window_db > -30.0
                    && found.words.last().is_some_and(|word| {
                        (word.end * 1000.0 - signal.duration_ms() as f64).abs() <= 100.0
                    })
            })
        {
            self.findings.insert("possible_cutoff", "warn");
        }
        if let Some(actor) = self
            .cue
            .speaker
            .as_deref()
            .and_then(|speaker| project.cast.get(speaker))
        {
            if actor.child_voice == Some(true)
                && actor.pronunciation.iter().any(|(word, accepted)| {
                    contains(&expected, &tokens(word)) && !contains(&heard, &tokens(accepted))
                })
            {
                self.findings.insert("child_pronunciation", "warn");
            }
        }
        self.missing = raw.missing;
        self.added = raw.added;
        Ok(())
    }

    fn reconcile_transcripts(
        &mut self,
        project: &Project,
        minimum: f64,
        aliases: &Aliases,
    ) -> Result<(), Value> {
        let script = self.cue.text.as_deref().unwrap_or_default();
        let expected = tokens(script);
        if expected.is_empty() {
            return Ok(());
        }
        let short = short_speech_tag(&expected)
            && self
                .signal
                .as_ref()
                .is_some_and(|signal| signal.duration_ms() <= 2000);
        let cast_subject = short && single_word_cast_subject(&expected, project);
        let assess = |transcript: &Transcript, known_score| {
            let raw = tokens(&transcript.text);
            let artifacts = transcript_artifacts(script, &transcript.text, &expected, &raw);
            // Only strip a standalone non-Latin suffix. Removing words from
            // inside a transcript could hide a missing or inserted word.
            let exact_before_trailing_noise = artifacts.as_slice() == ["non_latin_transcript"]
                && raw
                    .iter()
                    .rposition(|word| {
                        !word
                            .chars()
                            .all(|c| c.is_alphabetic() && !is_latin_letter(c))
                    })
                    .is_some_and(|last_clean| raw[..=last_clean] == expected);
            let (heard, _) = aliases.apply(&raw);
            let score = if let Some(score) = known_score {
                score
            } else {
                let cmp = compare(&expected, &heard)?;
                scores(&expected, &heard, &cmp).2
            };
            Ok::<_, Value>(TranscriptEvidence {
                score,
                artifacts,
                matches: !heard.is_empty() && score >= minimum,
                exact_match: heard == expected,
                exact_before_trailing_noise,
                short_variant: short && speech_tag_variant(&expected, &heard, cast_subject),
                partial_tag: cast_subject && partial_speech_tag(&expected, &heard),
                heard,
            })
        };

        let second = self
            .second_hypothesis
            .as_ref()
            .map(|text| assess(text, None))
            .transpose()?;
        self.second_similarity = second.as_ref().map(|evidence| evidence.score);
        let second = second.as_ref();
        let Some(hypothesis) = &self.hypothesis else {
            if let Some(alternate) = second {
                self.findings
                    .extend(alternate.artifacts.iter().map(|code| (*code, "warn")));
                if alternate.exact_match && !alternate.is_artifact() {
                    self.findings.remove("transcript_missing");
                    self.findings.insert("transcription_disagreement", "warn");
                }
            }
            return Ok(());
        };
        let first = assess(hypothesis, self.similarity)?;
        if first.is_artifact() || second.is_some_and(TranscriptEvidence::is_artifact) {
            self.findings.extend(
                std::iter::once(&first)
                    .chain(second)
                    .flat_map(|evidence| evidence.artifacts.iter().map(|code| (*code, "warn"))),
            );
            if first.is_artifact() {
                self.findings.remove("transcript_variation");
                self.findings.remove("child_pronunciation");
            }
            // Only a usable transcript can establish a text mismatch here.
            if first.plausible_with_artifact()
                && second.is_none_or(TranscriptEvidence::plausible_with_artifact)
            {
                self.findings.remove("transcript_mismatch");
                if !first.supports_script()
                    && !second.is_some_and(TranscriptEvidence::supports_script)
                {
                    self.findings.insert("transcription_unreliable", "fail");
                }
                if (!first.is_artifact() && first.partial_tag)
                    || second
                        .is_some_and(|evidence| !evidence.is_artifact() && evidence.partial_tag)
                {
                    self.findings.insert("incomplete_speech_tag", "warn");
                }
                if (!first.matches && first.short_variant && !first.is_artifact())
                    || second.is_some_and(|evidence| {
                        !evidence.matches && evidence.short_variant && !evidence.is_artifact()
                    })
                {
                    self.findings.insert("short_line_variation", "warn");
                }
            } else {
                self.findings.insert("transcript_mismatch", "fail");
            }
        } else if first.matches {
            if second.is_some_and(|evidence| !evidence.matches) {
                self.findings.insert("transcription_disagreement", "warn");
            }
        } else if self.findings.contains_key("transcript_mismatch") {
            if second.is_some_and(|evidence| evidence.matches) {
                self.findings.remove("transcript_mismatch");
                self.findings.insert("transcription_disagreement", "warn");
            } else if first.short_variant && second.is_none_or(|evidence| evidence.short_variant) {
                self.findings.remove("transcript_mismatch");
                self.findings.insert("short_line_variation", "warn");
            } else if let Some(alternate) = second.filter(|_| short) {
                let first_uncertain = first.uncertain_tag_mismatch(&expected, project);
                let alternate_uncertain = alternate.uncertain_tag_mismatch(&expected, project);
                let conflict = character_similarity(&first.heard, &alternate.heard);
                if ((first.short_variant && alternate_uncertain)
                    || (alternate.short_variant && first_uncertain))
                    && conflict.is_some_and(|score| score <= 0.6)
                {
                    self.findings.remove("transcript_mismatch");
                    self.findings.insert("transcription_disagreement", "warn");
                } else if first_uncertain
                    && alternate_uncertain
                    && first.score < 0.6
                    && alternate.score < 0.6
                    && conflict.is_some_and(|score| score < 0.5)
                {
                    self.findings.remove("transcript_mismatch");
                    self.findings.insert("transcription_unreliable", "fail");
                }
            }
        }
        Ok(())
    }

    fn report(self, project: &Project) -> Value {
        let (accepted, active): (Vec<_>, Vec<_>) = self
            .findings
            .iter()
            .partition(|(code, _)| known_exception(project, self.cue, code));
        let findings = |items: &[(&&str, &&str)]| -> Vec<Value> {
            items
                .iter()
                .map(|(code, severity)| json!({"code":code,"severity":severity}))
                .collect()
        };
        let state = if active.iter().any(|(_, severity)| **severity == "fail") {
            "fail"
        } else if active.iter().all(|(_, severity)| **severity == "info") {
            "ok"
        } else {
            "warn"
        };
        let retake_suggested = active
            .iter()
            .any(|(code, severity)| **severity == "fail" && **code != "transcription_unreliable");
        json!({
            "cue_id":self.cue.id, "line_id":line_id(self.cue), "state":state,
            "speaker":self.cue.speaker, "hypothesis":self.hypothesis.map(|h|h.text),
            "second_hypothesis":self.second_hypothesis.map(|h|h.text),
            "second_similarity":self.second_similarity,
            "similarity":self.similarity, "word_similarity":self.word_score,
            "character_similarity":self.char_score, "word_error_rate":self.wer,
            "normalized_word_error_rate":self.normalized_wer, "alias_replacements":self.alias_count,
            "missing_words":self.missing, "additional_words":self.added,
            "audio":self.signal.map(|signal| signal.values()),
            "findings":findings(&active), "accepted_exceptions":findings(&accepted),
            "retake_suggested":retake_suggested,
        })
    }
}

fn add_loudness_findings(lines: &mut [Line<'_>]) {
    let mut levels: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for line in lines.iter() {
        if let (Some(speaker), Some(signal)) = (line.cue.speaker.as_deref(), line.signal.as_ref()) {
            if signal.voiced_windows > 0 {
                levels.entry(speaker).or_default().push(signal.rms());
            }
        }
    }
    for values in levels.values_mut() {
        values.sort_by(f64::total_cmp);
    }
    for line in lines {
        if let Some((values, signal)) = line
            .cue
            .speaker
            .as_deref()
            .and_then(|speaker| levels.get(speaker))
            .zip(line.signal.as_ref())
        {
            if values.len() >= 3
                && signal.voiced_windows > 0
                && (signal.rms() - values[values.len() / 2]).abs() > 8.0
            {
                line.findings.insert("loudness_outlier", "info");
            }
        }
    }
}

fn selected_lines<'a>(project: &'a Project, filter: Option<&str>) -> Result<Vec<&'a Cue>, Value> {
    let speech: Vec<_> = project
        .cues
        .iter()
        .filter(|cue| cue.kind == CueKind::Speech)
        .collect();
    let mut selected = BTreeSet::new();
    if let Some(filter) = filter {
        for id in filter.split(',').map(str::trim) {
            let exact = speech.iter().copied().find(|cue| cue.id == id);
            let matches: Vec<_> = if let Some(cue) = exact {
                vec![cue]
            } else {
                let direct: Vec<_> = speech
                    .iter()
                    .copied()
                    .filter(|cue| line_id(cue) == id)
                    .collect();
                if !direct.is_empty() {
                    direct
                } else if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
                    speech
                        .iter()
                        .copied()
                        .filter(|cue| {
                            line_id(cue).strip_prefix("line:") == Some(id)
                                || cue.id.strip_prefix("line:") == Some(id)
                        })
                        .collect()
                } else {
                    Vec::new()
                }
            };
            if matches.len() > 1 {
                return Err(error(
                    "qa_lines_ambiguous",
                    "A requested speech cue matches multiple lines. Use its exact cue ID.",
                ));
            }
            let Some(cue) = matches.first() else {
                return Err(error(
                    "qa_lines_missing",
                    "One or more requested speech cues are absent.",
                ));
            };
            selected.insert(cue.id.as_str());
        }
    }
    let lines: Vec<_> = speech
        .into_iter()
        .filter(|cue| filter.is_none() || selected.contains(cue.id.as_str()))
        .collect();
    if lines.is_empty() {
        return Err(error(
            "qa_lines_missing",
            "One or more requested speech cues are absent.",
        ));
    }
    Ok(lines)
}

fn mix_check(
    project: &Project,
    mix: &Transcript,
    minimum: f64,
    aliases: &Aliases,
) -> Result<Value, Value> {
    if mix.words.is_empty() {
        return Err(error(
            "qa_input_invalid",
            "Mix verification requires recognized words with timestamps.",
        ));
    }
    let timeline = timeline::resolve(project).map_err(|e| json!(e))?;
    let times: BTreeMap<_, _> = timeline
        .cues
        .iter()
        .map(|cue| (cue.id.as_str(), cue))
        .collect();
    let mut unaligned = Vec::new();
    let mut songs = Vec::new();
    let mut title_match = None;
    for cue in &project.cues {
        if !matches!(cue.kind, CueKind::Speech | CueKind::Song) {
            continue;
        }
        let text = cue.text.as_deref().map(tokens).unwrap_or_default();
        if text.is_empty() {
            if cue.kind == CueKind::Song {
                songs.push(json!({"cue_id":cue.id,"state":"missing_lyrics"}));
            } else {
                unaligned.push(json!({"line_id":line_id(cue),"reason":"script_text_missing"}));
            }
            continue;
        }
        let timing = times[cue.id.as_str()];
        let start = timing.start_ms.saturating_sub(180) as f64 / 1000.0;
        let end = timing.end_ms.saturating_add(180) as f64 / 1000.0;
        let heard: Vec<_> = mix
            .words
            .iter()
            .filter(|word| {
                let center = word.start + (word.end - word.start) / 2.0;
                (start..=end).contains(&center)
            })
            .flat_map(|word| tokens(&word.word))
            .collect();
        let (heard, _) = aliases.apply(&heard);
        let cmp = compare(&text, &heard)?;
        let (_, _, score) = scores(&text, &heard, &cmp);
        if cue.kind == CueKind::Song {
            let matched = cmp.matches.len() as f64 / text.len() as f64;
            songs.push(json!({"cue_id":cue.id,"matched_fraction":matched}));
            if cue.purpose.as_deref() == Some("title_excerpt")
                || project
                    .metadata
                    .as_ref()
                    .and_then(|m| m.title_song.as_deref())
                    == Some(cue.id.as_str())
            {
                title_match = Some(matched);
            }
        } else if score < minimum && !known_exception(project, cue, "mix_alignment") {
            unaligned
                .push(json!({"line_id":line_id(cue),"similarity":score,"reason":"mix_alignment"}));
        }
    }
    Ok(json!({
        "passed":unaligned.is_empty(),
        "ohne_alignment":unaligned,
        "songs":songs,
        "titellied_lyrics_matched":title_match,
    }))
}

fn output_path(path: &Path) -> Result<PathBuf, Value> {
    let invalid = || {
        error(
            "qa_output_invalid",
            "QA reports require a local .json target.",
        )
    };
    if !local_syntax(path) || path.extension().and_then(|ext| ext.to_str()) != Some("json") {
        return Err(invalid());
    }
    let root = local(parent(path), false)?;
    Ok(root.join(path.file_name().ok_or_else(invalid)?))
}

fn qa(args: &[String]) -> Result<Value, Value> {
    let (path, rest) = args.split_first().ok_or_else(usage)?;
    let path = Path::new(path);
    let options = Options::parse(
        rest,
        &[
            "--lines",
            "--transcripts",
            "--model",
            "--device",
            "--min-similarity",
            "--output",
            "--mix",
            "--mix-words",
            "--second-transcripts",
            "--aliases",
        ],
        &["--details", "--apply", "--dry-run", "--verify-all"],
    )?;
    let minimum = options
        .get("--min-similarity")
        .unwrap_or("0.9")
        .parse::<f64>()
        .ok()
        .filter(|n| (0.0..=1.0).contains(n))
        .ok_or_else(usage)?;
    let (_, _, project) = project(path)?;
    let requested = selected_lines(&project, options.get("--lines"))?;
    let fixture = options.get("--transcripts");
    let model = options.get("--model");
    if fixture.is_some() && model.is_some() {
        return Err(usage());
    }
    let verify_all = options.has("--verify-all");
    if verify_all && model.is_none() {
        return Err(error(
            "qa_verify_all_requires_model",
            "Supply --model with --verify-all. For offline QA, use --second-transcripts.",
        ));
    }
    if options.get("--mix-words").is_some() && options.get("--mix").is_none() {
        return Err(usage());
    }
    if options.has("--apply")
        && options.get("--output").is_none()
        && (project.episode_id.is_empty()
            || !project
                .episode_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    {
        return Err(error(
            "qa_output_invalid",
            "Supply --output for this episode ID.",
        ));
    }
    let target = options.get("--output").map(PathBuf::from).or_else(|| {
        options
            .has("--apply")
            .then(|| parent(path).join(format!("{}-qa-report.json", project.episode_id)))
    });
    let target = target.as_deref().map(output_path).transpose()?;
    if options.has("--dry-run") {
        return Ok(
            json!({"ok":true,"dry_run":true,"episode_id":project.episode_id,
            "speech_cues":requested.len(),"would_check_mix":options.get("--mix").is_some(),
            "would_write":target,"verify_all":verify_all,
            "transcription":if model.is_some(){"faster-whisper"}else{"offline_json"}}),
        );
    }
    if fixture.is_none() && model.is_none() {
        return Err(error(
            "qa_transcription_source_required",
            "Supply --transcripts or --model.",
        ));
    }

    let aliases = options
        .get("--aliases")
        .map(|path| Aliases::load(Path::new(path)))
        .transpose()?
        .unwrap_or_default();
    let mut lines: Vec<_> = requested
        .iter()
        .map(|cue| {
            let path = (!cue.placeholder).then(|| asset(path, cue).ok()).flatten();
            Line::new(cue, path)
        })
        .collect();
    let mix_audio = options
        .get("--mix")
        .map(|value| local(Path::new(value), true))
        .transpose()?;
    let mut audio: BTreeMap<_, _> = lines
        .iter()
        .filter_map(|line| {
            line.audio
                .as_ref()
                .map(|path| (line.cue.id.clone(), path.clone()))
        })
        .collect();
    let mix_key = (0..)
        .map(|i| format!("__scenechime_mix_{i}"))
        .find(|key| !audio.contains_key(key))
        .unwrap();
    if let Some(path) = mix_audio
        .as_ref()
        .filter(|_| options.get("--mix-words").is_none())
    {
        if model.is_none() {
            return Err(error(
                "qa_transcription_source_required",
                "Supply --mix-words or a local model for the mix.",
            ));
        }
        audio.insert(mix_key.clone(), path.clone());
    }
    let (mut primary, whisper_environment) = if let Some(path) = fixture {
        (transcripts(read_data(Path::new(path))?)?, None)
    } else {
        let result = whisper_with_environment(
            model.unwrap(),
            options.get("--device").unwrap_or("cpu"),
            &audio,
            &project.cast.keys().cloned().collect::<Vec<_>>().join(", "),
            false,
            options.has("--details") || target.is_some(),
            Some(&mix_key),
        )?;
        (result.lines, result.environment)
    };
    let mixed = if mix_audio.is_some() {
        let text = if let Some(words) = options.get("--mix-words") {
            transcript(read_data(Path::new(words))?)?
        } else {
            primary
                .remove(&mix_key)
                .ok_or_else(|| error("qa_whisper_failed", "Mix transcript was not returned."))?
        };
        Some(mix_check(&project, &text, minimum, &aliases)?)
    } else {
        None
    };
    let mut second = options
        .get("--second-transcripts")
        .map(|path| transcripts(read_data(Path::new(path))?))
        .transpose()?
        .unwrap_or_default();
    // Retry only suspicious speech for a local model. Explicit second opinions
    // take priority and are never replaced with an automatic result.
    if let Some(model) = model.filter(|_| fixture.is_none()) {
        let mut retry_audio = BTreeMap::new();
        for line in &lines {
            let find = |data: &BTreeMap<String, Transcript>| {
                data.get(&line.cue.id)
                    .or_else(|| data.get(line_id(line.cue)))
                    .or_else(|| {
                        line_id(line.cue)
                            .strip_prefix("line:")
                            .and_then(|id| data.get(id))
                    })
                    .cloned()
            };
            if find(&second).is_some() {
                continue;
            }
            let first = find(&primary);
            if verify_all || first.is_none() {
                if let Some(path) = &line.audio {
                    retry_audio.insert(line.cue.id.clone(), path.clone());
                }
                continue;
            }
            if let (Some(first), Some(script), Some(path)) =
                (first, line.cue.text.as_deref(), line.audio.as_ref())
            {
                let expected = tokens(script);
                let raw = tokens(&first.text);
                let (heard, _) = aliases.apply(&raw);
                let cmp = compare(&expected, &heard)?;
                if !transcript_artifacts(script, &first.text, &expected, &raw).is_empty()
                    || heard.is_empty()
                    || scores(&expected, &heard, &cmp).2 < 0.9
                    || (line.cue.duration_ms <= 2000
                        && short_speech_tag(&expected)
                        && expected != heard
                        && speech_tag_variant(
                            &expected,
                            &heard,
                            single_word_cast_subject(&expected, &project),
                        ))
                {
                    retry_audio.insert(line.cue.id.clone(), path.clone());
                }
            }
        }
        if !retry_audio.is_empty() {
            second.extend(whisper(
                model,
                options.get("--device").unwrap_or("cpu"),
                &retry_audio,
                &project.cast.keys().cloned().collect::<Vec<_>>().join(", "),
                true,
            )?);
        }
    }
    for line in &mut lines {
        let candidate = |data: &BTreeMap<String, Transcript>| {
            data.get(&line.cue.id)
                .or_else(|| data.get(line_id(line.cue)))
                .or_else(|| {
                    line_id(line.cue)
                        .strip_prefix("line:")
                        .and_then(|id| data.get(id))
                })
                .cloned()
        };
        line.hypothesis = candidate(&primary);
        line.inspect(&project, minimum, &aliases)?;
        line.second_hypothesis = candidate(&second);
        line.reconcile_transcripts(&project, minimum, &aliases)?;
    }
    add_loudness_findings(&mut lines);
    let protected: BTreeSet<_> = lines
        .iter()
        .filter_map(|line| line.audio.clone())
        .chain(mix_audio)
        .chain(std::iter::once(local(path, true)?))
        .chain(
            [
                "--transcripts",
                "--mix-words",
                "--second-transcripts",
                "--aliases",
            ]
            .iter()
            .filter_map(|name| {
                options
                    .get(name)
                    .and_then(|value| local(Path::new(value), true).ok())
            }),
        )
        .collect();
    let reports: Vec<_> = lines
        .into_iter()
        .map(|line| line.report(&project))
        .collect();
    let count = |state: &str| reports.iter().filter(|line| line["state"] == state).count();
    let passed = count("fail") == 0 && mixed.as_ref().is_none_or(|value| value["passed"] == true);
    let counts =
        json!({"total":reports.len(),"ok":count("ok"),"warn":count("warn"),"fail":count("fail")});
    let mut full = json!({"schema_version":1,"episode_id":project.episode_id,
        "passed":passed,"counts":counts,"lines":reports,"mix":mixed});
    if let Some(mut environment) = whisper_environment {
        environment["binary"] = whisper_binary();
        environment["settings"]["verify_all"] = json!(verify_all);
        full["whisper_environment"] = environment;
    }
    let written = if let Some(target) = target {
        if protected.contains(&target)
            || fs::canonicalize(&target).is_ok_and(|path| protected.contains(&path))
        {
            return Err(error(
                "qa_output_invalid",
                "QA report target overlaps an input.",
            ));
        }
        let bytes = serde_json::to_vec_pretty(&full)
            .map_err(|_| error("serialization_failed", "Could not serialize QA report."))?;
        let write = backup::write(&target, &bytes, false)?;
        json!({"path":target,"write":write})
    } else {
        Value::Null
    };
    if options.has("--details") {
        full["ok"] = json!(true);
        full["report"] = written;
        return Ok(full);
    }
    let issues: Vec<_> = reports
        .iter()
        .filter(|line| line["state"] != "ok")
        .collect();
    let findings: Vec<_> = issues.iter().take(5).map(|line| json!({
        "line_id":line["line_id"],"state":line["state"],"codes":line["findings"].as_array().unwrap().iter().map(|value| &value["code"]).collect::<Vec<_>>(),
    })).collect();
    Ok(
        json!({"ok":true,"episode_id":project.episode_id,"passed":passed,"counts":counts,
        "findings":findings,"truncated":issues.len()>5,"report":written,
        "mix_passed":mixed.as_ref().map(|m| &m["passed"])}),
    )
}

fn align(args: &[String]) -> Result<Value, Value> {
    let [path, id, rest @ ..] = args else {
        return Err(usage());
    };
    let path = Path::new(path);
    let options = Options::parse(
        rest,
        &["--words", "--model", "--device"],
        &["--apply", "--dry-run"],
    )?;
    let (format, original, mut project) = project(path)?;
    let cast_prompt = project.cast.keys().cloned().collect::<Vec<_>>().join(", ");
    let cue = project
        .cues
        .iter_mut()
        .find(|cue| cue.id == *id || line_id(cue) == id)
        .ok_or_else(|| error("qa_lines_missing", "The requested cue is absent."))?;
    if !matches!(cue.kind, CueKind::Speech | CueKind::Song) {
        return Err(error(
            "qa_alignment_kind",
            "Speech and song cues have word marks.",
        ));
    }
    let expected = cue
        .text
        .as_deref()
        .map(tokens)
        .filter(|words| !words.is_empty())
        .ok_or_else(|| {
            error(
                "qa_alignment_text_missing",
                "Word marks require scripted text.",
            )
        })?;
    let data = match (options.get("--words"), options.get("--model")) {
        (Some(file), None) => transcript(read_data(Path::new(file))?)?,
        (None, Some(model)) => {
            let inputs = BTreeMap::from([(cue.id.clone(), asset(path, cue)?)]);
            whisper(
                model,
                options.get("--device").unwrap_or("cpu"),
                &inputs,
                &cast_prompt,
                false,
            )?
            .remove(&cue.id)
            .ok_or_else(|| error("qa_whisper_failed", "A transcript was not returned."))?
        }
        _ => return Err(usage()),
    };
    let recognized: Vec<_> = data
        .words
        .iter()
        .flat_map(|word| {
            tokens(&word.word)
                .into_iter()
                .map(move |token| (token, word.start))
        })
        .collect();
    let heard: Vec<_> = recognized.iter().map(|(token, _)| token.clone()).collect();
    let cmp = compare(&expected, &heard)?;
    let mut occurrences = BTreeMap::new();
    let keys: Vec<_> = expected
        .iter()
        .map(|token| {
            let count = occurrences.entry(token).or_insert(0_u32);
            *count += 1;
            if *count == 1 {
                token.clone()
            } else {
                format!("{token}.{count}")
            }
        })
        .collect();
    let mut marks = BTreeMap::new();
    for (i, j) in cmp.matches {
        let offset = (recognized[j].1 * 1000.0).round() as u64;
        if offset <= cue.duration_ms {
            marks.insert(keys[i].clone(), offset);
        }
    }
    if marks.is_empty() {
        return Err(error(
            "qa_alignment_no_match",
            "No scripted words match timed, in-cue words.",
        ));
    }
    let result = if options.has("--apply") {
        cue.word_marks_ms = marks.clone();
        timeline::resolve(&project).map_err(|e| json!(e))?;
        let bytes = match format {
            ProjectFormat::Json => serde_json::to_vec_pretty(&project).ok(),
            ProjectFormat::Yaml => serde_yaml_ng::to_string(&project)
                .ok()
                .map(String::into_bytes),
        }
        .ok_or_else(|| error("serialization_failed", "Could not serialize project."))?;
        backup::write_if_current(path, &original, &bytes, false)?
    } else {
        Value::Null
    };
    Ok(
        json!({"ok":true,"cue_id":id,"word_marks_ms":marks,"matched_words":marks.len(),
        "matched_fraction":marks.len() as f64 / expected.len() as f64,"write":result}),
    )
}

pub fn run(args: &[String]) -> Result<Value, Value> {
    match args.first().map(String::as_str) {
        Some("qa") => qa(&args[1..]),
        Some("align") => align(&args[1..]),
        _ => Err(usage()),
    }
}

#[cfg(test)]
mod whisper_tests {
    use super::*;

    #[test]
    fn whisper_report_identifies_scenechime_build_target() {
        let binary = whisper_binary();
        assert_eq!(binary["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(binary["os"], std::env::consts::OS);
        assert_eq!(binary["arch"], std::env::consts::ARCH);
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        {
            assert_eq!(binary["target_env"], "gnu");
            assert_eq!(binary["libc"], "glibc");
        }
        #[cfg(all(target_os = "linux", target_env = "musl"))]
        {
            assert_eq!(binary["target_env"], "musl");
            assert_eq!(binary["libc"], "musl");
        }
        #[cfg(target_env = "msvc")]
        {
            assert_eq!(binary["target_env"], "msvc");
            assert!(binary["libc"].is_null());
        }
    }

    #[test]
    fn whisper_diagnoses_missing_packages_and_incompatible_pyav() {
        for (stderr, reason) in [
            (
                "ModuleNotFoundError: No module named 'faster_whisper'",
                "faster_whisper_missing",
            ),
            ("ModuleNotFoundError: No module named 'av'", "pyav_missing"),
            (
                "TypeError: open() got an unexpected keyword argument 'metadata_errors'",
                "pyav_incompatible",
            ),
            (
                "ImportError: cannot import name 'metadata_errors' from 'av'",
                "pyav_incompatible",
            ),
        ] {
            let error = whisper_exit_error(stderr.as_bytes());
            assert_eq!(error["code"], "qa_whisper_failed");
            assert_eq!(error["reason"], reason);
        }
    }

    #[test]
    fn whisper_unknown_stderr_is_not_exposed() {
        let stderr = b"RuntimeError: private-fixture-sentinel (/path/to/private/project)";
        let error = whisper_exit_error(stderr);
        assert_eq!(error["code"], "qa_whisper_failed");
        assert_eq!(error["reason"], "python_exit_failed");
        let serialized = error.to_string();
        assert!(!serialized.contains("private-fixture-sentinel"));
        assert!(!serialized.contains("/path/to/private/project"));
    }
}
