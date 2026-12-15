#![cfg(unix)]

use std::{fs, process::Command};

// Exercise the embedded Python code with a fake model. No model or packages are
// downloaded, and an incompatible set of keyword arguments fails immediately.
#[test]
fn whisper_uses_stable_settings_for_normal_and_padded_passes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for name in ["model.bin", "config.json", "tokenizer.json", "line.wav"] {
        fs::write(root.join(name), []).unwrap();
    }
    let rust_source = include_str!("../src/qa.rs");
    let python = rust_source
        .split_once("const WHISPER: &str = r#\"")
        .expect("embedded script")
        .1
        .split_once("\"#;")
        .expect("end of script")
        .0;
    let harness = r#"
import io
import json
import sys
import types
from pathlib import Path

root = Path(sys.argv[2])
retry = sys.argv[3] == "true"
job = {"model": str(root), "device": "cpu",
       "audio": {"line": str(root / "line.wav")}, "cast_prompt": "Ada", "retry": retry}
sys.stdin = io.StringIO(json.dumps(job))

class Model:
    def __init__(self, path, **options):
        assert path == str(root)
        assert options == {"device": "cpu", "compute_type": "int8", "cpu_threads": 4,
                           "num_workers": 1, "local_files_only": True}, options
    def transcribe(self, source, **options):
        assert options == {"language": "de", "beam_size": 5, "temperature": 0.0,
                           "word_timestamps": True, "condition_on_previous_text": False,
                           "initial_prompt": "Ada", "vad_filter": False}, options
        if retry:
            assert source == [0] * 8000 + [1] * 16000 + [0] * 8000
        else:
            assert source.read() == b""
        word = types.SimpleNamespace(word="Hallo", start=0.6 if retry else 0.1,
                                     end=0.9 if retry else 0.4)
        return [types.SimpleNamespace(text="Hallo", words=[word])], None

whisper = types.ModuleType("faster_whisper")
whisper.WhisperModel = Model
audio = types.ModuleType("faster_whisper.audio")
audio.decode_audio = lambda f, sampling_rate: [1] * sampling_rate
numpy = types.ModuleType("numpy")
numpy.pad = lambda samples, padding: [0] * padding[0] + samples + [0] * padding[1]
sys.modules.update({"faster_whisper": whisper, "faster_whisper.audio": audio, "numpy": numpy})
exec(sys.argv[1])
"#;
    for retry in ["false", "true"] {
        let output = Command::new("python3")
            .args(["-I", "-B", "-c", harness, python])
            .arg(root)
            .arg(retry)
            .output()
            .expect("python3 is required for this integration test");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["line"]["text"], "Hallo");
        assert!((value["line"]["words"][0]["start"].as_f64().unwrap() - 0.1).abs() < 1e-8);
        assert!((value["line"]["words"][0]["end"].as_f64().unwrap() - 0.4).abs() < 1e-8);
    }
}
