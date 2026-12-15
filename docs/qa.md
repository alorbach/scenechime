# Quality checks and word times

Transcript objects accept an exact cue ID or line ID. A bare numeric key is also accepted for `line:` IDs, with the exact ID taking priority. Number words and numeric forms such as `viermal` and `4-mal` are normalized for comparison. Whitespace-only word splits retain the raw word difference without a warning. A non-Latin transcript against a Latin script produces `non_latin_transcript`, in addition to any text mismatch. The hiss heuristic is skipped for clips shorter than 1.5 seconds, and duration and level outliers are informational. Local Whisper receives cast names as a vocabulary hint, never the scripted dialogue.

For `qa --lines`, numeric shorthand such as `039` also selects the corresponding `line:039` when unambiguous. Exact cue IDs take precedence. Ambiguous line IDs produce `qa_lines_ambiguous` and require an exact cue ID.

For `--model`, speech with similarity below 0.9 or a non-Latin artifact is retried once with 0.5 seconds of silence at each end and no voice activity filter. The result is a second opinion and cannot silently replace the first transcript. An explicitly supplied `--second-transcripts` entry takes precedence. Offline transcript input does not run a model or automatic retry.

Use an existing transcript to run QA offline, or install Python and faster-whisper in the same environment that launches SceneChime. For model inference, pass the path to a local CTranslate2 model directory containing `model.bin`, `config.json` and `tokenizer.json`. A converted large-v2 model works with this interface. The subprocess runs offline, uses German for recognition, and leaves the provider diagnostics off stdout. CPU with int8 is the default. Use `--device cuda` for a compatible CUDA installation.

For Python environment setup and explanations of `qa_whisper_failed` reasons, see [Troubleshoot local Whisper](whisper.md).

```sh
scenechime qa episode.yaml --dry-run --lines 001,002
scenechime qa episode.yaml --transcripts recognized.json --details
scenechime qa episode.yaml --model /models/whisper-large-v2 --device cuda --apply
scenechime align episode.yaml 001 --words timed-words.json
scenechime align episode.yaml 001 --words timed-words.json --apply
```

For a preview that includes the output target, use `--dry-run --output episode-qa-report.json`. Run with `--apply` to store the full report as `<episode-id>-qa-report.json` beside the project, or use `--output` to choose another local JSON path. Backup rules apply. QA returns compact issue codes and counts by default. Pass `--details` for hypotheses, word changes, and measurements. `passed` is false when a line fails or a supplied mix fails alignment. A completed check returns exit code 0 even when it finds issues.

Offline transcript files contain a `lines` object keyed by cue ID or stable line ID. A value can be the recognized text or an object containing `text` and optional `words`. The latter contains entries such as `{"word":"Lauf","start":0.1,"end":0.3}`. Times are relative to the recording in seconds. Use `--second-transcripts` to supply a separate transcription pass for ambiguous lines. If the second pass matches after the first failed, QA reports disagreement for review.

When a second transcript is available, `--details` and the saved report include its text as `second_hypothesis` and its score after normalization and configured aliases as `second_similarity`. The second hypothesis is included even when it also differs from the script. It does not replace the first hypothesis. Both fields are null when no second transcript exists. Compact output remains unchanged.

Clips of at most two seconds with at most three scripted words get a `short_line_variation` warning when the transcripts agree on the words following a known German narration verb and differ only in a supported inflection, contraction or close spelling of that verb. Missing dialogue and changes to names, negatives or numbers still use the regular comparison.

Known standalone subtitle credits absent from the script, such as “Untertitelung”, produce `transcription_artifact`. These transcripts are excluded from evidence for a mismatch. A contradictory second transcript can still produce a failure. An inserted article qualifies for `short_line_variation` only before an unchanged, single-word name from the cast. If one pass returns a known subtitle artifact and the other captures only the cast name in a short narration tag, QA reports `incomplete_speech_tag`. Listen to these clips to check whether the verb is actually audible. Warnings allow the QA check to pass and remain visible in the report. Both hypotheses and their original scores remain available for listening review.

Normalization treats `daß` as `dass`, `Nr.` as `Nummer`, and `wär's` as `wäre es`. Character similarity also ignores separators in compounds. Other uses of `ß` are preserved, so distinct words such as `Maße` and `Masse` are not merged.

The comparison normalizes case, punctuation, and digit strings up to 999999 to spoken German numbers. `--min-similarity` accepts a threshold from 0 to 1 and defaults to 0.9. The decision uses the higher of word similarity and character similarity. The character score ignores word separators so differently split compounds can match, and falls back to word similarity for cues over 4096 characters. Discrepancies within the threshold still produce a warning. The detailed report includes both scores, raw word error rate, missing words, and added words.

Use `--aliases aliases.json` for explicitly accepted transcript spellings, such as `{"lili":"lilly"}`. The mapping applies to complete words or phrases in the recognized text. A configured alias can make a match exact, while the raw word difference remains in the detailed report alongside the normalized word error rate and the alias replacement count. Child voice checks use the configured cast pronunciation substitutions. A transcript can reveal a different word choice, while a listening pass is still needed for pronunciation details such as Ch sounds.

FFmpeg decodes audio locally for RMS, peak, duration, silence and high-frequency checks. The audio checks report warning candidates for hiss, clipping, noise and unusually long silence. These values are waveform heuristics that benefit from listening review. Add accepted deviations in `exceptions` with `line_id`, `reason`, `approved_by` and optionally a matching finding `code`. The full report preserves suppressed findings separately.

To check the rendered mix, pass `--mix mix.mp3` together with `--mix-words mix-words.json` or a local model. The transcript format for this operation is an object containing `words`. QA compares words in the resolved speech and song intervals and records unresolved lines in `mix.ohne_alignment`. It can measure lyric coverage when a song cue supplies its lyrics as `text`.

`align` produces word marks relative to a speech or song cue. It accepts `--words` in the same timed-word format or `--model` for offline transcription. The first occurrence uses the normalized word and later occurrences add `.2`, `.3` and so on. The command reports matched coverage before writing. With `--apply` it validates the proposed timeline and stores the marks with a backup. Listen to ambiguous matches before applying them.
