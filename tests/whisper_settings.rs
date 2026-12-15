#![cfg(unix)]

use std::{fs, process::Command};

// Exercise the embedded Python code with a fake model. No model or packages are
// downloaded, and an incompatible set of keyword arguments fails immediately.
#[test]
fn whisper_uses_stable_settings_for_normal_and_padded_passes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for name in [
        "model.bin",
        "config.json",
        "tokenizer.json",
        "vocabulary.txt",
    ] {
        fs::write(root.join(name), []).unwrap();
    }
    fs::write(root.join("line.wav"), b"abc").unwrap();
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
import importlib.metadata
import json
import struct
import sys
import types
from pathlib import Path

root = Path(sys.argv[2])
retry = sys.argv[3] == "true"
job = {"model": str(root), "device": "cpu",
       "audio": {"line": str(root / "line.wav"), "mix": str(root / "line.wav")},
       "cast_prompt": "Ada", "retry": retry, "mix_input_key": "mix",
       "include_environment": sys.argv[4] == "true"}
sys.stdin = io.StringIO(json.dumps(job))

def version(name):
    packages = {"faster-whisper": "1.2.1", "ctranslate2": "4.6.1", "av": "16.0.1"}
    if name not in packages:
        raise importlib.metadata.PackageNotFoundError(name)
    return packages[name]

importlib.metadata.version = version

decoded = [1.0] * 16000
decode_calls = []

def decode_audio(media, sampling_rate):
    assert media.tell() == 0
    assert media.read() == b"abc"
    assert sampling_rate == 16000
    decode_calls.append(media.name)
    return decoded

def ascontiguousarray(samples, dtype):
    assert samples is decoded
    assert dtype == "<f4"
    return struct.pack("<16000f", *samples)

class Model:
    def __init__(self, path, **options):
        assert path == str(root)
        assert options == {"device": "cpu", "compute_type": "int8", "cpu_threads": 4,
                           "num_workers": 1, "local_files_only": True}, options
        self.model = types.SimpleNamespace(compute_type="int8_float32")
    def transcribe(self, source, **options):
        assert options == {"language": "de", "beam_size": 5, "temperature": 0.0,
                           "word_timestamps": True, "condition_on_previous_text": False,
                           "initial_prompt": "Ada", "vad_filter": False}, options
        if retry:
            assert source == [0] * 8000 + decoded + [0] * 8000
        else:
            assert source is decoded
        word = types.SimpleNamespace(word="Hallo", start=0.6 if retry else 0.1,
                                     end=0.9 if retry else 0.4)
        return [types.SimpleNamespace(text="Hallo", words=[word])], None

whisper = types.ModuleType("faster_whisper")
whisper.WhisperModel = Model
audio = types.ModuleType("faster_whisper.audio")
audio.decode_audio = decode_audio
numpy = types.ModuleType("numpy")
numpy.pad = lambda samples, padding: [0] * padding[0] + samples + [0] * padding[1]
numpy.ascontiguousarray = ascontiguousarray
sys.modules.update({"faster_whisper": whisper, "faster_whisper.audio": audio, "numpy": numpy})
exec(sys.argv[1])
assert len(decode_calls) == 2, decode_calls
"#;
    for (retry, include_environment) in [("false", "true"), ("false", "false"), ("true", "false")] {
        let output = Command::new("python3")
            .args(["-I", "-B", "-c", harness, python])
            .arg(root)
            .arg(retry)
            .arg(include_environment)
            .output()
            .expect("python3 is required for this integration test");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let value = if include_environment == "true" {
            let environment = &result["whisper_environment"];
            assert!(environment["python"].as_str().unwrap().starts_with("3."));
            assert_eq!(environment["packages"]["faster-whisper"], "1.2.1");
            assert_eq!(environment["packages"]["ctranslate2"], "4.6.1");
            assert_eq!(environment["packages"]["av"], "16.0.1");
            assert!(environment["packages"]["numpy"].is_null());
            assert_eq!(environment["settings"]["cpu_threads"], 4);
            assert_eq!(environment["settings"]["num_workers"], 1);
            assert_eq!(
                environment["settings"]["compute_type_actual"],
                "int8_float32"
            );
            assert_eq!(environment["settings"]["retry_padding_ms_per_side"], 500);
            assert_eq!(
                environment["model_sha256"]["model.bin"],
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
            );
            assert_eq!(
                environment["model_sha256"]["vocabulary.txt"],
                environment["model_sha256"]["model.bin"]
            );
            assert_eq!(
                environment["audio_sha256"],
                serde_json::json!({"line":
                    "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"})
            );
            assert_eq!(
                environment["decoded_pcm_sha256"],
                serde_json::json!({"line":
                    "41a634582c6dbdc06a1ae77067ea1a5a07b592f34553cc428e3e85f72509a32e"})
            );
            assert_eq!(
                environment["cast_prompt_sha256"].as_str().unwrap().len(),
                64
            );
            let serialized = environment.to_string();
            assert!(!serialized.contains(root.to_str().unwrap()));
            assert!(!serialized.contains("Ada"));
            &result["lines"]
        } else {
            assert!(result.get("whisper_environment").is_none());
            &result
        };
        assert_eq!(value["line"]["text"], "Hallo");
        assert!((value["line"]["words"][0]["start"].as_f64().unwrap() - 0.1).abs() < 1e-8);
        assert!((value["line"]["words"][0]["end"].as_f64().unwrap() - 0.4).abs() < 1e-8);
    }
}
