//! Shared command registry for CLI and MCP.
use crate::{ProjectFormat, backup, model, timeline};
use serde_json::{Value, json};
use std::{fs, path::Path};

const COMMANDS: &[(&str, &str)] = &[
    (
        "sfx",
        "sfx validate <catalog> | resolve <project> <catalog> | generate <catalog> <name> --seed N --duration-ms N [--dry-run | --apply]",
    ),
    (
        "qa",
        "qa <project> [--lines <ids>] [--transcripts <json> | --model <path> [--verify-all]] [--second-transcripts <json>] [--aliases <file>] [--dry-run | --apply]",
    ),
    (
        "align",
        "align <project> <line-id> [--words <json> | --model <path>] [--apply]",
    ),
    (
        "tts",
        "tts <project> [--lines <ids>] [--max-credits N] [--retake <id> --reason <text>] [--dry-run | --apply]",
    ),
    (
        "brief",
        "brief <project> [--output-dir <dir>] [--details] [--dry-run | --apply]",
    ),
    (
        "contact-sheet",
        "contact-sheet <project> [--output-dir <dir>] [--dry-run | --apply]",
    ),
    (
        "queue",
        "queue add|list|run|cancel|status <queue.json> [args] [--dry-run]",
    ),
    (
        "compare-songs",
        "compare-songs <project> <a.wav> <b.wav> [--song <id>]",
    ),
    (
        "song",
        "song align-words <project> <song-id> --words <file> [--audio <file>] [--apply]",
    ),
    (
        "line",
        "line replace|retarget-speaker <project> <line> <value> [options]",
    ),
    ("reuse", "reuse find|apply <project> [options]"),
    (
        "import-legacy",
        "import-legacy <directory> | import-legacy --manifest <file> --mix-meta <file> --scenes <file> [--srt <file>] [--assets-root <directory>]; both accept [--episode-id <id>] [--output <project>] [--dry-run | --apply]",
    ),
    (
        "import-skript",
        "import-skript <script> [--output <project>] [--dry-run | --apply]",
    ),
    ("check", "check roles <project>"),
    (
        "render-video",
        "render-video <project> --profile spotify [--audio <mix>] [--output <mp4>] [--dry-run]",
    ),
    (
        "verify-video",
        "verify-video <mp4> --profile spotify --audio <mix>",
    ),
    (
        "mix",
        "mix <project> [--variant mit-musik|ohne-musik|beide] [--output-dir <dir>] [--timeline] [--dry-run]",
    ),
    ("migrate", "migrate <project> [--dry-run | --apply]"),
    (
        "backups",
        "backups list <target> | restore <target> <backup> [--dry-run | --apply]",
    ),
];

pub fn tools() -> Vec<Value> {
    COMMANDS.iter().map(|(name,usage)|json!({
        "name":name, "description":format!("Usage: {usage}. Supply args after the command name."),
        "inputSchema":{"type":"object","properties":{"args":{"type":"array","items":{"type":"string"}}},"required":["args"],"additionalProperties":false},
        "outputSchema":{"type":"object"}
    })).collect()
}

pub fn run(args: &[String]) -> Result<Value, Value> {
    let Some((command, tail)) = args.split_first() else {
        return Err(invalid());
    };
    match command.as_str() {
        "sfx" => crate::sfx::run(tail),
        "qa" | "align" => crate::qa::run(args),
        "tts" => crate::tts::run(tail),
        "brief" | "contact-sheet" => crate::brief::run(args),
        "queue" => crate::queue::run(tail),
        "compare-songs" if tail.len() >= 3 => {
            let mut a = vec![
                "plan".to_string(),
                tail[0].clone(),
                "--compare-songs".to_string(),
            ];
            a.extend_from_slice(&tail[1..]);
            crate::edits::run(&a)
        }
        "plan" | "line" | "song" | "reuse" => crate::edits::run(args),
        "import-legacy" | "import-skript" | "check" => crate::import::run(args),
        "render-video" | "verify-video" => crate::video::run(args),
        "mix" => crate::mix::run(tail),
        "backups" => backup::run(tail),
        "migrate" => match tail {
            [file] => migrate(Path::new(file), true),
            [file, flag] if matches!(flag.as_str(), "--dry-run" | "--apply") => {
                migrate(Path::new(file), flag != "--apply")
            }
            _ => Err(invalid()),
        },
        _ => Err(invalid()),
    }
}

fn migrate(path: &Path, dry_run: bool) -> Result<Value, Value> {
    let format = ProjectFormat::from_path(path).map_err(|e| json!(e))?;
    let source = fs::read_to_string(path).map_err(|_| json!({"code":"project_read_failed"}))?;
    let project = format
        .parse(&source)
        .map_err(|_| json!({"code":"project_parse_failed"}))?;
    timeline::resolve(&project).map_err(|e| json!(e))?;
    if project.schema_version == 2 {
        return Ok(json!({"ok":true,"changed":false,"schema_version":2,"dry_run":dry_run}));
    }
    let migrated = model::migrate_v1_to_v2(&project)
        .map_err(|reason| json!({"code":"migration_failed","message":reason}))?;
    timeline::resolve(&migrated).map_err(|e| json!(e))?;
    let bytes = match format {
        ProjectFormat::Json => serde_json::to_vec_pretty(&migrated).ok(),
        ProjectFormat::Yaml => serde_yaml_ng::to_string(&migrated)
            .ok()
            .map(String::into_bytes),
    }
    .ok_or_else(|| json!({"code":"serialization_failed"}))?;
    let mut result = backup::write_if_current(path, source.as_bytes(), &bytes, dry_run)?;
    result["schema_version"] = json!(2);
    result["ok"] = json!(true);
    Ok(result)
}

fn invalid() -> Value {
    json!({"code":"invalid_arguments","message":"Unknown command or invalid arguments. Run scenechime help."})
}
