# SceneChime

SceneChime resolves the timeline of an audio-fiction episode from a declarative YAML or JSON project. Its CLI and MCP server share the same project and rendering logic.

## Installation

The compiled CLI runs without Rust installed. See [CI and binary releases](docs/release.md) for builds and checksum verification. Install FFmpeg with both `ffmpeg` and `ffprobe` on PATH for media processing and integration tests. On Debian or Ubuntu use `sudo apt install ffmpeg`.

To build from source, install [rustup](https://rustup.rs/) and Rust 1.85.0 or newer. An existing Rust 1.85.1 installation works with the committed lockfile. Run `cargo build --release --locked` to keep the tested dependency versions. The executable is in `target/release/`.

```sh
rustup toolchain install 1.85.0 --profile minimal
cargo +1.85.0 test --locked --all-targets -- --include-ignored
```

## Quick start

```sh
cargo run --locked -- validate examples/episode.yaml
cargo run --locked -- status examples/episode.yaml
cargo run --locked -- plan examples/episode.yaml
cargo test --locked
```

Each command emits one JSON object. A plain `plan` uses declared durations and returns sorted cues, their start and end times, the end of the last audio cue, and the end of the last cue across all kinds. Validation failures exit with a nonzero status and report an `error.code` with the affected cue and reference where applicable.

## Produce an episode

Use a separate working directory per episode. The commands below assume an existing project named `episode.yaml`. To start from a script or import previous recordings, see [script and legacy import](docs/import.md). The [v2 example](examples/episode-v2.yaml) shows how to declare a cast, relative scene anchors and audio settings.

1. Run `scenechime check roles episode.yaml` and `scenechime status episode.yaml --details`. Resolve missing speakers, incorrect lines, and missing source files.
2. Run `scenechime tts episode.yaml --dry-run` for an offline estimate. [TTS](docs/tts.md) needs curl, credentials and explicit approval to incur costs. Alternatively [reuse or replace recordings](docs/edits.md). Use [QA and word alignment](docs/qa.md) with local transcripts or a locally installed Whisper model.
3. [Resolve effects](docs/sfx.md) and check `scenechime plan episode.yaml`. Compare two approved song files with `scenechime plan episode.yaml --compare-songs a.wav b.wav --song song`.
4. Run `scenechime mix episode.yaml --variant beide --timeline`. Both versions retain the songs. Only the music beds are omitted from `ohne-musik`. Inspect the [measured output report](docs/mix.md).
5. Use `scenechime brief episode.yaml --apply` to prepare [illustration requests](docs/brief.md). Supply the images at their project paths, then run `scenechime contact-sheet episode.yaml --apply`.
6. Run `scenechime render-video episode.yaml --profile spotify --dry-run` and remove `--dry-run` to render with the default mix. Inspect the [video verification report](docs/video.md). No upload is performed. For unattended processing see the [render queue](docs/queue.md).

Check the command-specific documentation before writing. Some commands require `--apply`, while mix, video and queue commands run by default. Preview with `--dry-run`. Keep projects and media local and trusted. The CLI and MCP server have the filesystem permissions of the account running them.

## Check episode inputs

Run `scenechime status <project>` to check the timeline and local assets without changing the episode. Asset paths in the document resolve from the project directory.

- `ok` indicates whether the inspection succeeded. A missing or invalid project or an unresolvable timeline returns a nonzero exit code and an error. For a readable, valid project, use `ready` to decide whether its inputs are complete. This check covers the inputs only. It makes no claim about rendered media or publication.
- `counts` includes every cue exactly once. The default `missing` and `errors` lists show up to five findings each in project order. When `truncated` is true, use `scenechime status <project> --details` for all findings and the IDs of completed cues.
- `next` gives one action, prioritizing errors over missing inputs. Run status again after resolving a finding. A ready project points to `plan`.

Placeholders count as missing. Pauses need no media. Subtitles require text, and speech cues require a speaker, text and a recording. Image checks cover readable, nonempty files. Audio checks use ffprobe and compare song duration to the declared milliseconds. Repeated references to the same recording share a probe within the invocation.

## Measure audio and preview a song replacement

Put `ffprobe` on PATH and pass a local recording. Relative command-line paths resolve from the working directory.

```sh
cargo run --locked -- probe "new song.wav"
cargo run --locked -- plan examples/episode.yaml --replace-song song.placeholder "new song.wav"
```

`probe` reports the first audio stream's duration in milliseconds, rounded to the nearest millisecond. Duration metadata can include codec padding. A single-stream WAV, FLAC, AIFF, CAF or W64 file may use its container duration if the stream duration is missing.

The replacement preview keeps the current project as the baseline. It measures the supplied recording, resolves the revised timeline in memory and reports the old and new song bounds, audio length and overall length. Each entry in `replacement.shifted` contains a cue ID, kind, old and new start and end times, and a signed `delta_ms`. A song-start anchor stays fixed. Word anchors into the original song require fresh word marks and block the preview.

## Apply a song replacement

After previewing the change, use the same project, song ID and local audio path with the explicit write flag.

```sh
cargo run --locked -- replace-song examples/episode.yaml song.placeholder "new song.wav" --apply
cargo run --locked -- plan examples/episode.yaml
```

SceneChime measures the recording again and validates the revised timeline. It updates the song's asset reference and duration, clears the placeholder flag and removes obsolete song word marks. The recording stays at its current location. Files inside the project directory use relative asset paths. External files use absolute paths.

The result includes the timing changes under `replacement`. A successful edit returns `changed: true` and the path of a UTC-dated, byte-for-byte backup beside the project by default. The new project is written atomically in the original file format. Serialization can change formatting and remove YAML comments. Use the restore command below to recover the original text.

Repeating the command with the same resolved asset and duration on an already updated song returns `changed: false` and `backup: null`. A persistent hidden lock file beside the project serializes concurrent SceneChime edits. Use a regular project file, as symlinked project files are rejected.

Run `cargo test --locked --all-targets -- --include-ignored` with FFmpeg and ffprobe on PATH to include the real audio tests.

## Project version 1

[The JSON Schema](schema/project.schema.json) describes the document structure for both formats. Each episode has an ID, `schema_version: 1`, and a list of cues. Cue IDs are unique within the episode. Times are integer milliseconds. Durations and absolute times are non-negative, and relative offsets are signed. Write integer fields as `1000` or `-25`. The CLI requires integer notation, while standard JSON Schema validators may accept spellings such as `1000.0` or `1e3`. At equal start times, the plan keeps the original cue order.

| Anchor `type` | Fields | Meaning |
|---|---|---|
| `absolute` | `at_ms` | Position from the start of the episode |
| `cue_start` | `cue`, optional `offset_ms` | Offset from the start of another cue |
| `cue_end` | `cue`, optional `offset_ms` | Offset from the end of another cue |
| `word` | `cue`, `word`, optional `offset_ms` | Offset from a named word mark in another cue |

Offsets default to zero. A `word_marks_ms` entry is measured from the owning cue's start. Keys identify a specific occurrence, so multiple occurrences can use separate keys such as `lauf.1` and `lauf.2`. The engine rejects duplicate keys in the map, missing references, duplicate cue IDs, cycles, word marks outside the owning cue, results before time zero, and integer overflow.

In [the example episode](examples/episode.yaml), `fx.door.slam` is anchored to the `lauf` mark of the first speech cue. Replacing the three-second song placeholder with a 101-second recording moves the closing speech, fourth image and closing subtitle from 9.5 to 107.5 seconds.

## License

SceneChime is licensed under the [GNU Affero General Public License, version 3 only](LICENSE) (AGPL-3.0-only).

Commercial use is permitted under the AGPL. For alternative terms, contact the project owner to request a separate commercial license.

## Agent interface and project changes

Run `scenechime mcp` over stdio. See [MCP and exit codes](docs/mcp.md), the [v2 project fields](docs/schema.md), [backup rules](docs/backups.md) and [mix commands](docs/mix.md). Version 1 projects remain readable. Preview a migration or restore before applying it.

```sh
scenechime migrate episode.yaml --dry-run
scenechime migrate episode.yaml --apply
scenechime backups list episode.yaml
scenechime backups restore episode.yaml <backup-path> --dry-run
scenechime backups restore episode.yaml <backup-path> --apply
```

Replace `<backup-path>` with a path returned by the list command. Set `SCENECHIME_BACKUP_DIR` to an existing external directory to change the backup location. An unchanged operation skips the write. Restoring a different version also backs up the current version. Never put credentials in project files.

Common `error.code` values include `invalid_arguments`, `unsupported_project_format`, `project_read_failed`, `project_parse_failed`, `unknown_song`, `not_a_song`, `replacement_word_marks_required`, `missing_word_mark`, `project_lock_failed`, and `serialization_failed`. A successful status request can still return `ready: false`.
