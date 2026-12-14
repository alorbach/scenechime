# Render queue

Use a JSON file in a local directory for the queue. Pick a separate filename from the project and its render outputs. The file is created on the first enqueue.

```sh
scenechime queue add queue.json mix episode.yaml --variant beide
scenechime queue add queue.json render-video episode.yaml --profile spotify
scenechime queue run queue.json
scenechime queue status queue.json
```

`queue run` starts a detached worker. It processes jobs in insertion order, including jobs appended while it is running. A second invocation reports the current queue and `started: false` while the worker is active. The worker shares its render lock with direct mix and video commands. When the lock is held by another render, the queued job waits. Processes on the same account share one lock directory regardless of their temporary directories. The default is `%LOCALAPPDATA%/SceneChime/locks` on Windows and `/tmp/scenechime-<user-id>` on Unix. Set `SCENECHIME_LOCK_DIR` to an absolute, private local directory to isolate tests. Production processes should share the same lock directory.

`queue list` and `queue status` return counts and a bounded list of job summaries. Each summary has an ID, command kind, stage, attempt count and result code. The queue retains the last 64 job events. It records error codes and omits subprocess output and error text. Exit status from `queue run` covers startup. Read the job's result in `queue status`.

Use `queue cancel queue.json 2` to cancel a pending job. A running job continues and is reported as running. Adding a job with identical options while it is pending or running returns the existing ID. An interrupted worker leaves its last running job in the queue. The next `queue run` recovers it and retries with the same options. Render outputs still use the common backup and atomic write rules. A failed job stays in the queue history and can be added as a new job after correcting the failure.

Pass `--dry-run` with `add`, `cancel` or `run` for a read-only preview. Before a worker renders, it checks the render plan and prevents output paths from replacing its queue file. It checks free space for the video profile and the mix command estimates its temporary storage. The queue backs up its state before changes and keeps its history. Queue files have a 4 MiB limit. For a new batch, use a new queue file to retain old history.

## Resource checks

The worker checks memory before each job. Linux uses available physical memory and the tightest visible cgroup v2 limit after subtracting current usage. Windows uses the lower of available physical memory and available commit. Other platforms continue when memory figures are unavailable.

The default reserve is 512 MiB. Set `SCENECHIME_QUEUE_MEMORY_RESERVE_MIB` to change it. The estimate adds 256 MiB plus MP3 handling overhead for a mix, or 1 GiB for video. These are admission estimates. Different inputs and processes can raise or lower actual usage, and the check cannot prevent another process from consuming memory later. A low-memory job is marked failed with `queue_memory_insufficient` and can be added again when resources are available.

The video disk estimate includes high-quality H.264 CRF 15 segments at 5.2 MB per second, two copies of the final MP4 at 0.65 MB per second each, and 64 MiB of working overhead. For a 509.2-second episode, the estimate is about 3.38 GB before backups. Segment sizes vary with image content. When prior video or sidecar files exist, their sizes are added on the backup volume. If `SCENECHIME_BACKUP_DIR` points to a different volume, the worker checks the available space on each volume. The mix command checks its own temporary PCM storage.
