//! Line-oriented JSON-RPC over MCP stdio. No diagnostics go to stdout.
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::{self, BufRead, Write},
};

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},"outputSchema":{"type":"object"}})
}

fn tools(modern: bool) -> Vec<Value> {
    let path = json!({"type":"string"});
    let mut tools = vec![
        tool(
            "validate",
            "Validate a project and its timeline",
            json!({"project":path}),
            &["project"],
        ),
        tool(
            "plan",
            "Resolve the project timeline",
            json!({"project":path}),
            &["project"],
        ),
        tool(
            "probe",
            "Measure an audio file with ffprobe",
            json!({"audio":path}),
            &["audio"],
        ),
        tool(
            "status",
            "Check episode inputs",
            json!({"project":path,"details":{"type":"boolean"}}),
            &["project"],
        ),
        tool(
            "plan-replace-song",
            "Preview replacing a song without writing",
            json!({"project":path,"song_id":path,"audio":path}),
            &["project", "song_id", "audio"],
        ),
        tool(
            "replace-song",
            "Preview a song replacement, or apply with automatic backup when apply is true",
            json!({"project":path,"song_id":path,"audio":path,"apply":{"type":"boolean"},"dry_run":{"type":"boolean"}}),
            &["project", "song_id", "audio"],
        ),
    ];
    tools.extend(scenechime::extra::tools());
    if !modern {
        for tool in &mut tools {
            if let Some(obj) = tool.as_object_mut() {
                obj.remove("outputSchema");
            }
        }
    }
    tools
}

fn string_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, Value> {
    args.get(key).and_then(Value::as_str).ok_or_else(
        || json!({"code":"invalid_arguments","message":format!("Expected string argument {key}.")}),
    )
}

fn invoke(name: &str, args: &Value) -> Result<Value, Value> {
    if !args.is_object() {
        return Err(json!({"code":"invalid_arguments","message":"Arguments must be an object."}));
    }
    let allowed: &[&str] = match name {
        "validate" | "plan" => &["project"],
        "probe" => &["audio"],
        "status" => &["project", "details"],
        "plan-replace-song" => &["project", "song_id", "audio"],
        "replace-song" => &["project", "song_id", "audio", "apply", "dry_run"],
        _ => &["args"],
    };
    if args
        .as_object()
        .unwrap()
        .keys()
        .any(|key| !allowed.contains(&key.as_str()))
    {
        return Err(json!({"code":"invalid_arguments","message":"Unexpected argument."}));
    }
    for key in ["details", "apply", "dry_run"] {
        if args.get(key).is_some_and(|v| !v.is_boolean()) {
            return Err(
                json!({"code":"invalid_arguments","message":format!("Expected boolean argument {key}.")}),
            );
        }
    }
    let mut command: Vec<OsString> = Vec::new();
    match name {
        "validate" | "plan" | "status" => {
            command.push(name.into());
            command.push(string_arg(args, "project")?.into());
            if name == "status"
                && args
                    .get("details")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            {
                command.push("--details".into());
            }
        }
        "probe" => {
            command.extend(["probe".into(), string_arg(args, "audio")?.into()]);
        }
        "plan-replace-song" | "replace-song" => {
            let project = string_arg(args, "project")?;
            let song = string_arg(args, "song_id")?;
            let audio = string_arg(args, "audio")?;
            if name == "plan-replace-song"
                || !args.get("apply").and_then(Value::as_bool).unwrap_or(false)
                || args
                    .get("dry_run")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            {
                command.extend([
                    "plan".into(),
                    project.into(),
                    "--replace-song".into(),
                    song.into(),
                    audio.into(),
                ]);
            } else {
                command.extend([
                    "replace-song".into(),
                    project.into(),
                    song.into(),
                    audio.into(),
                    "--apply".into(),
                ]);
            }
        }
        other
            if scenechime::extra::tools()
                .iter()
                .any(|tool| tool["name"] == other) =>
        {
            let array = args.get("args").and_then(Value::as_array).ok_or_else(
                || json!({"code":"invalid_arguments","message":"Expected args array."}),
            )?;
            let mut input = vec![other.to_owned()];
            for value in array {
                input.push(value.as_str().ok_or_else(|| json!({"code":"invalid_arguments","message":"Arguments must be strings."}))?.to_owned());
            }
            return scenechime::extra::run(&input);
        }
        _ => return Err(json!({"code":"unknown_tool","message":"Unknown tool."})),
    }
    let output = crate::run_args(&command)?;
    serde_json::from_str(&output)
        .map_err(|_| json!({"code":"serialization_failed","message":"Invalid command result."}))
}

fn response(id: &Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}
fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn handle(request: Value, modern: &mut bool) -> Option<Value> {
    let id = request.get("id");
    let null = Value::Null;
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return Some(rpc_error(id.unwrap_or(&null), -32600, "Invalid Request"));
    };
    if request.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(rpc_error(id.unwrap_or(&null), -32600, "Invalid Request"));
    }
    let id = id?;
    match method {
        "initialize" => {
            let requested = request
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("");
            let version = match requested {
                "2025-06-18" | "2025-03-26" | "2024-11-05" => requested,
                _ => "2024-11-05",
            };
            *modern = version == "2025-06-18";
            Some(response(
                id,
                json!({"protocolVersion":version,"capabilities":{"tools":{}},"serverInfo":{"name":"scenechime","version":env!("CARGO_PKG_VERSION")}}),
            ))
        }
        "ping" => Some(response(id, json!({}))),
        "tools/list" => Some(response(id, json!({"tools":tools(*modern)}))),
        "tools/call" => {
            let Some(name) = request.pointer("/params/name").and_then(Value::as_str) else {
                return Some(rpc_error(id, -32602, "Invalid params"));
            };
            let empty = json!({});
            let args = request.pointer("/params/arguments").unwrap_or(&empty);
            let (value, failed) = match invoke(name, args) {
                Ok(value) => (value, false),
                Err(error) => (json!({"ok":false,"error":error}), true),
            };
            let mut result =
                json!({"content":[{"type":"text","text":value.to_string()}],"isError":failed});
            if *modern && !failed {
                result["structuredContent"] = if value.is_object() {
                    value
                } else {
                    json!({"result":value})
                };
            }
            Some(response(id, result))
        }
        _ => Some(rpc_error(id, -32601, "Method not found")),
    }
}

pub fn serve() -> io::Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    let mut modern = false;
    for line in stdin.lock().lines() {
        let line = line?;
        let result = match serde_json::from_str::<Value>(&line) {
            Ok(value) => handle(value, &mut modern),
            Err(_) => Some(rpc_error(&Value::Null, -32700, "Parse error")),
        };
        if let Some(result) = result {
            writeln!(stdout, "{result}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}
