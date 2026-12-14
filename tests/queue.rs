use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

fn queue(dir: &Path, args: &[&str]) -> Value {
    queue_with_temp(dir, args, "worker-tmp")
}

fn queue_with_temp(dir: &Path, args: &[&str], temp_name: &str) -> Value {
    let output = tempfile::NamedTempFile::new().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_scenechime"));
    command
        .current_dir(dir)
        .arg("queue")
        .args(args)
        .stdout(Stdio::from(output.reopen().unwrap()))
        .stderr(Stdio::null());
    let temp = dir.join(temp_name);
    if temp.is_dir() {
        command
            .env("TMP", &temp)
            .env("TEMP", &temp)
            .env("TMPDIR", &temp);
    }
    let locks = dir.join("worker-locks");
    if locks.is_dir() {
        command.env("SCENECHIME_LOCK_DIR", &locks);
    }
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("queue command timed out: {args:?}");
        }
        thread::sleep(Duration::from_millis(25));
    };
    let bytes = fs::read(output.path()).unwrap();
    let value: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&bytes)));
    assert_eq!(status.success(), value["ok"] == true, "{value}");
    value
}

fn fixture(dir: &Path) {
    fs::write(dir.join("show.json"), serde_json::to_vec(&json!({
        "schema_version":1,
        "episode_id":"queue-show",
        "cues":[{"kind":"pause","id":"pause","start":{"type":"absolute","at_ms":0},"duration_ms":1300}]
    })).unwrap()).unwrap();
}

#[test]
fn preview_add_deduplicate_and_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let here = dir.path();
    fixture(here);
    let add = ["add", "queue.json", "mix", "show.json"];
    let result = queue(
        here,
        &["add", "queue.json", "mix", "show.json", "--dry-run"],
    );
    assert_eq!(result["job"]["id"], 1);
    assert_eq!(fs::read_dir(here).unwrap().count(), 1);
    assert_eq!(
        queue(here, &["add", "queue.json", "probe", "show.json"])["error"]["code"],
        "invalid_arguments"
    );
    assert_eq!(queue(here, &add)["changed"], true);
    assert_eq!(queue(here, &add)["changed"], false);
    assert_eq!(
        queue(here, &["status", "queue.json"])["counts"]["queued"],
        1
    );
    assert_eq!(
        queue(here, &["cancel", "queue.json", "1", "--dry-run"])["changed"],
        true
    );
    assert_eq!(
        queue(here, &["status", "queue.json"])["counts"]["queued"],
        1
    );
    assert_eq!(queue(here, &["cancel", "queue.json", "1"])["changed"], true);
    assert_eq!(
        queue(here, &["cancel", "queue.json", "1"])["changed"],
        false
    );
    assert_eq!(
        queue(here, &["list", "queue.json"])["counts"]["cancelled"],
        1
    );
    assert_eq!(queue(here, &["run", "queue.json"])["started"], false);
}

#[test]
#[ignore = "requires FFmpeg with libmp3lame"]
fn worker_recovers_job_and_rejects_competing_run() {
    let dir = tempfile::tempdir().unwrap();
    let here = dir.path();
    fixture(here);
    queue(
        here,
        &[
            "add",
            "queue.json",
            "mix",
            "show.json",
            "--variant",
            "ohne-musik",
        ],
    );

    // Model an interrupted worker with a durable running job.
    let state_path = here.join("queue.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    state["jobs"][0]["stage"] = json!("running");
    state["jobs"][0]["attempts"] = json!(1);
    fs::write(state_path, serde_json::to_vec(&state).unwrap()).unwrap();

    fs::create_dir(here.join("worker-tmp")).unwrap();
    fs::create_dir(here.join("competing-tmp")).unwrap();
    let locks = here.join("worker-locks");
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(&locks).unwrap();
    }
    #[cfg(not(unix))]
    fs::create_dir(&locks).unwrap();
    let render_guard = fs::File::create(locks.join(".scenechime-render.scenechime.lock")).unwrap();
    fs2::FileExt::lock_exclusive(&render_guard).unwrap();
    assert_eq!(queue(here, &["run", "queue.json"])["started"], true);
    let duplicate = queue_with_temp(here, &["run", "queue.json"], "competing-tmp");
    assert_eq!(duplicate["started"], false);
    assert_eq!(duplicate["worker_running"], true);
    drop(render_guard);

    let timeout = Instant::now() + Duration::from_secs(90);
    loop {
        let status = queue(here, &["status", "queue.json"]);
        if status["counts"]["done"] == 1 {
            assert_eq!(status["jobs"][0]["attempts"], 2);
            break;
        }
        assert_eq!(status["counts"]["failed"], 0, "{status}");
        assert!(Instant::now() < timeout, "{status}");
        thread::sleep(Duration::from_millis(100));
    }
    assert!(here.join("queue-show-ohne-musik.mp3").is_file());
    assert!(here.join("queue-show-mix-report.json").is_file());
}
