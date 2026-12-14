# Record speech with ElevenLabs

The cast maps each speech cue's speaker to an ElevenLabs voice ID. Set the API key in the process environment as ELEVENLABS_API_KEY. The key needs read access to the subscription balance and permission for text to speech. Install curl, FFmpeg and ffprobe on PATH. Use a project with a local, writable directory.

```sh
scenechime tts episode.yaml --dry-run
scenechime tts episode.yaml --lines 017,018 --max-credits 400 --apply
scenechime tts episode.yaml --retake 017 --reason "Clipped last syllable" --apply
scenechime tts episode.yaml --retake 017 --reason "Pronunciation" --fallback "Ab und zu." --apply
```

The preview is the default and works offline. It reports characters and a conservative credit estimate by speaker. Credit reservations count one unit per UTF-8 byte in the complete request text, including pronunciation substitutions and audio tags. This may exceed the credits ElevenLabs charges. The default local limit is 1,000 per invocation. Use --max-credits to change it. Requests exceeding either the local cap or the included subscription balance stop before synthesis. If the account changes during a run, ElevenLabs can decline subsequent requests. Previously completed takes and project edits are retained. The command has no billing or purchase action. Check the ElevenLabs account settings for independent provider spending limits.

Speech without a local recording is selected by default. --lines limits the selection to specific line or cue IDs. --retake targets an existing or missing recording with an explicit reason. Repeat the same retake to reuse its completed take, or use a distinct reason for another take. --fallback reserves credits for an alternate wording and tries it if ElevenLabs rejects the primary text request or if the resulting audio is unusable. Missing credentials, credit exhaustion, rate limits and connection errors do not trigger a fallback.

Set cast.provider to elevenlabs or omit it. Set cast.voice_id to the voice ID and cast.model to a supported text-to-speech model. Supported models are eleven_multilingual_v2 (default), eleven_v3, eleven_v4, eleven_v4_turbo, eleven_flash_v2_5 and eleven_turbo_v2_5. Per-speaker pronunciation substitutions match complete words or phrases, case-sensitively. Audio tags from cast.tags are prepended for the v3 and v4 models. The script text is retained. The take ledger includes the script text, the submitted text, voice, model, settings, retake reason, relative file path, text and audio fingerprints, credit estimate, and the reported charge when available.

SceneChime trims leading and trailing silence below −42 dB and retains up to 50 ms of padding per edge. Each take is stored as a WAV under takes/ next to the project. Per-line gain remains a mix parameter. The command assigns the take and its measured duration in the project using the shared backup routine. If the old recording has word anchors, adjust those anchors before generating a replacement. A take that cannot be linked because its new duration invalidates the timeline is retained for reuse after the project is corrected.

The ledger starts an attempt before making the provider request. If the result is ambiguous after a connection loss or interruption, inspect the ledger and use --retry-uncertain to allow a fresh request while accepting that the earlier request may already have incurred a charge. An explicit provider credit error returns credits_exhausted. Missing or rejected credentials return tts_auth_failed. Both use exit code 3.

Credentials are read from the environment, passed to curl over standard input, and excluded from command output. Synthesis sends the selected text and voice settings to ElevenLabs. Run --apply only with text that may be shared with the provider.

[ElevenLabs speech API](https://elevenlabs.io/docs/api-reference/text-to-speech/convert) · [Subscription API](https://elevenlabs.io/docs/api-reference/user/subscription/get)
