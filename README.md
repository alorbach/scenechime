# SceneChime

SceneChime resolves the timeline of an audio-fiction episode from a declarative YAML or JSON project. The Rust library and read-only CLI support validation, timeline planning, audio measurement and song replacement previews.

```sh
cargo run --locked -- validate examples/episode.yaml
cargo run --locked -- plan examples/episode.yaml
cargo test --locked
```

Each command emits one JSON object. A plain `plan` uses declared durations and returns sorted cues, their start and end times, the end of the last audio cue, and the end of the last cue across all kinds. Validation failures exit with a nonzero status and report an `error.code` with the affected cue and reference where applicable.

## Measure audio and preview a song replacement

Put `ffprobe` on PATH and pass a local recording. Relative command-line paths resolve from the working directory.

```sh
cargo run --locked -- probe "new song.wav"
cargo run --locked -- plan examples/episode.yaml --replace-song song.placeholder "new song.wav"
```

`probe` reports the first audio stream's duration in milliseconds, rounded to the nearest millisecond. Duration metadata can include codec padding. A single-stream WAV, FLAC, AIFF, CAF or W64 file may use its container duration if the stream duration is missing.

The replacement preview keeps the current project as the baseline. It measures the supplied recording, resolves the revised timeline in memory and reports the old and new song bounds, audio length and overall length. Each entry in `replacement.shifted` contains a cue ID, kind, old and new start and end times, and a signed `delta_ms`. A song-start anchor stays fixed. Word anchors into the original song require fresh word marks and block the preview.

Run `cargo test --locked --test media -- --ignored` with both FFmpeg and ffprobe on PATH for a real WAV integration test.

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
