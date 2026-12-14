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

fn preflight(queue: &Path, kind: Kind, args: &[String]) -> Result<(), Value> {
    let mut preview_args = args.to_owned();
    preview_args.push("--dry-run".into());
    let preview = kind.execute(&preview_args)?;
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
            let duration = preview["audio_duration_ms"].as_u64().unwrap_or_default();
            // The profile targets about 590 kB/s. Budget two copies plus
            // working overhead on the output filesystem before starting.
            let needed = duration
                .saturating_mul(1500)
                .saturating_add(8 * 1024 * 1024);
            let dir = Path::new(output)
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            if fs2::available_space(dir).map_err(io_failure)? < needed {
                return Err(failure(
                    "queue_space_insufficient",
                    "The video output directory has insufficient free space.",
                ));
            }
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
