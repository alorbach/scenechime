# Mix audio

Run `scenechime mix project.yaml --dry-run` to validate and preview the planned outputs without starting FFmpeg or writing files. Run `scenechime mix project.yaml` to render both MP3 variants. Use `--variant mit-musik` or `--variant ohne-musik` to select one. The second variant excludes music beds and keeps every song, including the title song if present as a song cue.

The output directory defaults to the project directory. To use another existing directory, pass `--output-dir <directory>`. SceneChime derives filenames from the project episode ID. The outputs are `<episode-id>-mit-musik.mp3`, `<episode-id>-ohne-musik.mp3`, and `<episode-id>-mix-report.json`. Pass `--timeline` to also write a Markdown timeline. Existing results are backed up when they change. Repeating a render with identical results leaves them in place.

## Processing

FFmpeg with the libmp3lame encoder must be on PATH. The mixer resolves cue placements in milliseconds and uses 48 kHz stereo. It applies optional gain and fades from the project, loops cues with `loop: true`, and fills the remainder of shorter non-looped cues with silence. Natural pauses and word anchor timing are preserved. Music beds default to 2.5 dB of ducking with a 1150 ms hold while speech is active. `duck.depth_db` and `duck.hold_ms` override those defaults for a bed. Effects are attenuated against the voice in 10 ms blocks with a −1.6 dB ceiling by default. Set `sfx_ceiling_db` in the project to change that ceiling. No voice EQ or compression is applied per line.

Loudness normalization uses two FFmpeg loudnorm passes. The project can set `loudness.lufs` and `loudness.true_peak`, with defaults of −16 LUFS and −1.5 dBTP. The mixer preserves the float sum and attenuates a hot premix before normalization to leave at least 1 dB of sample-peak headroom. It measures the decoded MP3 and can retry from the same uncompressed master with adjusted gain, aiming for ±0.1 LU. The true peak ceiling takes priority when the available headroom limits the correction. A file above the ceiling after the final attempt causes the mix to fail before publication. A mix outside the loudness tolerance or without a reliable measurement yields a warning.

SceneChime verifies the decoded duration within 10 ms of the end of the last audio cue. A file's container duration may include codec padding.

## Reports

The command returns the delivered MP3 metrics per rendered variant along with the report path and the result of each write. The report uses schema version 1 and includes target LUFS and dBTP, actual integrated LUFS, loudness range, true peak, deviation from target, duration in milliseconds, warnings, the list of cue time ranges, and speech line starts keyed by line ID. Metrics unavailable for the mix are `null`. Each variant also reports the normalization input trim (`premix_gain_db`), final encode trim (`encoder_gain_db`) and number of encode attempts.

A render writes intermediate PCM files in the OS temporary directory and acquires the shared per-user render lock described in [the queue documentation](queue.md). A concurrent render attempt returns `render_busy`. Every variant must render and pass its duration check before publication of episode files begins. Individual outputs are written atomically, followed by the report. If publication fails partway through, rerunning the same command safely completes it.
