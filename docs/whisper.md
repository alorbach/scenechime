# Troubleshoot local Whisper

SceneChime uses one worker with four CPU threads, beam size 5 and temperature
0.0 for both the initial transcription and the padded retry. A single
temperature disables the library's higher-temperature fallback sampling.
Repeated transcriptions may still differ across hardware, library or model
versions and numerical backends. These settings do not guarantee identical
results, and an ambiguous recording still needs listening review.

A local model run records `whisper_environment` in saved QA reports and
`--details` output. Compare the Python and package versions, operating system,
CPU architecture, decoding settings, and SHA-256 hashes of the model weights
and tokenizer files before comparing transcripts. The `binary` section records
SceneChime's package version and Rust target metadata, including the target OS,
architecture, target environment and Linux libc when known. Different builds can
share these values. To identify a specific executable, compare its checksum
separately. The report does not include the Rust compiler version.
The `audio_sha256` map records the encoded speech file
hash by cue ID. Compare `decoded_pcm_sha256` to check whether PyAV produced the
same 16 kHz mono samples. It hashes the little-endian 32-bit floating-point
representation of the samples passed to Whisper in the initial pass, before
any retry padding. Both maps cover speech clips and exclude the episode mix.
The report also records whether `--verify-all` was enabled, along with a hash
of the cast prompt and the CTranslate2 compute type when available. On
Linux it records a fixed set of relevant instruction flags common to the
processors listed in `/proc/cpuinfo`. A null value means the information could
not be collected. The report omits local paths, hostnames, raw system
information and collection timestamps.

SceneChime starts `python3` on Linux and macOS and `python` on Windows. The interpreter uses isolated mode, which excludes packages installed only in the user site-packages directory. Activate the virtual environment before launching SceneChime. To check the interpreter from the same shell, run `python3 -I -B -c "import faster_whisper"` or use `python` on Windows.

The JSON error `qa_whisper_failed` includes a reason when the subprocess cannot start or complete.

| Reason | What to check |
|---|---|
| `python_not_found` or `python_start_failed` | Python must be available on PATH and executable. |
| `faster_whisper_missing` | Install faster-whisper in the active virtual environment or system Python environment. |
| `pyav_missing`, `python_dependency_missing` or `python_import_failed` | Check the faster-whisper dependencies and their native libraries. |
| `pyav_incompatible` | Install a PyAV version compatible with the installed faster-whisper release. |
| `cuda_failed` | Check CUDA and cuDNN or use `--device cpu`. |
| `python_io_failed` or `python_exit_failed` | Check temporary storage, local CTranslate2 model files and the Python environment. |

SceneChime checks a bounded portion of stderr for known failure patterns. The report contains fixed descriptions and omits the original traceback and environment data.
