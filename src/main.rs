use std::{
    env,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use scenechime::{apply, load_project, probe, replacement, status, timeline};
use serde::Serialize;
use serde_json::{Value, json};

mod mcp;

#[derive(Serialize)]
struct ReplacementResponse<'a> {
    ok: bool,
    episode_id: &'a str,
    replacement: replacement::ReplacementPlan,
}

#[derive(Serialize)]
struct AppliedReplacementResponse {
    ok: bool,
    episode_id: String,
    changed: bool,
    backup: Option<PathBuf>,
    replacement: replacement::ReplacementPlan,
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == "mcp" {
        return match mcp::serve() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(1),
        };
    }
    let (result, code) = match run_args(&args) {
        Ok(result) => (result, ExitCode::SUCCESS),
        Err(error) => {
            let exit = match error.get("code").and_then(Value::as_str) {
                Some("credits_exhausted" | "tts_auth_failed") => 3,
                _ => 1,
            };
            (
                json!({ "ok": false, "error": error }).to_string(),
                ExitCode::from(exit),
            )
        }
    };
    let mut stdout = io::stdout().lock();
    match writeln!(stdout, "{result}").and_then(|_| stdout.flush()) {
        Ok(()) => code,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(1),
    }
}

pub(crate) fn run_args(args: &[std::ffi::OsString]) -> Result<String, Value> {
    match args {
        [command] if matches!(command.to_str(), Some("--help" | "-h" | "help")) => Ok(json!({
            "ok": true,
            "commands": ["mcp", "validate <project>", "plan <project>", "probe <audio-file>", "status <project> [--details]", "plan <project> --replace-song <song-id> <audio-file>", "replace-song <project> <song-id> <audio-file> --apply"],
            "formats": ["yaml", "json"],
            "extra_commands": scenechime::extra::tools()
        }).to_string()),
        [command, path] if command == "probe" => {
            let duration_ms = probe::duration_ms(Path::new(path)).map_err(|error| json!(error))?;
            Ok(json!({ "ok": true, "duration_ms": duration_ms }).to_string())
        }
        [command, path] if command == "status" => {
            Ok(status::inspect(Path::new(path), false)?.to_string())
        }
        [command, path, flag] if command == "status" && flag == "--details" => {
            Ok(status::inspect(Path::new(path), true)?.to_string())
        }
        [command, path] if command == "validate" || command == "plan" => {
            let project = load_project(Path::new(&path)).map_err(|error| json!(error))?;
            let resolved = timeline::resolve(&project).map_err(|error| json!(error))?;

            if command == "plan" {
                Ok(json!({ "ok": true, "timeline": resolved }).to_string())
            } else {
                Ok(json!({ "ok": true, "episode_id": project.episode_id }).to_string())
            }
        }
        [command, project_path, flag, song_id, audio_path]
            if command == "plan" && flag == "--replace-song" =>
        {
            let song_id = song_id.to_str().ok_or_else(invalid_arguments)?;
            let project = load_project(Path::new(project_path)).map_err(|error| json!(error))?;
            let duration_ms =
                probe::duration_ms(Path::new(audio_path)).map_err(|error| json!(error))?;
            let plan = replacement::plan_replacement(&project, song_id, duration_ms)
                .map_err(|error| json!(error))?;
            serde_json::to_string(&ReplacementResponse {
                ok: true,
                episode_id: &project.episode_id,
                replacement: plan,
            }).map_err(|error| {
                json!({
                    "code": "serialization_failed",
                    "message": error.to_string()
                })
            })
        }
        [command, project_path, song_id, audio_path, flag]
            if command == "replace-song" && flag == "--apply" =>
        {
            let song_id = song_id.to_str().ok_or_else(invalid_arguments)?;
            let result =
                apply::replace_song(Path::new(project_path), song_id, Path::new(audio_path))?;
            serde_json::to_string(&AppliedReplacementResponse {
                ok: true,
                episode_id: result.episode_id,
                changed: result.changed,
                backup: result.backup,
                replacement: result.replacement,
            })
            .map_err(|error| {
                json!({
                    "code": "serialization_failed",
                    "message": error.to_string()
                })
            })
        }
        [command, project_path, song_id, audio_path, flag]
            if command == "replace-song" && flag == "--dry-run" =>
        {
            let args = vec!["plan".into(), project_path.clone(), "--replace-song".into(), song_id.clone(), audio_path.clone()];
            run_args(&args)
        }
        [command, project, flag, first, second, rest @ ..] if command == "plan" && flag == "--compare-songs" => {
            let mut input = vec!["compare-songs".into(),project.clone(),first.clone(),second.clone()];
            input.extend_from_slice(rest);
            run_args(&input)
        }
        [command, ..] if command.to_str().is_some_and(|name| scenechime::extra::tools().iter().any(|tool| tool["name"] == name)) => {
            let args = args.iter().map(|arg| arg.to_str().map(str::to_owned).ok_or_else(invalid_arguments)).collect::<Result<Vec<_>, _>>()?;
            Ok(scenechime::extra::run(&args)?.to_string())
        }
        _ => Err(invalid_arguments()),
    }
}

fn invalid_arguments() -> Value {
    json!({
        "code": "invalid_arguments",
        "message": "Usage: scenechime validate <project> | plan <project> [--replace-song <song-id> <audio-file>] | plan <project> --compare-songs <a.wav> <b.wav> [--song <id>] | probe <audio-file> | status <project> [--details] | replace-song <project> <song-id> <audio-file> --apply"
    })
}
