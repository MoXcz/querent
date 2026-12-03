//! Owner-only writes that a crash cannot leave half done, and setting aside
//! files this version cannot read.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// Serializes this app's writes to its own files, so concurrent saves cannot interleave.
static FILE_WRITES: Mutex<()> = Mutex::new(());

/// Runs `write` while no other write to the app's files runs.
pub fn with_file_lock<T>(write: impl FnOnce() -> T) -> T {
    let _guard = FILE_WRITES.lock().unwrap_or_else(PoisonError::into_inner);
    write()
}

/// Writes owner-only to a temporary file, then renames it over `path`, so a
/// crash mid-write leaves the old file whole.
pub fn replace_owner_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    with_file_lock(|| {
        let mut temporary = path.as_os_str().to_owned();
        temporary.push(".tmp");
        let temporary = PathBuf::from(temporary);
        write_owner_only(&temporary, bytes)?;
        std::fs::rename(&temporary, path)
    })
}

#[cfg(unix)]
fn write_owner_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    // `mode` only applies when creating; tighten a file made by an older version.
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)?;
    // Without this a power loss after the rename can leave an empty file.
    file.sync_all()
}

#[cfg(not(unix))]
fn write_owner_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)
}

/// Renames a file this version cannot parse to an unused `<name>.bad` (then
/// `.bad.1`, ...), so neither the next save nor a later bad file destroys it.
pub fn set_aside(path: &Path) -> bool {
    let aside = (0..100).find_map(|attempt| {
        let mut name = path.as_os_str().to_owned();
        name.push(if attempt == 0 {
            ".bad".to_owned()
        } else {
            format!(".bad.{attempt}")
        });
        let candidate = PathBuf::from(name);
        matches!(candidate.try_exists(), Ok(false)).then_some(candidate)
    });
    let Some(aside) = aside else {
        tracing::warn!(path = %path.display(), "too many set-aside copies; the invalid file will not be overwritten");
        return false;
    };
    match std::fs::rename(path, &aside) {
        Ok(()) => {
            tracing::warn!(kept = %aside.display(), "kept the invalid file under a new name");
            true
        }
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "could not set the invalid file aside; it will not be overwritten");
            false
        }
    }
}
