use std::{env, path::Path, process::ExitCode};

use scenechime::{load_project, timeline};
use serde_json::{Value, json};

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

fn run() -> Result<Value, Value> {
    let mut args = env::args_os().skip(1);
    let command = args.next();
    let path = args.next();

    match (command.as_deref().and_then(|value| value.to_str()), path) {
        (Some("--help" | "-h" | "help"), None) => Ok(json!({
            "ok": true,
            "commands": ["validate <project>", "plan <project>"],
            "formats": ["yaml", "json"]
        })),
        (Some(command @ ("validate" | "plan")), Some(path)) if args.next().is_none() => {
            let project = load_project(Path::new(&path)).map_err(|error| json!(error))?;
            let resolved = timeline::resolve(&project).map_err(|error| json!(error))?;

            if command == "plan" {
                Ok(json!({ "ok": true, "timeline": resolved }))
            } else {
                Ok(json!({ "ok": true, "episode_id": project.episode_id }))
            }
        }
        _ => Err(json!({
            "code": "invalid_arguments",
            "message": "Usage: scenechime <validate|plan> <project.yaml|project.json>"
        })),
    }
}
