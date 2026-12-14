# Project format

`schema/project.schema.json` describes schema versions 1 and 2. Version 1 projects continue to load. Version 2 extends the same timeline with optional production metadata. `examples/episode-v2.yaml` shows a complete small example.

`cast` maps a character name to a provider, voice ID, model, voice settings, descriptive tags, child-voice flag, appearance, reference image, image rules and pronunciation substitutions. Never store API keys in a project. `metadata` describes the episode, its cover and title card. `metadata.image_brief_markdown` optionally preserves an imported image brief. The image brief generator appends this source text to its output. `loudness`, `variants` and `render_profile` specify requested output settings. Each command documents the settings it currently applies.

Cue `line_id` is the stable line identifier. `scene`, `take`, `source`, `text_hash`, `purpose` and `direction` record production context. Optional `gain_db`, `fade_in_ms`, `fade_out_ms`, `loop`, `bus` and `duck` describe the intended mix. Ducking depth is in dB and `hold_ms` is in milliseconds. These settings are not applied by timeline planning.

Each scene has a unique `id` and `at`. `at: start` means zero. `at: song` means the beginning of the cue named `song`, or the unique song cue. `song+40` means 40 seconds after its start. Fractional seconds have at most three decimal places. A string such as `line:017` matches a cue ID or a cue's `line_id`. Explicit anchor objects use the same structure as `cue.start`. A scene can specify `image`, `characters` and `prompt`. The planner resolves scenes each time it runs. The song replacement preview lists shifted scenes as image entries.

`exceptions` records a `line_id`, `reason`, `approved_by` and optional `code`. QA records matching accepted exceptions separately from active findings. Role checks also respect matching exception codes.

`model::migrate_v1_to_v2` creates a version 2 copy without changing the original, its timings, cue IDs or metadata. This migration does not infer a cast, settings or scenes. The caller must explicitly save the returned project and provide backup handling when replacing a file.
