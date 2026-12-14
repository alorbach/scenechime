# SceneChime

SceneChime resolves the timeline of an audio-fiction episode from a declarative YAML or JSON project. The first implementation provides the Rust timeline library, the project schema, and two read-only CLI commands.

```sh
cargo run --locked -- validate examples/episode.yaml
cargo run --locked -- plan examples/episode.yaml
cargo test --locked
```

Both commands emit one JSON object. Successful `plan` results contain sorted cues, their start and end times, the end of the last audio cue, and the end of the last cue across all kinds. Validation failures exit with a nonzero status and report an `error.code` with the affected cue and reference where applicable.

## Project version 1

[The JSON Schema](schema/project.schema.json) describes the document structure for both formats. Each episode has an ID, `schema_version: 1`, and a list of cues. Cue IDs are unique within the episode. Times are integer milliseconds. Durations and absolute times are non-negative, and relative offsets are signed. Write integer fields as `1000` or `-25`. The CLI requires integer notation, while standard JSON Schema validators may accept spellings such as `1000.0` or `1e3`. At equal start times, the plan keeps the original cue order.

| Anchor `type` | Fields | Meaning |
|---|---|---|
| `absolute` | `at_ms` | Position from the start of the episode |
| `cue_start` | `cue`, optional `offset_ms` | Offset from the start of another cue |
| `cue_end` | `cue`, optional `offset_ms` | Offset from the end of another cue |
| `word` | `cue`, `word`, optional `offset_ms` | Offset from a named word mark in another cue |

Offsets default to zero. A `word_marks_ms` entry is measured from the owning cue's start. Keys identify a specific occurrence, so multiple occurrences can use separate keys such as `lauf.1` and `lauf.2`. The engine rejects duplicate keys in the map, missing references, duplicate cue IDs, cycles, word marks outside the owning cue, results before time zero, and integer overflow.

In [the example episode](examples/episode.yaml), `fx.door.slam` is anchored to the `lauf` mark of the first speech cue. To model replacing the song placeholder, set its `duration_ms` from `3000` to `101000` and run `plan` again. The closing speech, fourth image, and closing subtitle each move 98 seconds. This version plans declared durations and marks. Asset probing, rendering, TTS, MCP, and legacy import are subsequent increments.

## License

SceneChime is licensed under the [GNU Affero General Public License, version 3 only](LICENSE) (AGPL-3.0-only).

Commercial use is permitted under the AGPL. For alternative terms, contact the project owner to request a separate commercial license.
