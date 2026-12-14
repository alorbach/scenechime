//! Apply a replacement to a local project with a synchronized original backup.

use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::Serialize;
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    ProjectFormat,
    model::CueKind,
    probe,
    replacement::{ReplacementPlan, plan_replacement},
    timeline,
};

#[derive(Debug, Serialize)]
pub struct AppliedReplacement {
    pub episode_id: String,
    pub changed: bool,
    pub backup: Option<PathBuf>,
    pub replacement: ReplacementPlan,
}

/// Assign an existing local audio file to a song cue. Paths supplied on the
/// command line are relative to the process, assets to the project directory.
pub fn replace_song(
    project_path: &Path,
    song_id: &str,
    audio_path: &Path,
) -> Result<AppliedReplacement, Value> {
    let format = ProjectFormat::from_path(project_path).map_err(|error| json!(error))?;
    project_metadata(project_path)?;
    let project_path =
        fs::canonicalize(project_path).map_err(|error| failure("project_read_failed", error))?;
    let directory = project_path.parent().expect("regular file has a parent");
    let filename = project_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|_| directory.to_str().is_some())
        .ok_or_else(|| failure("project_path_encoding", "Project path must be UTF-8."))?;

    let audio_path =
        fs::canonicalize(audio_path).map_err(|error| failure("audio_file_invalid", error))?;
    let lock_path = directory.join(format!(".{filename}.scenechime.lock"));
    if audio_path == project_path || audio_path == lock_path {
        return Err(failure(
            "audio_file_invalid",
            "The audio path must refer to a separate file.",
        ));
    }
    let duration_ms = probe::duration_ms(&audio_path).map_err(|error| json!(error))?;

    // Keep an independent inode locked across every read and the rename.
    // Leave the lock file in place so waiting processes keep using that inode.
    let _lock = lock_project(&lock_path)?;
    let original_metadata = project_metadata(&project_path)?;
    let original =
        fs::read_to_string(&project_path).map_err(|error| failure("project_read_failed", error))?;
    let mut project = format.parse(&original).map_err(|error| json!(error))?;

    if project
        .cues
        .iter()
        .find(|cue| cue.id == song_id)
        .is_some_and(|song| {
            song.kind == CueKind::Song
                && !song.placeholder
                && song.duration_ms == duration_ms
                && song.asset.as_ref().is_some_and(|asset| {
                    fs::canonicalize(directory.join(asset)).is_ok_and(|path| path == audio_path)
                })
        })
    {
        let current = timeline::resolve(&project).map_err(|error| json!(error))?;
        let resolved = current.cues.iter().find(|cue| cue.id == song_id).unwrap();
        ensure_current(&project_path, &original_metadata, &original)?;
        return Ok(AppliedReplacement {
            episode_id: project.episode_id,
            changed: false,
            backup: None,
            replacement: ReplacementPlan {
                song_id: song_id.to_owned(),
                old_song_start_ms: resolved.start_ms,
                old_song_end_ms: resolved.end_ms,
                old_song_duration_ms: duration_ms,
                new_song_start_ms: resolved.start_ms,
                new_song_end_ms: resolved.end_ms,
                new_song_duration_ms: duration_ms,
                duration_delta_ms: 0,
                old_audio_duration_ms: current.audio_duration_ms,
                new_audio_duration_ms: current.audio_duration_ms,
                old_total_duration_ms: current.total_duration_ms,
                new_total_duration_ms: current.total_duration_ms,
                shifted: Vec::new(),
            },
        });
    }

    let replacement =
        plan_replacement(&project, song_id, duration_ms).map_err(|error| json!(error))?;
    let song_index = project
        .cues
        .iter()
        .position(|cue| cue.id == song_id)
        .unwrap();
    let asset = asset_reference(directory, &audio_path)?;
    let updated = update_source(format, &original, song_index, &asset, duration_ms)?;
    let song = &mut project.cues[song_index];
    song.asset = Some(asset);
    song.duration_ms = duration_ms;
    song.placeholder = false;
    song.word_marks_ms.clear();
    let updated_project = format
        .parse(&updated)
        .map_err(|error| failure("project_serialization_failed", error.message))?;
    if json!(updated_project) != json!(project) {
        return Err(failure(
            "project_serialization_failed",
            "Rewriting this project would change other values.",
        ));
    }
    timeline::resolve(&updated_project).map_err(|error| json!(error))?;

    #[cfg(windows)]
    if original_metadata.permissions().readonly() {
        return Err(failure(
            "project_write_failed",
            "Project file is read-only.",
        ));
    }
    let mut staged =
        NamedTempFile::new_in(directory).map_err(|error| failure("project_write_failed", error))?;
    staged
        .write_all(updated.as_bytes())
        .and_then(|()| {
            staged
                .as_file()
                .set_permissions(original_metadata.permissions())
        })
        .and_then(|()| staged.as_file().sync_all())
        .map_err(|error| failure("project_write_failed", error))?;

    ensure_current(&project_path, &original_metadata, &original)?;
    let backup = write_backup(directory, filename, original.as_bytes())?;
    let commit = (|| {
        #[cfg(unix)]
        sync_directory(directory).map_err(|error| failure("backup_sync_failed", error))?;
        ensure_current(&project_path, &original_metadata, &original)?;
        staged
            .persist(&project_path)
            .map_err(|error| failure("project_write_failed", error.error))?;
        Ok::<(), Value>(())
    })();
    if let Err(mut error) = commit {
        if let Err(cleanup) = fs::remove_file(&backup) {
            error["backup"] = json!(backup);
            error["backup_cleanup_error"] = json!(cleanup.to_string());
        }
        return Err(error);
    }
    #[cfg(unix)]
    sync_directory(directory).map_err(|error| {
        json!({
            "code": "project_sync_failed",
            "message": error.to_string(),
            "committed": true,
            "backup": backup,
        })
    })?;

    Ok(AppliedReplacement {
        episode_id: project.episode_id,
        changed: true,
        backup: Some(backup),
        replacement,
    })
}

fn failure(code: &'static str, message: impl ToString) -> Value {
    json!({"code": code, "message": message.to_string()})
}

fn project_metadata(path: &Path) -> Result<Metadata, Value> {
    let metadata =
        fs::symlink_metadata(path).map_err(|error| failure("project_read_failed", error))?;
    if !metadata.is_file() {
        return Err(failure(
            "project_file_invalid",
            "Project must be a regular file. A symbolic link cannot be used as the project file.",
        ));
    }
    Ok(metadata)
}

fn lock_project(path: &Path) -> Result<File, Value> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(failure(
                "project_lock_failed",
                "The lock path must be a regular file.",
            ));
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            return Err(failure("project_lock_failed", error));
        }
        _ => {}
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|error| failure("project_lock_failed", error))?;
    fs2::FileExt::lock_exclusive(&lock).map_err(|error| failure("project_lock_failed", error))?;
    Ok(lock)
}

fn ensure_current(path: &Path, metadata: &Metadata, original: &str) -> Result<(), Value> {
    let current = project_metadata(path)?;
    let bytes = fs::read(path).map_err(|error| failure("project_read_failed", error))?;
    if bytes != original.as_bytes()
        || current.permissions() != metadata.permissions()
        || current.modified().ok() != metadata.modified().ok()
    {
        return Err(failure(
            "project_changed",
            "Project changed during replacement. Run the command again with the current project.",
        ));
    }
    Ok(())
}

fn asset_reference(directory: &Path, audio: &Path) -> Result<String, Value> {
    let reference = audio.strip_prefix(directory).unwrap_or(audio);
    let reference_text = reference
        .to_str()
        .ok_or_else(|| failure("asset_path_encoding", "Audio asset path must be UTF-8."))?;
    #[cfg(windows)]
    if reference.is_relative() {
        return Ok(reference_text.replace('\\', "/"));
    }
    Ok(reference_text.to_owned())
}

fn update_source(
    format: ProjectFormat,
    original: &str,
    index: usize,
    asset: &str,
    duration_ms: u64,
) -> Result<String, Value> {
    let updated = match format {
        ProjectFormat::Json => {
            let mut document: Value = serde_json::from_str(original)
                .map_err(|error| failure("project_parse_failed", error))?;
            let song = &mut document["cues"][index];
            song["asset"] = json!(asset);
            song["duration_ms"] = json!(duration_ms);
            song["placeholder"] = Value::Bool(false);
            song.as_object_mut().unwrap().remove("word_marks_ms");
            serde_json::to_string_pretty(&document)
                .map(|text| text + "\n")
                .map_err(|error| error.to_string())
        }
        ProjectFormat::Yaml => {
            use serde_yaml_ng::Value as Yaml;
            let mut document: Yaml = serde_yaml_ng::from_str(original)
                .map_err(|error| failure("project_parse_failed", error))?;
            let song = document
                .get_mut("cues")
                .and_then(|cues| cues.get_mut(index))
                .filter(|song| song.is_mapping())
                .ok_or_else(|| {
                    failure(
                        "project_serialization_failed",
                        "Cannot rewrite the song mapping.",
                    )
                })?;
            song["asset"] = Yaml::String(asset.to_owned());
            song["duration_ms"] = Yaml::Number(duration_ms.into());
            song["placeholder"] = Yaml::Bool(false);
            song.as_mapping_mut().unwrap().remove("word_marks_ms");
            serde_yaml_ng::to_string(&document).map_err(|error| error.to_string())
        }
    };
    updated.map_err(|error| failure("project_serialization_failed", error))
}

fn write_backup(directory: &Path, filename: &str, original: &[u8]) -> Result<PathBuf, Value> {
    let timestamp = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(|error| failure("backup_timestamp_failed", error))?
        .replace(':', "-");
    let mut staged =
        NamedTempFile::new_in(directory).map_err(|error| failure("backup_create_failed", error))?;
    staged
        .write_all(original)
        .and_then(|()| staged.as_file().sync_all())
        .map_err(|error| failure("backup_write_failed", error))?;
    for sequence in 0..=u32::MAX {
        let path = directory.join(format!("{filename}.{timestamp}.{sequence}.bak"));
        match staged.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                staged = error.file;
            }
            Err(error) => return Err(failure("backup_create_failed", error.error)),
        }
    }
    Err(failure(
        "backup_create_failed",
        "No available backup filename.",
    ))
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}
