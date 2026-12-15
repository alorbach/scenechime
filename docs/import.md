# Import and role checks

Use `scenechime import-skript script.md` to preview a project from a text or Markdown script. Uppercase speaker labels such as `RONJA (leise): ...` become speech cues. Bracketed directions become cues and retain their text. The importer assigns stable identifiers in script order. Generated speech cues require recordings and timing before rendering.

Use `scenechime import-legacy <root> --output <project.yaml>` to preview an episode tree containing one `manifest.json`, `mix_meta.json` and `scenes.json`. The importer resolves recordings and pictures against the tree and reconstructs the reference line starts, song slots, music, sound-effect markers, scenes, cast and title card. If the tree has exactly one SRT file, it also imports its subtitle text and timestamps. SRT subtitles during the song anchor to its start. Existing word alignment is not inferred.

When metadata files are spread across directories, pass all three source paths directly.

```sh
scenechime import-legacy \
  --manifest aufnahmen/kapitel-17/manifest.json \
  --mix-meta folge-17/mix_meta.json \
  --scenes video/folge-17/scenes.json \
  --srt video/folge-17/folge-17.srt \
  --assets-root . --episode-id folge-17 --output folge-17.yaml
```

In this mode, media discovery includes each metadata file's directory and the optional shared `--assets-root` for directories such as `images`, `lieder` and `sfx`. Relative asset paths try the corresponding metadata directory first, then the shared root. Without `--srt`, the importer looks for SRT files beside the chosen scenes file. It also looks there for `bildauftrag.md`. The default output is `episode.yaml` beside the scenes file. Without `--episode-id`, the importer uses the chapter number from the manifest, for example `folge-17`, or the scenes directory name if there is no chapter number. `--episode-id` also overrides the input directory name in tree mode.

Directory discovery does not follow symlinks. A selected import source or media reference that points to a symlink produces `import_symlink_rejected`. Pass the real path explicitly, use a regular copy, or use a hardlink. For media search, pass the real directories as source locations.

Both commands preview by default. Add `--apply` to write the project. `--dry-run` explicitly requests preview. An existing output with different bytes is refused. Repeating an identical import is safe. Source files are read only. The output path must have an existing parent directory and a YAML or JSON extension. Asset references are relative to that output directory. Missing source filenames remain unresolved. When searching by filename, the importer prefers longer matching path suffixes. At the same suffix length, files outside `scenechime-test` and `scenechime-test-*` directories take precedence. Explicit paths and exact relative matches still take priority. If the best candidates are tied, the response field `unresolved_assets` maps each affected cue or scene ID to sorted candidate paths relative to the project when possible. The project keeps the asset unset, and `status --details` reports `asset_ambiguous` with the candidates. Set the asset to the intended file or rerun the import with a narrower media root. Use a single-episode tree to avoid ambiguous manifests and media.

Durations for available speech and effects come from ffprobe. Where a recording cannot be measured, speech duration is estimated from adjacent line starts and the manifest pause, and an effect without a duration gets zero duration. A post-roll pause may be inferred from the reference mix duration. Reference cue starts remain based on mix metadata. Imports require review before using the data to render a final mix.

Legacy scene anchors preserve the original lead-in before each cut. `line:NNN` starts the image 350 ms before the line and `song` or `song+N` starts it 600 ms before the corresponding song position. Lead-ins that would precede the episode start are shortened to reach zero. The resulting anchors still follow their cues when the timeline changes. `start` and `t:SECONDS` refer to fixed episode times. To update an earlier SceneChime import, reimport the legacy data to a new project file.

Run `scenechime check roles project.yaml` for structured findings about unlisted speakers, consecutive lines by the same non-narrator and some direction mismatches. These are heuristics and require human review. They do not establish which speaker is correct.

When the chosen `scenes.json` has a `bildauftrag.md` beside it, that original is preferred even if generated briefs exist elsewhere. Its content is stored in `metadata.image_brief_markdown` and included as an appendix in the generated image brief. Recognized character names in scene notes are carried into scene metadata. Files containing obvious credentials are rejected. Generated SceneChime output folders are excluded during discovery. When multiple subtitle files are present, the episode-named SRT beside `scenes.json` takes precedence. Ambiguous choices produce an error.
