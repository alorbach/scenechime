# Song and line editing

Changes are previews by default. Add `--apply` to write or `--dry-run` to make preview explicit. Project edits use an original-content check and create a backup before replacement. JSON/YAML is reserialized, so formatting and comments may change on apply.

## Songs

```
scenechime plan episode.yaml --compare-songs version-a.wav version-b.wav --song song-id
scenechime song align-words episode.yaml song-id --words whisper.json
scenechime song align-words episode.yaml song-id --words whisper.json --audio chosen.wav --apply
```

The comparison inspects local WAV files with ffprobe, reporting sample rate, channels, duration, duration delta, shifted cues, and warnings. Mono and stereo WAV are accepted. If the old song has dependent word anchors, the existing replacement planner reports that fresh marks are needed. Images after a song or after the episode audio are flagged for review; a warning does not prove a mistake. There is no automatic Suno download. Download or adopt the chosen version only with explicit authorization.

The alignment input is local JSON with a `words` array containing `word`, `start` and `end` (seconds). The song cue's `text` supplies the lyric words for a sequential match. Coverage is matched words divided by lyric words. Marks are lowercased alphanumeric words; repeated matched words receive suffixes such as `word#2`. Inspect the result and listen: these are automatic timestamps, not verified timing. Any existing word anchor must still resolve. With `--audio`, the WAV, its duration, and new marks are applied together after timeline validation. Without it, the file only supplies marks for the current song.

## Lines and reuse

```
scenechime line replace episode.yaml line-id new-take.wav
scenechime line retarget-speaker episode.yaml line-id speaker --reason "reason" --approved-by "name" --apply
scenechime reuse find episode.yaml --line line-id
scenechime reuse apply episode.yaml line-id earlier.yaml source-line --reason "reason" --approved-by "name" --apply
scenechime reuse apply episode.yaml line-id earlier.yaml source-line --reason "reason" --approved-by "name" --start-word hello --end-word world --apply
```

Line replacement measures the new take and previews duration and dependent timeline changes. Existing word anchors block replacement until fresh marks can be provided. Retargeting changes the speaker assignment without generating audio; a reason and approving name are recorded as an exception.

Reuse searches the project directory and its immediate subdirectories for JSON/YAML projects in the same declared series. It reports matching text and speaker when the source asset is available; configured provider, voice, model and settings must agree when present on both projects. A reuse records its source and reason. Both word bounds are required for a trim. The start is the selected word's mark and the end is the next word mark (or the source end); the target text must match the selected marked words. On apply, ffmpeg writes a separate PCM WAV and the original take is untouched. The preview does not produce audio. A failed subsequent project update can leave the generated take in place and reports its path. Review the audio and word boundaries by ear.
