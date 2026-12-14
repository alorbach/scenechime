use std::{env, path::Path, process::ExitCode};

use scenechime::{load_project, probe, replacement, timeline};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Serialize)]
struct ReplacementResponse<'a> {
    ok: bool,
    episode_id: &'a str,
    replacement: replacement::ReplacementPlan,
}

fn main() -> ExitCode {
    match run() {
        Ok(result) => {
            println!("{result}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            println!("{}", json!({ "ok": false, "error": error }));
            ExitCode::from(1)
        }
    }
}

fn run() -> Result<String, Value> {
    let args: Vec<_> = env::args_os().skip(1).collect();

    match args.as_slice() {
        [command] if matches!(command.to_str(), Some("--help" | "-h" | "help")) => Ok(json!({
            "ok": true,
            "commands": ["validate <project>", "plan <project>", "probe <audio-file>", "plan <project> --replace-song <song-id> <audio-file>"],
            "formats": ["yaml", "json"]
        }).to_string()),
        [command, path] if command == "probe" => {
            let duration_ms = probe::duration_ms(Path::new(path)).map_err(|error| json!(error))?;
            Ok(json!({ "ok": true, "duration_ms": duration_ms }).to_string())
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
        _ => Err(invalid_arguments()),
    }
}

fn invalid_arguments() -> Value {
    json!({
        "code": "invalid_arguments",
        "message": "Usage: scenechime validate <project> | plan <project> [--replace-song <song-id> <audio-file>] | probe <audio-file>"
    })
}
