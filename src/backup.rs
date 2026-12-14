//! Safe, local writes and recoverable backups for generated files.
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

fn failure(code: &'static str, message: impl ToString) -> Value {
    json!({"code": code, "message": message.to_string()})
}

fn target_path(path: &Path) -> Result<PathBuf, Value> {
    let name = path
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or_else(|| failure("path_invalid", "A UTF-8 filename is required."))?;
    let lower = name.to_ascii_lowercase();
    if lower == ".env"
        || lower.starts_with(".env.")
        || lower.contains("credential")
        || lower.contains("secret")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower == "id_rsa"
        || lower == "id_ed25519"
    {
        return Err(failure(
            "secret_refused",
            "Refusing a potentially sensitive filename.",
        ));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = fs::canonicalize(parent).map_err(|e| failure("path_invalid", e))?;
    Ok(parent.join(name))
}

fn secret_key(key: &str) -> bool {
    let key = key.trim().trim_matches(['"', '\'']);
    let key = key.to_ascii_lowercase().replace(['-', '_'], "");
    [
        "apikey",
        "accesstoken",
        "refreshtoken",
        "authtoken",
        "apitoken",
        "bearertoken",
        "token",
        "clientsecret",
        "secretkey",
        "secretaccesskey",
        "password",
        "passwd",
        "privatekey",
        "authorization",
        "credential",
        "credentials",
    ]
    .iter()
    .any(|name| key == *name || key.ends_with(*name))
}

fn json_has_secret(value: &Value) -> bool {
    match value {
        Value::Object(object) => object
            .iter()
            .any(|(key, value)| secret_key(key) || json_has_secret(value)),
        Value::Array(values) => values.iter().any(json_has_secret),
        _ => false,
    }
}

fn check_content(bytes: &[u8]) -> Result<(), Value> {
    // Binary media is not treated as text. Unknown binary secrets are not detectable.
    if bytes.iter().take(8192).any(|&byte| byte == 0) {
        return Ok(());
    }
    let Ok(content) = std::str::from_utf8(bytes) else {
        return Ok(());
    };
    // Refuse oversized UTF-8 rather than silently bypassing the text guard.
    if bytes.len() > 8 * 1024 * 1024 {
        return Err(failure(
            "secret_scan_limit",
            "Text content exceeds the secret guard size limit.",
        ));
    }
    let lower = content.to_ascii_lowercase();
    let pem = lower.contains("-----begin private key-----")
        || lower.contains("-----begin rsa private key-----")
        || lower.contains("-----begin openssh private key-----");
    let json_secret = serde_json::from_str::<Value>(content)
        .ok()
        .is_some_and(|value| json_has_secret(&value));
    let line_secret = content.lines().any(|line| {
        let line = line.trim();
        if line.starts_with('#') {
            return false;
        }
        let line = line
            .strip_prefix("export ")
            .or_else(|| line.strip_prefix("EXPORT "))
            .unwrap_or(line)
            .trim_start();
        line.split_once('=')
            .or_else(|| line.split_once(':'))
            .is_some_and(|(key, _)| secret_key(key))
    });
    if pem || json_secret || line_secret {
        return Err(failure(
            "secret_refused",
            "Refusing potentially sensitive content.",
        ));
    }
    Ok(())
}

fn existing(path: &Path) -> Result<Option<(Vec<u8>, fs::Metadata)>, Value> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {
            let bytes = fs::read(path).map_err(|e| failure("read_failed", e))?;
            check_content(&bytes)?;
            Ok(Some((bytes, meta)))
        }
        Ok(_) => Err(failure(
            "file_invalid",
            "Target must be a regular file, not a symbolic link.",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(failure("read_failed", e)),
    }
}

fn backup_location(target: &Path) -> Result<(PathBuf, String), Value> {
    let name = target.file_name().unwrap().to_string_lossy();
    if let Some(dir) = std::env::var_os("SCENECHIME_BACKUP_DIR") {
        let dir = fs::canonicalize(dir).map_err(|e| failure("backup_directory_invalid", e))?;
        if !dir.is_dir() {
            return Err(failure(
                "backup_directory_invalid",
                "Backup directory must already exist.",
            ));
        }
        // Include the complete target path so equally named files do not share backups.
        let mut hash = 0xcbf29ce484222325u64;
        for byte in target.to_string_lossy().as_bytes() {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
        }
        Ok((dir, format!("{name}.{hash:016x}.")))
    } else {
        Ok((target.parent().unwrap().to_path_buf(), format!("{name}.")))
    }
}

pub(crate) fn lock(path: &Path) -> Result<File, Value> {
    let path = target_path(path)?;
    let filename = path.file_name().unwrap().to_string_lossy();
    let lock_path = path.with_file_name(format!(".{filename}.scenechime.lock"));
    match fs::symlink_metadata(&lock_path) {
        Ok(m) if !m.is_file() => {
            return Err(failure(
                "project_lock_failed",
                "The lock path must be a regular file.",
            ));
        }
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            return Err(failure("project_lock_failed", e));
        }
        _ => {}
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .map_err(|e| failure("project_lock_failed", e))?;
    fs2::FileExt::lock_exclusive(&file).map_err(|e| failure("project_lock_failed", e))?;
    Ok(file)
}

fn save_backup(target: &Path, bytes: &[u8]) -> Result<PathBuf, Value> {
    let (directory, prefix) = backup_location(target)?;
    let timestamp = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(|e| failure("backup_timestamp_failed", e))?
        .replace(':', "-");
    let mut staged =
        NamedTempFile::new_in(&directory).map_err(|e| failure("backup_create_failed", e))?;
    staged
        .write_all(bytes)
        .and_then(|()| staged.as_file().sync_all())
        .map_err(|e| failure("backup_write_failed", e))?;
    for sequence in 0..=u32::MAX {
        let path = directory.join(format!("{prefix}{timestamp}.{sequence}.bak"));
        match staged.persist_noclobber(&path) {
            Ok(_) => {
                #[cfg(unix)]
                File::open(&directory)
                    .and_then(|f| f.sync_all())
                    .map_err(|e| failure("backup_sync_failed", e))?;
                return Ok(path);
            }
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => staged = e.file,
            Err(e) => return Err(failure("backup_create_failed", e.error)),
        }
    }
    Err(failure(
        "backup_create_failed",
        "No available backup filename.",
    ))
}

/// Writes generated content atomically, retaining any previous content as a backup.
pub fn write(path: &Path, bytes: &[u8], dry_run: bool) -> Result<Value, Value> {
    let path = target_path(path)?;
    check_content(bytes)?;
    if dry_run {
        return write_inner(&path, bytes, true, None, false);
    }
    let _guard = lock(&path)?;
    write_inner(&path, bytes, false, None, false)
}

/// Create a file, or succeed unchanged when its existing bytes match.
pub fn create_or_same(path: &Path, bytes: &[u8], dry_run: bool) -> Result<Value, Value> {
    let path = target_path(path)?;
    check_content(bytes)?;
    if dry_run {
        return write_inner(&path, bytes, true, None, true);
    }
    let _guard = lock(&path)?;
    write_inner(&path, bytes, false, None, true)
}

fn mp4_metadata(path: &Path) -> Result<fs::Metadata, Value> {
    let meta = fs::symlink_metadata(path).map_err(|e| failure("read_failed", e))?;
    if !meta.is_file() {
        return Err(failure("file_invalid", "MP4 must be a regular file."));
    }
    let mut header = [0u8; 8];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .map_err(|e| failure("read_failed", e))?;
    if &header[4..8] != b"ftyp" || u32::from_be_bytes(header[..4].try_into().unwrap()) < 8 {
        return Err(failure(
            "file_invalid",
            "Expected an MP4 file with an ftyp header.",
        ));
    }
    Ok(meta)
}

fn equal_files(left: &Path, right: &Path) -> Result<bool, Value> {
    let mut left = File::open(left).map_err(|e| failure("read_failed", e))?;
    let mut right = File::open(right).map_err(|e| failure("read_failed", e))?;
    if left
        .metadata()
        .map_err(|e| failure("read_failed", e))?
        .len()
        != right
            .metadata()
            .map_err(|e| failure("read_failed", e))?
            .len()
    {
        return Ok(false);
    }
    let mut a = [0u8; 65536];
    let mut b = [0u8; 65536];
    loop {
        let n = left.read(&mut a).map_err(|e| failure("read_failed", e))?;
        if n == 0 {
            return Ok(true);
        }
        right
            .read_exact(&mut b[..n])
            .map_err(|e| failure("read_failed", e))?;
        if a[..n] != b[..n] {
            return Ok(false);
        }
    }
}

fn backup_file(target: &Path) -> Result<PathBuf, Value> {
    let (directory, prefix) = backup_location(target)?;
    let timestamp = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(|e| failure("backup_timestamp_failed", e))?
        .replace(':', "-");
    let mut staged =
        NamedTempFile::new_in(&directory).map_err(|e| failure("backup_create_failed", e))?;
    let mut source = File::open(target).map_err(|e| failure("backup_read_failed", e))?;
    io::copy(&mut source, staged.as_file_mut())
        .and_then(|_| staged.as_file().sync_all())
        .map_err(|e| failure("backup_write_failed", e))?;
    for sequence in 0..=u32::MAX {
        let path = directory.join(format!("{prefix}{timestamp}.{sequence}.bak"));
        match staged.persist_noclobber(&path) {
            Ok(_) => {
                #[cfg(unix)]
                File::open(&directory)
                    .and_then(|f| f.sync_all())
                    .map_err(|e| failure("backup_sync_failed", e))?;
                return Ok(path);
            }
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => staged = e.file,
            Err(e) => return Err(failure("backup_create_failed", e.error)),
        }
    }
    Err(failure(
        "backup_create_failed",
        "No available backup filename.",
    ))
}

/// Copy a prepared MP4 into place with bounded memory and a streamed backup.
pub fn write_from_file(path: &Path, prepared: &Path) -> Result<Value, Value> {
    let path = target_path(path)?;
    if !path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
    {
        return Err(failure(
            "file_invalid",
            "Streaming writes require an .mp4 target.",
        ));
    }
    let source_meta = mp4_metadata(prepared)?;
    let _guard = lock(&path)?;
    let old = match fs::symlink_metadata(&path) {
        Ok(_) => Some(mp4_metadata(&path)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(failure("read_failed", e)),
    };
    if old.is_some() && equal_files(&path, prepared)? {
        return Ok(json!({"target":path,"changed":false,"dry_run":false,"backup":null}));
    }
    #[cfg(windows)]
    if old
        .as_ref()
        .is_some_and(|meta| meta.permissions().readonly())
    {
        return Err(failure("write_failed", "Target is read-only."));
    }
    let mut staged =
        NamedTempFile::new_in(path.parent().unwrap()).map_err(|e| failure("write_failed", e))?;
    let mut source = File::open(prepared).map_err(|e| failure("read_failed", e))?;
    io::copy(&mut source, staged.as_file_mut()).map_err(|e| failure("write_failed", e))?;
    if let Some(meta) = &old {
        staged
            .as_file()
            .set_permissions(meta.permissions())
            .map_err(|e| failure("write_failed", e))?;
    }
    staged
        .as_file()
        .sync_all()
        .map_err(|e| failure("write_failed", e))?;
    let now = mp4_metadata(prepared)?;
    if source_meta.len() != now.len()
        || source_meta.modified().ok() != now.modified().ok()
        || !equal_files(prepared, staged.path())?
    {
        return Err(failure(
            "source_changed",
            "Prepared MP4 changed during copying.",
        ));
    }
    let backup = if old.is_some() {
        Some(backup_file(&path)?)
    } else {
        None
    };
    if let (Some(meta), Some(saved)) = (&old, &backup) {
        let current = mp4_metadata(&path)?;
        if meta.len() != current.len()
            || meta.modified().ok() != current.modified().ok()
            || meta.permissions() != current.permissions()
            || !equal_files(&path, saved)?
        {
            return Err(
                json!({"code":"project_changed","message":"Target changed during copying.","backup":backup}),
            );
        }
    }
    let result = if old.is_some() {
        staged.persist(&path)
    } else {
        staged.persist_noclobber(&path)
    };
    result.map_err(
        |e| json!({"code":"write_failed","message":e.error.to_string(),"backup":backup}),
    )?;
    #[cfg(unix)]
    File::open(path.parent().unwrap()).and_then(|f| f.sync_all()).map_err(|e| json!({"code":"write_sync_failed","message":e.to_string(),"committed":true,"backup":backup}))?;
    Ok(json!({"target":path,"changed":true,"dry_run":false,"backup":backup}))
}

/// Writes only when the target still matches the caller's original bytes.
pub fn write_if_current(
    path: &Path,
    original: &[u8],
    bytes: &[u8],
    dry_run: bool,
) -> Result<Value, Value> {
    let path = target_path(path)?;
    check_content(bytes)?;
    if dry_run {
        return write_inner(&path, bytes, true, Some(original), false);
    }
    let _guard = lock(&path)?;
    write_inner(&path, bytes, false, Some(original), false)
}

/// Caller holds `lock`; expected bytes prevent overwriting a concurrently changed project.
pub(crate) fn write_locked(path: &Path, bytes: &[u8], expected: &[u8]) -> Result<Value, Value> {
    let path = target_path(path)?;
    check_content(bytes)?;
    write_inner(&path, bytes, false, Some(expected), false)
}

fn write_inner(
    path: &Path,
    bytes: &[u8],
    dry_run: bool,
    expected: Option<&[u8]>,
    create_only: bool,
) -> Result<Value, Value> {
    let old = existing(path)?;
    if create_only && old.as_ref().is_some_and(|(data, _)| data != bytes) {
        return Err(failure(
            "target_exists",
            "Target already exists with different content.",
        ));
    }
    if let Some(expected) = expected {
        if old.as_ref().map(|(data, _)| data.as_slice()) != Some(expected) {
            return Err(failure(
                "project_changed",
                "File changed during the operation.",
            ));
        }
    }
    let changed = old.as_ref().map(|(data, _)| data.as_slice()) != Some(bytes);
    if !changed || dry_run {
        return Ok(json!({"target":path,"changed":changed,"dry_run":dry_run,"backup":null}));
    }
    #[cfg(windows)]
    if old
        .as_ref()
        .is_some_and(|(_, meta)| meta.permissions().readonly())
    {
        return Err(failure("write_failed", "Target is read-only."));
    }
    let mut staged =
        NamedTempFile::new_in(path.parent().unwrap()).map_err(|e| failure("write_failed", e))?;
    staged
        .write_all(bytes)
        .map_err(|e| failure("write_failed", e))?;
    if let Some((_, meta)) = &old {
        staged
            .as_file()
            .set_permissions(meta.permissions())
            .map_err(|e| failure("write_failed", e))?;
    }
    staged
        .as_file()
        .sync_all()
        .map_err(|e| failure("write_failed", e))?;
    let backup = old
        .as_ref()
        .map(|(data, _)| save_backup(path, data))
        .transpose()?;
    let current = existing(path)?;
    if current.as_ref().map(|(data, _)| data.as_slice())
        != old.as_ref().map(|(data, _)| data.as_slice())
    {
        return Err(
            json!({"code":"project_changed","message":"File changed during the operation.","backup":backup}),
        );
    }
    let result = if old.is_some() {
        staged.persist(path)
    } else {
        staged.persist_noclobber(path)
    };
    result.map_err(
        |e| json!({"code":"write_failed","message":e.error.to_string(),"backup":backup}),
    )?;
    #[cfg(unix)]
    File::open(path.parent().unwrap()).and_then(|f| f.sync_all()).map_err(|e| json!({"code":"write_sync_failed","message":e.to_string(),"committed":true,"backup":backup}))?;
    Ok(json!({"target":path,"changed":true,"dry_run":false,"backup":backup}))
}

fn list(target: &Path) -> Result<Value, Value> {
    let target = target_path(target)?;
    let (dir, prefix) = backup_location(&target)?;
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| failure("backup_list_failed", e))? {
        let entry = entry.map_err(|e| failure("backup_list_failed", e))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let matches = name
            .strip_prefix(&prefix)
            .and_then(|s| s.strip_suffix(".bak"))
            .and_then(|s| s.rsplit_once('.'))
            .is_some_and(|(stamp, sequence)| {
                stamp.len() >= 20
                    && stamp
                        .as_bytes()
                        .get(0..4)
                        .is_some_and(|v| v.iter().all(u8::is_ascii_digit))
                    && stamp.as_bytes().get(4) == Some(&b'-')
                    && stamp.as_bytes().get(10) == Some(&b'T')
                    && !sequence.is_empty()
                    && sequence.bytes().all(|v| v.is_ascii_digit())
            });
        if matches
            && entry
                .file_type()
                .map_err(|e| failure("backup_list_failed", e))?
                .is_file()
        {
            entries.push(entry.path());
        }
    }
    entries.sort();
    Ok(json!({"target":target,"backups":entries}))
}

/// `list <target>` or `restore <target> <backup> [--dry-run|--apply]`.
pub fn run(args: &[String]) -> Result<Value, Value> {
    match args {
        [cmd, target] if cmd == "list" => list(Path::new(target)),
        [cmd, target, source] if cmd == "restore" => {
            restore(Path::new(target), Path::new(source), true)
        }
        [cmd, target, source, flag] if cmd == "restore" && flag == "--dry-run" => {
            restore(Path::new(target), Path::new(source), true)
        }
        [cmd, target, source, flag] if cmd == "restore" && flag == "--apply" => {
            restore(Path::new(target), Path::new(source), false)
        }
        _ => Err(failure(
            "usage",
            "Usage: backups list <target> | backups restore <target> <backup> [--dry-run|--apply]",
        )),
    }
}

fn restore(target: &Path, source: &Path, dry_run: bool) -> Result<Value, Value> {
    let target = target_path(target)?;
    let available = list(&target)?;
    let source_meta = fs::symlink_metadata(source).map_err(|e| failure("backup_read_failed", e))?;
    if !source_meta.is_file() {
        return Err(failure(
            "backup_read_failed",
            "Backup must be a regular file.",
        ));
    }
    let source = fs::canonicalize(source).map_err(|e| failure("backup_read_failed", e))?;
    let allowed = available["backups"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .any(|p| Path::new(p) == source);
    if !allowed {
        return Err(failure(
            "backup_invalid",
            "Backup does not belong to this target.",
        ));
    }
    let bytes = fs::read(&source).map_err(|e| failure("backup_read_failed", e))?;
    let mut result = write(&target, &bytes, dry_run)?;
    result["restored_from"] = json!(source);
    Ok(result)
}
