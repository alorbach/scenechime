//! Persistent, restartable render queue with a single detached worker.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::{backup, mix};

const STATE_LIMIT: u64 = 4 * 1024 * 1024;
const EVENT_LIMIT: usize = 64;
const DISPLAY_LIMIT: usize = 12;
const RETRY_DELAY: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    Mix,
    RenderVideo,
}

impl Kind {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "mix" => Some(Self::Mix),
            "render-video" => Some(Self::RenderVideo),
            _ => None,
        }
    }

    fn execute(self, args: &[String]) -> Result<Value, Value> {
        match self {
            Self::Mix => mix::run(args),
            Self::RenderVideo => {
                let mut argv = vec!["render-video".into()];
                argv.extend_from_slice(args);
                crate::video::run(&argv)
            }
        }
    }

    fn normalize(self, args: &[String]) -> Result<Vec<String>, Value> {
        let (project, mut rest) = args.split_first().ok_or_else(usage)?;
        let mut normalized = vec![path_string(&local_existing(Path::new(project))?)?];
        let mut seen = std::collections::HashSet::new();
        while let Some((flag, tail)) = rest.split_first() {
            rest = tail;
            if !seen.insert(flag) {
                return Err(usage());
            }
            normalized.push(flag.clone());
            match (self, flag.as_str()) {
                (Self::Mix, "--timeline") | (Self::RenderVideo, "--keep-seg") => continue,
                (Self::Mix, "--variant") => {
                    let (value, tail) = rest.split_first().ok_or_else(usage)?;
                    if !matches!(value.as_str(), "mit-musik" | "ohne-musik" | "beide") {
                        return Err(usage());
                    }
                    normalized.push(value.clone());
                    rest = tail;
                }
                (Self::RenderVideo, "--profile") => {
                    let (value, tail) = rest.split_first().ok_or_else(usage)?;
                    if value != "spotify" {
                        return Err(usage());
                    }
                    normalized.push(value.clone());
                    rest = tail;
                }
                (Self::Mix, "--output-dir") => {
                    let (value, tail) = rest.split_first().ok_or_else(usage)?;
                    normalized.push(path_string(&local_existing(Path::new(value))?)?);
                    rest = tail;
                }
                (Self::RenderVideo, "--audio" | "--output") => {
                    let (value, tail) = rest.split_first().ok_or_else(usage)?;
                    normalized.push(path_string(&local_target(Path::new(value))?)?);
                    rest = tail;
                }
                _ => return Err(usage()),
            }
        }
        Ok(normalized)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    id: u64,
    kind: Kind,
    args: Vec<String>,
    stage: Stage,
    attempts: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<String>,
}

impl Job {
    fn summary(&self) -> Value {
        json!({
            "id":self.id,"kind":self.kind,"stage":self.stage,"attempts":self.attempts,"result_code":self.outcome
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    unix_time: i64,
    job_id: u64,
    event: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    version: u8,
    next_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worker_pid: Option<u32>,
    jobs: Vec<Job>,
    events: Vec<Event>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: 1,
            next_id: 1,
            worker_pid: None,
            jobs: Vec::new(),
            events: Vec::new(),
        }
    }
}

impl State {
    fn event(&mut self, job_id: u64, event: &'static str) {
        self.events.push(Event {
            unix_time: OffsetDateTime::now_utc().unix_timestamp(),
            job_id,
            event: event.into(),
        });
        let extra = self.events.len().saturating_sub(EVENT_LIMIT);
        self.events.drain(..extra);
    }

    fn validate(&self) -> Result<(), Value> {
        if self.version != 1
            || self.next_id == 0
            || self.events.len() > EVENT_LIMIT
            || self
                .jobs
                .iter()
                .any(|job| job.id == 0 || job.id >= self.next_id)
            || self.jobs.windows(2).any(|pair| pair[0].id >= pair[1].id)
        {
            return Err(failure("queue_invalid", "The queue history is invalid."));
        }
        Ok(())
    }

    fn overview(&self) -> Value {
        let count = |stage| self.jobs.iter().filter(|job| job.stage == stage).count();
        let jobs: Vec<_> = self
            .jobs
            .iter()
            .filter(|job| matches!(job.stage, Stage::Running | Stage::Queued))
            .chain(
                self.jobs
                    .iter()
                    .rev()
                    .filter(|job| !matches!(job.stage, Stage::Running | Stage::Queued)),
            )
            .take(DISPLAY_LIMIT)
            .map(Job::summary)
            .collect();
        let next = self
            .jobs
            .iter()
            .find(|job| job.stage == Stage::Queued)
            .map(|job| job.id);
        json!({
            "ok":true,"counts":{"queued":count(Stage::Queued), "running":count(Stage::Running),
              "done":count(Stage::Done),"failed":count(Stage::Failed),"cancelled":count(Stage::Cancelled)},
            "next_job_id":next,"jobs":jobs,"truncated":self.jobs.len()>DISPLAY_LIMIT,
        })
    }
}

fn failure(code: &'static str, message: &'static str) -> Value {
    json!({"code":code, "message":message})
}

fn io_failure(_: io::Error) -> Value {
    failure(
        "queue_io_failed",
        "Cannot read or write the local render queue.",
    )
}

fn usage() -> Value {
    failure(
        "invalid_arguments",
        "Use queue add <queue.json> <mix|render-video> <project> [options] [--dry-run], queue list|status <queue.json>, queue run <queue.json> [--dry-run], or queue cancel <queue.json> <id> [--dry-run].",
    )
}

fn safe_code(error: &Value) -> &str {
    error["code"]
        .as_str()
        .filter(|code| {
            !code.is_empty()
                && code.len() <= 64
                && code
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        })
        .unwrap_or("render_failed")
}

fn is_local(path: &Path) -> bool {
    let path = path.to_string_lossy().replace('/', "\\");
    match path.strip_prefix("\\\\?\\") {
        Some(rest) => matches!(
            rest.as_bytes(),
            [b'A'..=b'Z' | b'a'..=b'z', b':', b'\\', ..]
        ),
        None => !path.starts_with("\\\\"),
    }
}

fn local_existing(path: &Path) -> Result<PathBuf, Value> {
    let error = || {
        failure(
            "queue_nonlocal_path",
            "Queue inputs and outputs must use local paths.",
        )
    };
    if !is_local(path) {
        return Err(error());
    }
    let path = fs::canonicalize(path).map_err(io_failure)?;
    if !is_local(&path) {
        return Err(error());
    }
    Ok(path)
}

fn local_target(path: &Path) -> Result<PathBuf, Value> {
    if !is_local(path) {
        return Err(failure(
            "queue_nonlocal_path",
            "Queue inputs and outputs must use local paths.",
        ));
    }
    let name = path.file_name().ok_or_else(usage)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(local_existing(parent)?.join(name))
}

fn path_string(path: &Path) -> Result<String, Value> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| failure("queue_invalid_path", "Queue paths must be valid UTF-8."))
}

fn read_state(path: &Path) -> Result<(State, Option<Vec<u8>>), Value> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => {
            return Err(failure(
                "queue_invalid_path",
                "Queue file must be a regular file.",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok((State::default(), None));
        }
        Err(error) => return Err(io_failure(error)),
        _ => {}
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(io_failure)?
        .take(STATE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(io_failure)?;
    if bytes.len() as u64 > STATE_LIMIT {
        return Err(failure(
            "queue_too_large",
            "Queue exceeds its maximum state size.",
        ));
    }
    let state: State = serde_json::from_slice(&bytes)
        .map_err(|_| failure("queue_invalid", "Could not read the render queue state."))?;
    state.validate()?;
    Ok((state, Some(bytes)))
}

fn update<T>(
    path: &Path,
    write: bool,
    mutate: impl FnOnce(&mut State) -> Result<T, Value>,
) -> Result<T, Value> {
    // Separate transaction and file locks let us use the shared backup API
    // without reacquiring a lock already held by this process.
    let transaction = path.with_extension("queue-transaction");
    let _guard = if write {
        Some(backup::lock(&transaction)?)
    } else {
        None
    };
    let (mut state, original) = read_state(path)?;
    let result = mutate(&mut state)?;
    if write {
        let bytes = serde_json::to_vec_pretty(&state).map_err(|_| {
            failure(
                "serialization_failed",
                "Could not serialize the render queue.",
            )
        })?;
        if bytes.len() as u64 > STATE_LIMIT {
            return Err(failure(
                "queue_too_large",
                "Queue exceeds its maximum state size.",
            ));
        }
        match original {
            Some(original) => {
                backup::write_if_current(path, &original, &bytes, false)?;
            }
            None => {
                backup::create_or_same(path, &bytes, false)?;
            }
        }
    }
    Ok(result)
}

fn add(path: &Path, kind: Kind, args: &[String], dry_run: bool) -> Result<Value, Value> {
    let args = kind.normalize(args)?;
    update(path, !dry_run, |state| {
        if let Some(job) = state.jobs.iter().find(|job| {
            job.kind == kind
                && job.args == args
                && matches!(job.stage, Stage::Queued | Stage::Running)
        }) {
            return Ok(json!({"ok":true,"changed":false,"dry_run":dry_run,"job":job.summary()}));
        }
        let id = state.next_id;
        state.next_id = id
            .checked_add(1)
            .ok_or_else(|| failure("queue_too_large", "The queue cannot assign another job ID."))?;
        let job = Job {
            id,
            kind,
            args,
            stage: Stage::Queued,
            attempts: 0,
            outcome: None,
        };
        let summary = job.summary();
        state.jobs.push(job);
        state.event(id, "queued");
        Ok(json!({"ok":true,"changed":true,"dry_run":dry_run,"job":summary}))
    })
}

fn cancel(path: &Path, id: u64, dry_run: bool) -> Result<Value, Value> {
    update(path, !dry_run, |state| {
        let job = state
            .jobs
            .iter_mut()
            .find(|job| job.id == id)
            .ok_or_else(|| failure("queue_job_missing", "No such queue job."))?;
        if job.stage == Stage::Cancelled {
            return Ok(json!({"ok":true,"id":id,"changed":false,"dry_run":dry_run}));
        }
        if job.stage != Stage::Queued {
            return Err(failure(
                "queue_job_not_pending",
                "Only queued jobs can be cancelled.",
            ));
        }
        job.stage = Stage::Cancelled;
        job.outcome = Some("cancelled".into());
        state.event(id, "cancelled");
        Ok(json!({"ok":true,"id":id,"changed":true,"dry_run":dry_run}))
    })
}

fn temp_guard(name: &str) -> Result<Option<File>, Value> {
    let path = mix::render_lock_dir()?.join(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() => {
            return Err(failure(
                "queue_invalid_lock",
                "Queue lock must be a regular file.",
            ));
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(io_failure(error)),
        _ => {}
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(io_failure)?;
    match fs2::FileExt::try_lock_exclusive(&file) {
        Ok(()) => Ok(Some(file)),
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            Ok(None)
        }
        Err(error) => Err(io_failure(error)),
    }
}

const RUNNER_LOCK: &str = ".scenechime-queue-runner.lock";
const LAUNCH_LOCK: &str = ".scenechime-queue-launch.lock";

#[cfg(windows)]
fn spawn_worker(command: &mut Command) -> io::Result<std::process::Child> {
    use std::{ffi::c_void, os::windows::process::CommandExt};

    type Handle = *mut c_void;
    const HANDLE_FLAG_INHERIT: u32 = 1;
    const ERROR_INVALID_HANDLE: i32 = 6;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(slot: u32) -> Handle;
        fn GetHandleInformation(handle: Handle, flags: *mut u32) -> i32;
        fn SetHandleInformation(handle: Handle, mask: u32, flags: u32) -> i32;
    }

    struct Restore(Vec<Handle>);
    impl Drop for Restore {
        fn drop(&mut self) {
            for &handle in &self.0 {
                // These handles belong to this process and are still open.
                unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
            }
        }
    }

    // Only the new null handles should go to the worker. A launcher receiving
    // stdout/stderr through a parent pipe may itself have inheritable handles.
    // Leaving those open in the worker would delay EOF until the render ends.
    let mut restore = Restore(Vec::new());
    for slot in [-10i32, -11, -12] {
        let handle = unsafe { GetStdHandle(slot as u32) };
        if handle.is_null() || handle as isize == -1 {
            continue;
        }
        let mut flags = 0;
        if unsafe { GetHandleInformation(handle, &mut flags) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_INVALID_HANDLE) {
                continue;
            }
            return Err(error);
        }
        if flags & HANDLE_FLAG_INHERIT != 0 {
            if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            restore.0.push(handle);
        }
    }

    // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP.
    command.creation_flags(0x0000_0008 | 0x0000_0200).spawn()
}

#[cfg(not(windows))]
fn spawn_worker(command: &mut Command) -> io::Result<std::process::Child> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command.spawn()
}

fn launch(path: &Path, dry_run: bool) -> Result<Value, Value> {
    let (state, _) = read_state(path)?;
    let pending = state
        .jobs
        .iter()
        .any(|job| matches!(job.stage, Stage::Queued | Stage::Running));
    if dry_run || !pending {
        let mut result = state.overview();
        result["started"] = json!(false);
        result["dry_run"] = json!(dry_run);
        return Ok(result);
    }
    let already_running = || -> Result<Value, Value> {
        let mut result = read_state(path)?.0.overview();
        result["started"] = json!(false);
        result["worker_running"] = json!(true);
        Ok(result)
    };
    let Some(_start) = temp_guard(LAUNCH_LOCK)? else {
        return already_running();
    };
    let Some(runner) = temp_guard(RUNNER_LOCK)? else {
        return already_running();
    };
    drop(runner);
    let mut command = Command::new(std::env::current_exe().map_err(io_failure)?);
    command
        .args(["queue", "worker"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = spawn_worker(&mut command).map_err(|_| {
        failure(
            "queue_worker_start_failed",
            "Could not start the render worker.",
        )
    })?;
    let pid = child.id();
    let deadline = Instant::now() + Duration::from_secs(2);
    // Keep the launch lock until the worker has taken the runner lock, unless
    // this machine is slow to start it. The runner lock is the final arbiter.
    loop {
        if read_state(path)?.0.worker_pid == Some(pid) {
            return Ok(json!({"ok":true,"started":true,"worker_running":true,"pid":pid}));
        }
        if let Some(exit) = child.try_wait().map_err(io_failure)? {
            if !exit.success() {
                return Err(failure(
                    "queue_worker_start_failed",
                    "The render worker failed during startup.",
                ));
            }
            return Ok(json!({"ok":true,"started":true,"worker_running":false,"pid":pid}));
        }
        if Instant::now() >= deadline {
            return Ok(json!({"ok":true,"started":true,"starting":true,"pid":pid}));
        }
        thread::sleep(Duration::from_millis(30));
    }
}

mod resources {
    use serde_json::{Value, json};

    use super::{Kind, failure};

    const MIB: u64 = 1024 * 1024;
    const DEFAULT_RESERVE_MIB: u64 = 512;

    pub(super) fn check_memory(kind: Kind, duration_ms: u64) -> Result<(), Value> {
        let reserve_mib = match std::env::var("SCENECHIME_QUEUE_MEMORY_RESERVE_MIB") {
            Ok(raw) => raw.parse::<u64>().ok(),
            Err(std::env::VarError::NotPresent) => Some(DEFAULT_RESERVE_MIB),
            Err(std::env::VarError::NotUnicode(_)) => None,
        };
        let reserve = reserve_mib
            .and_then(|mib| mib.checked_mul(MIB))
            .ok_or_else(|| {
                failure(
                    "queue_invalid_memory_reserve",
                    "SCENECHIME_QUEUE_MEMORY_RESERVE_MIB must be a nonnegative MiB count.",
                )
            })?;
        require_memory(
            available_memory(),
            required_memory(kind, duration_ms, reserve),
        )
    }

    fn required_memory(kind: Kind, duration_ms: u64, reserve: u64) -> u64 {
        let working = match kind {
            // In addition to decoding buffers, allow for copies of an MP3
            // produced at 192 kbit/s during atomic writes and backup checks.
            Kind::Mix => (256 * MIB).saturating_add(duration_ms.saturating_mul(100)),
            Kind::RenderVideo => 1024 * MIB,
        };
        working.saturating_add(reserve)
    }

    fn require_memory(available: Option<u64>, required: u64) -> Result<(), Value> {
        match available {
            Some(available) if available < required => Err(json!({
                "code": "queue_memory_insufficient",
                "available_bytes": available,
                "required_bytes": required,
            })),
            _ => Ok(()),
        }
    }

    pub(super) fn video_space_budget(duration_ms: u64) -> u64 {
        // Lossless segments dominate disk use during two-pass encoding.
        const SEGMENT_BYTES_PER_MS: u64 = 5_200;
        const MP4_BYTES_PER_MS: u64 = 650;
        duration_ms
            .saturating_mul(SEGMENT_BYTES_PER_MS + 2 * MP4_BYTES_PER_MS)
            .saturating_add(64 * MIB)
    }

    #[cfg(target_os = "linux")]
    fn read(path: impl AsRef<std::path::Path>) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    #[cfg(target_os = "linux")]
    fn mem_available(contents: &str) -> Option<u64> {
        contents.lines().find_map(|line| {
            let mut fields = line.strip_prefix("MemAvailable:")?.split_whitespace();
            let kib: u64 = fields.next()?.parse().ok()?;
            (fields.next()? == "kB").then(|| kib.saturating_mul(1024))
        })
    }

    #[cfg(target_os = "linux")]
    fn cgroup_dirs(membership: &str, mountinfo: &str) -> Vec<std::path::PathBuf> {
        use std::path::{Component, Path, PathBuf};

        fn mount_path(field: &str) -> PathBuf {
            PathBuf::from(
                field
                    .replace("\\040", " ")
                    .replace("\\011", "\t")
                    .replace("\\012", "\n")
                    .replace("\\134", "\\"),
            )
        }

        let Some(member) = membership.lines().find_map(|line| line.strip_prefix("0::")) else {
            return Vec::new();
        };
        let member = Path::new(member);
        let mut dirs = Vec::new();
        for line in mountinfo.lines() {
            let Some((info, fs)) = line.split_once(" - ") else {
                continue;
            };
            if fs.split_whitespace().next() != Some("cgroup2") {
                continue;
            }
            let mut fields = info.split_whitespace().skip(3);
            let (Some(root), Some(point)) = (fields.next(), fields.next()) else {
                continue;
            };
            let root = mount_path(root);
            let point = mount_path(point);
            if !point.is_absolute() || !root.is_absolute() {
                continue;
            }
            let relative = if let Ok(relative) = member.strip_prefix(&root) {
                relative
            } else if member == Path::new("/") && point == Path::new("/sys/fs/cgroup") {
                // In a cgroup namespace the process can report its root as
                // "/" while mountinfo names the same visible subtree.
                Path::new("")
            } else {
                continue;
            };
            if relative
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
            {
                continue;
            }
            let leaf = point.join(relative);
            dirs.extend(
                leaf.ancestors()
                    .take_while(|parent| parent.starts_with(&point))
                    .map(Path::to_path_buf),
            );
        }
        dirs
    }

    #[cfg(target_os = "linux")]
    fn cgroup_headroom(limit: &str, used: &str) -> Option<u64> {
        let limit: u64 = limit.trim().parse().ok()?;
        let used: u64 = used.trim().parse().ok()?;
        Some(limit.saturating_sub(used))
    }

    #[cfg(target_os = "linux")]
    fn available_memory() -> Option<u64> {
        let host = read("/proc/meminfo").as_deref().and_then(mem_available);
        let cgroup = read("/proc/self/cgroup")
            .zip(read("/proc/self/mountinfo"))
            .into_iter()
            .flat_map(|(membership, mountinfo)| cgroup_dirs(&membership, &mountinfo))
            .filter_map(|dir| {
                cgroup_headroom(
                    &read(dir.join("memory.max"))?,
                    &read(dir.join("memory.current"))?,
                )
            })
            .min();
        host.into_iter().chain(cgroup).min()
    }

    #[cfg(windows)]
    fn available_memory() -> Option<u64> {
        #[repr(C)]
        #[derive(Default)]
        struct MemoryStatus {
            length: u32,
            load: u32,
            total_physical: u64,
            available_physical: u64,
            total_commit: u64,
            available_commit: u64,
            total_virtual: u64,
            available_virtual: u64,
            available_extended_virtual: u64,
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
        }

        let mut status = MemoryStatus {
            length: std::mem::size_of::<MemoryStatus>() as u32,
            ..Default::default()
        };
        // The API initializes a writable MEMORYSTATUSEX with its length set.
        if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
            return None;
        }
        Some(status.available_physical.min(status.available_commit))
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    fn available_memory() -> Option<u64> {
        None
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn admission_uses_estimated_job_memory_and_reserve() {
            let mix = required_memory(Kind::Mix, 509_200, 512 * MIB);
            let video = required_memory(Kind::RenderVideo, 509_200, 512 * MIB);
            assert!(video > mix);
            assert!(require_memory(None, video).is_ok());
            assert!(require_memory(Some(video), video).is_ok());
            assert_eq!(
                require_memory(Some(video - 1), video).unwrap_err()["code"],
                "queue_memory_insufficient"
            );
        }

        #[test]
        fn space_budget_accounts_for_segment_files() {
            assert!(video_space_budget(509_200) > 3_000_000_000);
            assert_eq!(video_space_budget(u64::MAX), u64::MAX);
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn checks_host_and_nested_cgroup_values() {
            use std::path::PathBuf;

            assert_eq!(
                mem_available("MemFree: 1 kB\nMemAvailable: 8192 kB\n"),
                Some(8 * MIB)
            );
            assert_eq!(cgroup_headroom("1000\n", "400\n"), Some(600));
            assert_eq!(cgroup_headroom("1000\n", "1001\n"), Some(0));
            assert_eq!(cgroup_headroom("max\n", "2000\n"), None);
            assert_eq!(
                cgroup_dirs(
                    "0::/slice/a/b\n",
                    "45 1 0:27 /slice /sys/fs/cgroup ro - cgroup2 cgroup rw\n"
                ),
                [
                    PathBuf::from("/sys/fs/cgroup/a/b"),
                    PathBuf::from("/sys/fs/cgroup/a"),
                    PathBuf::from("/sys/fs/cgroup"),
                ],
            );
        }
    }
}

#[cfg(unix)]
fn volume_id(dir: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(dir).ok().map(|metadata| metadata.dev())
}

#[cfg(windows)]
fn volume_id(dir: &Path) -> Option<u64> {
    use std::{
        ffi::c_void,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    };

    #[repr(C)]
    #[derive(Default)]
    struct FileInformation {
        attributes: u32,
        creation_time: [u32; 2],
        last_access_time: [u32; 2],
        last_write_time: [u32; 2],
        volume_serial: u32,
        size_high: u32,
        size_low: u32,
        number_of_links: u32,
        index_high: u32,
        index_low: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(handle: *mut c_void, info: *mut FileInformation) -> i32;
    }

    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let handle = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
        .ok()?;
    let mut info = FileInformation::default();
    // The directory handle remains open until the API fills the structure.
    if unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) } == 0 {
        return None;
    }
    Some(u64::from(info.volume_serial))
}

#[cfg(not(any(unix, windows)))]
fn volume_id(_: &Path) -> Option<u64> {
    None
}

fn existing_output_bytes<'a>(outputs: impl IntoIterator<Item = &'a Path>) -> Result<u64, Value> {
    outputs
        .into_iter()
        .try_fold(0u64, |total, path| match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => Ok(total.saturating_add(meta.len())),
            Ok(_) => Err(failure(
                "queue_output_conflict",
                "Render targets must be regular files.",
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(total),
            Err(error) => Err(io_failure(error)),
        })
}

fn video_budget_with_backup(
    duration_ms: u64,
    backup_bytes: u64,
    shared_volume: bool,
) -> (u64, u64) {
    let output_bytes = resources::video_space_budget(duration_ms)
        .saturating_add(if shared_volume { backup_bytes } else { 0 });
    (output_bytes, backup_bytes)
}

fn check_video_space(output: &Path, sidecars: &[PathBuf], duration_ms: u64) -> Result<(), Value> {
    let dir = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let targets = std::iter::once(output).chain(sidecars.iter().map(PathBuf::as_path));
    let backup_bytes = existing_output_bytes(targets)?;
    let backup_dir = match std::env::var_os("SCENECHIME_BACKUP_DIR") {
        Some(value) if backup_bytes > 0 => {
            let directory = fs::canonicalize(value)
                .ok()
                .filter(|p| p.is_dir())
                .ok_or_else(|| {
                    failure(
                        "backup_directory_invalid",
                        "Backup directory must already exist.",
                    )
                })?;
            Some(directory)
        }
        _ => None,
    };
    let backup_volume = backup_dir.as_deref().unwrap_or(dir);
    // If device identity is unavailable, combine requirements on the output
    // volume and also check the configured backup volume independently.
    let shared_volume = match (volume_id(dir), volume_id(backup_volume)) {
        (Some(output), Some(backup)) => output == backup,
        _ => true,
    };
    let (output_needed, backup_needed) =
        video_budget_with_backup(duration_ms, backup_bytes, shared_volume);
    if fs2::available_space(dir).map_err(io_failure)? < output_needed {
        return Err(failure(
            "queue_space_insufficient",
            "The video output directory has insufficient free space.",
        ));
    }
    if backup_dir.is_some()
        && fs2::available_space(backup_volume).map_err(io_failure)? < backup_needed
    {
        return Err(failure(
            "queue_backup_space_insufficient",
            "The video backup directory has insufficient free space.",
        ));
    }
    Ok(())
}

fn preflight(queue: &Path, kind: Kind, args: &[String]) -> Result<(), Value> {
    let mut preview_args = args.to_owned();
    preview_args.push("--dry-run".into());
    let preview = kind.execute(&preview_args)?;
    let duration_key = match kind {
        Kind::Mix => "duration_ms",
        Kind::RenderVideo => "audio_duration_ms",
    };
    let duration_ms = preview[duration_key].as_u64().ok_or_else(|| {
        failure(
            "queue_invalid_plan",
            "Render preview did not specify a duration.",
        )
    })?;
    resources::check_memory(kind, duration_ms)?;
    let collides = |target: &str| {
        let target = Path::new(target);
        target == queue
            || cfg!(windows)
                && target
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&queue.to_string_lossy())
    };
    match kind {
        Kind::Mix => {
            if preview["outputs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|output| output["file"].as_str())
                .any(collides)
            {
                return Err(failure(
                    "queue_output_conflict",
                    "A render output would replace the queue file.",
                ));
            }
        }
        Kind::RenderVideo => {
            let output = preview["output"].as_str().ok_or_else(|| {
                failure(
                    "queue_invalid_plan",
                    "Render preview did not specify a video output.",
                )
            })?;
            let sidecars =
                ["srt", "ass", "report.json"].map(|ext| Path::new(output).with_extension(ext));
            if collides(output)
                || sidecars
                    .iter()
                    .filter_map(|path| path.to_str())
                    .any(collides)
            {
                return Err(failure(
                    "queue_output_conflict",
                    "A render output would replace the queue file.",
                ));
            }
            check_video_space(Path::new(output), &sidecars, duration_ms)?;
        }
    }
    Ok(())
}

fn worker(path: &Path) -> Result<Value, Value> {
    let Some(_runner) = temp_guard(RUNNER_LOCK)? else {
        return Ok(json!({"ok":true,"worker_running":true,"started":false}));
    };
    update(path, true, |state| {
        state.worker_pid = Some(std::process::id());
        let mut recovered = Vec::new();
        for job in &mut state.jobs {
            if job.stage == Stage::Running {
                job.stage = Stage::Queued;
                job.outcome = None;
                recovered.push(job.id);
            }
        }
        for id in recovered {
            state.event(id, "recovered");
        }
        Ok(())
    })?;
    loop {
        let (state, _) = read_state(path)?;
        if !state.jobs.iter().any(|job| job.stage == Stage::Queued) {
            break;
        }
        match mix::acquire_render_lock() {
            Ok(guard) => drop(guard),
            Err(error) if safe_code(&error) == "render_busy" => {
                thread::sleep(RETRY_DELAY);
                continue;
            }
            Err(error) => return Err(error),
        }
        let selected = update(path, true, |state| {
            let Some(job) = state.jobs.iter_mut().find(|job| job.stage == Stage::Queued) else {
                return Ok(None);
            };
            job.stage = Stage::Running;
            job.attempts = job.attempts.saturating_add(1);
            let selected = (job.id, job.kind, job.args.clone());
            state.event(selected.0, "started");
            Ok(Some(selected))
        })?;
        let Some((id, kind, args)) = selected else {
            continue;
        };
        let result = kind.normalize(&args).and_then(|args| {
            preflight(path, kind, &args)?;
            kind.execute(&args)
        });
        let code = result
            .as_ref()
            .map(|_| "ok")
            .unwrap_or_else(|error| safe_code(error));
        update(path, true, |state| {
            let job = state
                .jobs
                .iter_mut()
                .find(|job| job.id == id && job.stage == Stage::Running)
                .ok_or_else(|| {
                    failure("queue_invalid", "Running job disappeared from the queue.")
                })?;
            let (stage, event) = match code {
                "ok" => (Stage::Done, "done"),
                "render_busy" => (Stage::Queued, "waiting"),
                _ => (Stage::Failed, "failed"),
            };
            job.stage = stage;
            job.outcome = Some(code.into());
            state.event(id, event);
            Ok(())
        })?;
        if code == "render_busy" {
            thread::sleep(RETRY_DELAY);
        }
    }
    update(path, true, |state| {
        state.worker_pid = None;
        Ok(())
    })?;
    Ok(json!({"ok":true,"worker_running":false}))
}

/// Executes queue commands from the common CLI and MCP dispatcher.
pub fn run(args: &[String]) -> Result<Value, Value> {
    let [action, file, rest @ ..] = args else {
        return Err(usage());
    };
    let path = local_target(Path::new(file))?;
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        return Err(failure(
            "queue_invalid_path",
            "Render queues must be JSON files.",
        ));
    }
    let (tail, dry_run) = match rest.split_last() {
        Some((flag, other)) if flag == "--dry-run" => (other, true),
        _ => (rest, false),
    };
    match (action.as_str(), tail) {
        ("add", [kind, render_args @ ..]) => add(
            &path,
            Kind::parse(kind).ok_or_else(usage)?,
            render_args,
            dry_run,
        ),
        ("cancel", [id]) => cancel(&path, id.parse().map_err(|_| usage())?, dry_run),
        ("run", []) => launch(&path, dry_run),
        ("list" | "status", []) if !dry_run => Ok(read_state(&path)?.0.overview()),
        ("worker", []) if !dry_run => worker(&path),
        _ => Err(usage()),
    }
}

#[cfg(test)]
mod backup_budget_tests {
    use super::*;

    #[test]
    fn budgets_existing_video_and_sidecars_on_the_correct_volume() {
        let directory = tempfile::tempdir().unwrap();
        let video = directory.path().join("episode.mp4");
        let srt = video.with_extension("srt");
        let ass = video.with_extension("ass");
        fs::write(&video, [0; 31]).unwrap();
        fs::write(&srt, [0; 19]).unwrap();
        let backup =
            existing_output_bytes([video.as_path(), srt.as_path(), ass.as_path()]).unwrap();
        assert_eq!(backup, 50);
        let fresh = resources::video_space_budget(500_000);
        assert_eq!(
            video_budget_with_backup(500_000, backup, true),
            (fresh + 50, 50)
        );
        assert_eq!(
            video_budget_with_backup(500_000, backup, false),
            (fresh, 50)
        );
    }
}
