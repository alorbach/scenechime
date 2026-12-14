# Sound effects catalog

The catalog is YAML or JSON with a top-level `clips` array. Every item has a unique `name`, `file`, `duration_ms`, `license`, `origin` and `version`. Optional `tags` and `gain_db` help match and mix the sound. Paths resolve from the catalog directory. The supplied `sfx/catalog.yaml` starts empty and contains no third-party media.

```yaml
clips:
  - name: bell
    file: clips/bell.wav
    duration_ms: 1000
    tags: [glocke, chime]
    license: CC0-1.0
    origin: recorded by the project owner
    version: '1'
    gain_db: -2.0
```

`scenechime sfx validate sfx/catalog.yaml` checks names, provenance, files, stream validity and measured duration with ffprobe. The response includes up to five issues. Pass `--details` for all of them. A false `ok` indicates catalog findings.

`scenechime sfx resolve project.yaml sfx/catalog.yaml` previews matches for sound cues that lack assets. It uses exact names first and exact tags second. A bracket direction such as `[Glocke: leise]` uses the label. Ambiguous or invalid clips remain unresolved and are reported. Existing assets are left unchanged. Successful matches retain the original cue anchor and use the measured duration, relative asset path and catalog gain if no cue gain was specified.

Use `--apply` to write the project with a backup. A concurrent modification prevents the write. Repeating the operation leaves resolved cues unchanged. `--dry-run` explicitly requests preview. Resolution does not fetch files or align speech word marks.


Generate a deterministic chime with `scenechime sfx generate sfx/catalog.yaml bell --seed 42 --duration-ms 1200`. The command previews by default. `--apply` creates a mono 48 kHz WAV and adds a catalog entry. The seed and duration fully determine the samples. A duration of 1–60000 ms is supported. Clip names use ASCII letters, numbers, underscores or hyphens and cannot be reserved Windows device names.

The generated entry defaults to the license value `unspecified`. Set `--license <text>` when you have chosen an appropriate license. Repeating the same command is safe. A different existing clip or WAV with the same name is refused. The existing catalog is backed up when changed. If another process changes the catalog between the preview and write, the WAV can remain in the catalog directory; resolve the conflict and retry to reuse it.
