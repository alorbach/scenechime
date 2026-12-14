//! Local audio duration probing via ffprobe. No media is downloaded or rendered.

use std::{path::Path, process::Command};

use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize)]
pub struct ProbeError {
    pub code: &'static str,
    pub message: String,
}

fn error(code: &'static str, message: impl Into<String>) -> ProbeError {
    ProbeError {
        code,
        message: message.into(),
    }
}

#[derive(Deserialize)]
struct ProbeOutput {
    #[serde(default)]
    streams: Vec<Stream>,
    format: Option<Format>,
}

#[derive(Deserialize)]
struct Stream {
    codec_type: Option<String>,
    duration: Option<String>,
}

#[derive(Deserialize)]
struct Format {
    format_name: Option<String>,
    duration: Option<String>,
}

fn milliseconds(value: &str) -> Option<u64> {
    let seconds: f64 = value.parse().ok()?;
    let rounded = (seconds * 1000.0).round();
    if !seconds.is_finite()
        || seconds <= 0.0
        || !rounded.is_finite()
        || rounded < 1.0
        || rounded >= u64::MAX as f64
    {
        return None;
    }
    Some(rounded as u64)
}

fn parse_probe_output(data: &[u8]) -> Result<u64, ProbeError> {
    let output: ProbeOutput = serde_json::from_slice(data).map_err(|e| {
        error(
            "probe_invalid_output",
            format!("Invalid ffprobe output: {e}"),
        )
    })?;
    let audio = output
        .streams
        .iter()
        .find(|stream| stream.codec_type.as_deref() == Some("audio"))
        .ok_or_else(|| error("no_audio_stream", "The file has no audio stream."))?;

    // A present, invalid duration is an error, not permission to substitute a
    // potentially unrelated container duration. ffprobe uses N/A for absence.
    if let Some(value) = audio.duration.as_deref().filter(|value| *value != "N/A") {
        return milliseconds(value).ok_or_else(|| {
            error(
                "invalid_audio_duration",
                "The audio stream duration is invalid or nonpositive.",
            )
        });
    }

    // Only fall back when the file contains precisely one stream and it is
    // audio, and the demuxer is known to expose a container duration. Avoid
    // substituting a video duration or bitrate-estimated MP3 duration.
    let format = output.format.as_ref();
    let eligible = output.streams.len() == 1
        && format
            .and_then(|f| f.format_name.as_deref())
            .is_some_and(|names| {
                names
                    .split(',')
                    .any(|name| matches!(name, "wav" | "flac" | "aiff" | "caf" | "w64"))
            });
    if eligible {
        if let Some(value) = format
            .and_then(|f| f.duration.as_deref())
            .filter(|v| *v != "N/A")
        {
            return milliseconds(value).ok_or_else(|| {
                error(
                    "invalid_audio_duration",
                    "The container duration is invalid or nonpositive.",
                )
            });
        }
    }
    Err(error(
        "audio_duration_unavailable",
        "A reliable duration for the first audio stream is unavailable.",
    ))
}

/// Return the duration of the first audio stream in milliseconds, rounded to
/// the nearest millisecond. Input must be an existing local regular file.
pub fn duration_ms(path: &Path) -> Result<u64, ProbeError> {
    let path = std::fs::canonicalize(path).map_err(|e| {
        error(
            "audio_file_invalid",
            format!("Cannot open local audio file: {e}"),
        )
    })?;
    if !path.is_file() {
        return Err(error(
            "audio_file_invalid",
            "Audio input must be a regular file.",
        ));
    }
    // Canonical Windows disk paths use \\?\C:\...; UNC paths use
    // \\?\UNC\... and must not be handed to the file protocol.
    #[cfg(windows)]
    if path
        .to_string_lossy()
        .to_ascii_lowercase()
        .starts_with(r"\\?\unc\")
    {
        return Err(error(
            "audio_file_invalid",
            "Network paths are not supported.",
        ));
    }

    // Restrict both protocols and demuxers. In particular, playlist and
    // manifest demuxers can otherwise open other local or remote resources.
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            "wav,mp3,flac,ogg,aac,mov,matroska,webm,aiff,caf,w64,ape,wv,opus",
            "-show_entries",
            "stream=codec_type,duration:format=format_name,duration",
            "-of",
            "json",
            "-i",
        ])
        .arg(&path)
        .output()
        .map_err(|e| {
            error(
                "ffprobe_start_failed",
                format!("Could not start ffprobe: {e}"),
            )
        })?;
    if !output.status.success() {
        return Err(error(
            "ffprobe_failed",
            format!("ffprobe failed with status {}.", output.status),
        ));
    }
    parse_probe_output(&output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_audio_duration_is_preferred_and_rounded() {
        let json = br#"{"streams":[{"codec_type":"video","duration":"8"},{"codec_type":"audio","duration":"1.2346"},{"codec_type":"audio","duration":"4"}],"format":{"format_name":"mov","duration":"9"}}"#;
        assert_eq!(parse_probe_output(json).unwrap(), 1235);
    }

    #[test]
    fn fallback_requires_single_audio_stream_and_reliable_format() {
        let single = br#"{"streams":[{"codec_type":"audio","duration":"N/A"}],"format":{"format_name":"wav","duration":"1.250"}}"#;
        assert_eq!(parse_probe_output(single).unwrap(), 1250);
        let mixed = br#"{"streams":[{"codec_type":"audio"},{"codec_type":"video"}],"format":{"format_name":"wav","duration":"8"}}"#;
        assert_eq!(
            parse_probe_output(mixed).unwrap_err().code,
            "audio_duration_unavailable"
        );
        let estimated = br#"{"streams":[{"codec_type":"audio"}],"format":{"format_name":"mp3","duration":"8"}}"#;
        assert_eq!(
            parse_probe_output(estimated).unwrap_err().code,
            "audio_duration_unavailable"
        );
    }

    #[test]
    fn rejects_missing_audio_bad_durations_and_invalid_json() {
        assert_eq!(
            parse_probe_output(br#"{"streams":[{"codec_type":"video"}]}"#)
                .unwrap_err()
                .code,
            "no_audio_stream"
        );
        for value in ["0", "-1", "NaN", "inf", "garbage", "1e100"] {
            let json = format!(r#"{{"streams":[{{"codec_type":"audio","duration":"{value}"}}]}}"#);
            assert_eq!(
                parse_probe_output(json.as_bytes()).unwrap_err().code,
                "invalid_audio_duration"
            );
        }
        assert_eq!(
            parse_probe_output(b"not json").unwrap_err().code,
            "probe_invalid_output"
        );
        assert_eq!(
            duration_ms(Path::new("this_file_does_not_exist.wav"))
                .unwrap_err()
                .code,
            "audio_file_invalid"
        );
    }
}
