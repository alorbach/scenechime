# Agent interface

Run `scenechime mcp` for an MCP server over standard input and output. It accepts one JSON-RPC message per line and never writes diagnostics to standard output. It supports protocol versions `2024-11-05`, `2025-03-26` and `2025-06-18`. The latest version includes `outputSchema` and `structuredContent`. Tool descriptions and input schemas are available through `tools/list`.

The tools `validate`, `plan`, `status`, `probe`, `plan-replace-song` and `replace-song` use the same Rust logic as the CLI. `replace-song` previews by default. Set `apply` to `true` to write; `dry_run: true` always previews. MCP tool failures are returned as structured JSON in the text content with `isError: true`.

The CLI returns one JSON object. Exit code 0 means the command ran successfully, even when status reports missing inputs. Exit code 3 identifies exhausted credits or TTS authentication failure. Exit code 1 means invalid arguments, inaccessible inputs, or another command error. Inspect `error.code` to distinguish failures. Credit exhaustion handling depends on the TTS provider implementation.

`status <project>` inspects individual cues and v2 scene images. `status <directory>` inspects YAML and JSON files immediately within the directory as episode projects, in filename order. QA, mix and video inspect their default reports and output files. A QA report covering only selected lines is `partial`. Their `done` and `stale` states use file timestamps and cannot prove that current content was rendered. Outputs written to custom directories are not detected.

`replace-song <project> <song-id> <audio> --dry-run` is an alias for the existing replacement plan and never writes. `--apply` performs the operation with a backup.
