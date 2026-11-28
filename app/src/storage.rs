//! Where preferences, settings, layouts, themes and palette history are
//! kept: files under the data directory. Every saved document is TOML text.
//!
//! [`export`], [`import`] and [`reveal`] are for files the user names: ordinary files and folders.

use std::io;
use std::path::{Path, PathBuf};

pub use imp::*;

/// Read a TOML document. Missing files use the caller's defaults.
pub fn read_config<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let result = read(path).and_then(|bytes| {
        let text = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
        toml::from_str(text).map_err(io::Error::other)
    });
    match result {
        Ok(value) => Some(value),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            tracing::warn!("reading {}: {error}", path.display());
            None
        }
    }
}

pub fn write_config(path: &Path, value: &impl serde::Serialize) -> io::Result<()> {
    let text = toml::to_string_pretty(value).map_err(io::Error::other)?;
    write_atomic(path, text.as_bytes())
}

mod imp {
    use super::*;

    /// Copy configuration once, without overwriting a newer destination. Keep the old files as
    /// a backup; a marker prevents deleted settings or layouts from being resurrected.
    pub fn migrate_config(old: &Path, new: &Path) -> PathBuf {
        if old == new || new.join(".migrated-from-data").exists() {
            return new.to_path_buf();
        }
        #[cfg(target_os = "linux")]
        let _lock = match migration_lock(new) {
            Ok(lock) => lock,
            Err(e) => {
                tracing::warn!("could not lock configuration migration in {}: {e}", new.display());
                return old.to_path_buf();
            }
        };
        // Another process may have completed the migration while we waited for the lock.
        if new.join(".migrated-from-data").exists() {
            return new.to_path_buf();
        }
        fn copy_missing(from: &Path, to: &Path, created: &mut Vec<PathBuf>) -> io::Result<()> {
            if from.is_dir() {
                std::fs::create_dir_all(to)?;
                for entry in std::fs::read_dir(from)? {
                    let entry = entry?;
                    copy_missing(&entry.path(), &to.join(entry.file_name()), created)?;
                }
            } else if from.is_file() {
                if from.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("json")) || to.exists() {
                    return Ok(());
                }
                use std::sync::atomic::{AtomicU64, Ordering};
                static NEXT: AtomicU64 = AtomicU64::new(0);
                let tmp = to.with_extension(format!(
                    "migration-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                let mut target = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
                let result = (|| -> io::Result<()> {
                    io::copy(&mut std::fs::File::open(from)?, &mut target)?;
                    drop(target);
                    match std::fs::hard_link(&tmp, to) {
                        Ok(()) => created.push(to.to_path_buf()),
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(e) => return Err(e),
                    }
                    Ok(())
                })();
                let _ = std::fs::remove_file(&tmp);
                result?;
            }
            Ok(())
        }
        let mut created = Vec::new();
        let result = (|| -> io::Result<()> {
            std::fs::create_dir_all(new)?;
            for name in ["prefs.toml", "settings.toml", "layouts", "themes"] {
                let from = old.join(name);
                if from.exists() {
                    copy_missing(&from, &new.join(name), &mut created)?;
                }
            }
            match std::fs::OpenOptions::new().write(true).create_new(true).open(new.join(".migrated-from-data")) {
                Ok(_) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
                Err(e) => Err(e),
            }
        })();
        if let Err(e) = result {
            for path in created.iter().rev() {
                if let Err(e) = std::fs::remove_file(path) {
                    tracing::warn!("could not roll back migrated file {}: {e}", path.display());
                }
            }
            tracing::warn!("could not migrate configuration to {}: {e}; using {}", new.display(), old.display());
            return old.to_path_buf();
        }
        new.to_path_buf()
    }

    /// Hold an OS lock until migration and any rollback are complete. The persistent lock file
    /// must not be removed: doing so could let another process lock a different inode.
    #[cfg(target_os = "linux")]
    pub(super) fn migration_lock(dir: &Path) -> io::Result<std::fs::File> {
        use std::os::fd::AsRawFd;
        std::fs::create_dir_all(dir)?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(".migration.lock"))?;
        loop {
            // SAFETY: file owns a valid descriptor throughout the call and remains open until
            // the caller drops the returned file, releasing the advisory lock.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
                return Ok(file);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    /// Moves the data folder from `old` (its name before the app was renamed) to `new` the first
    /// time, and leaves a link at the old path so builds that still use the old name find the
    /// same files. Returns the folder to use: `new`, or `old` if it couldn't be moved. Never
    /// replaces an existing `new`.
    pub fn migrate(old: &Path, new: &Path) -> PathBuf {
        if new.exists() || !old.is_dir() {
            return new.to_path_buf();
        }
        if let Err(e) = std::fs::rename(old, new) {
            // Another copy of the app may have moved it first.
            if new.is_dir() {
                return new.to_path_buf();
            }
            tracing::warn!("could not move {} to {} ({e}); using it where it is", old.display(), new.display());
            return old.to_path_buf();
        }
        tracing::info!("moved {} to {}", old.display(), new.display());
        #[cfg(unix)]
        {
            // Name the sibling rather than repeating `new`, which may be relative (an unset HOME
            // or a relative XDG_DATA_HOME) and would then resolve from the link's folder.
            let target = match new.file_name() {
                Some(name) if old.parent() == new.parent() => PathBuf::from(name),
                _ => std::path::absolute(new).unwrap_or_else(|_| new.to_path_buf()),
            };
            if let Err(e) = std::os::unix::fs::symlink(&target, old) {
                tracing::warn!("linking {} to {}: {e}", old.display(), target.display());
            }
        }
        new.to_path_buf()
    }

    pub fn read(path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    /// Write via a temp file and rename, so a crash never leaves a half-written file.
    pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(tmp, path)
    }

    /// Entries directly inside `dir` (none if it doesn't exist).
    pub fn list(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect()
    }

    pub fn exists(path: &Path) -> bool {
        path.exists()
    }

    pub fn remove(path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }

    /// Write a file the user exports. Returns where it went, for the status line.
    pub fn export(path: &Path, bytes: &[u8]) -> io::Result<String> {
        write_atomic(path, bytes)?;
        Ok(path.display().to_string())
    }

    /// Read a file the user imports.
    pub fn import(path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    /// Open a folder in the system file manager, creating it first.
    pub fn reveal(dir: &Path) -> io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        std::process::Command::new(opener).arg(dir).spawn().map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let dir = std::env::temp_dir().join(format!("tr-storage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = dir.join("sub/a.json");
        assert!(list(&dir.join("sub")).is_empty());
        assert_eq!(read(&a).unwrap_err().kind(), io::ErrorKind::NotFound);
        write_atomic(&a, b"{}").unwrap();
        assert!(exists(&a));
        assert_eq!(list(&dir.join("sub")), vec![a.clone()]);
        let b = dir.join("sub/b.json");
        write_atomic(&b, &read(&a).unwrap()).unwrap();
        remove(&a).unwrap();
        assert!(!exists(&a));
        assert_eq!(read(&b).unwrap(), b"{}");
        remove(&b).unwrap();
        assert!(list(&dir.join("sub")).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tr-migrate-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn config_migration_preserves_existing_files_and_does_not_restore_deletions() {
        let root = scratch("xdg-config");
        let old = root.join("data");
        let new = root.join("config");
        write_atomic(&old.join("prefs.toml"), b"old preferences").unwrap();
        write_atomic(&old.join("settings.toml"), b"old settings").unwrap();
        write_atomic(&old.join("layouts/Desk.toml"), b"layout").unwrap();
        write_atomic(&old.join("themes/Dark.toml"), b"theme").unwrap();
        write_atomic(&new.join("prefs.toml"), b"new preferences").unwrap();
        assert_eq!(migrate_config(&old, &new), new);
        assert_eq!(read(&new.join("prefs.toml")).unwrap(), b"new preferences");
        assert_eq!(read(&new.join("settings.toml")).unwrap(), b"old settings");
        assert_eq!(read(&new.join("layouts/Desk.toml")).unwrap(), b"layout");
        assert_eq!(read(&new.join("themes/Dark.toml")).unwrap(), b"theme");
        std::fs::remove_file(new.join("layouts/Desk.toml")).unwrap();
        migrate_config(&old, &new);
        assert!(!new.join("layouts/Desk.toml").exists());
        assert!(old.join("layouts/Desk.toml").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn config_migration_falls_back_when_destination_is_unusable() {
        let root = scratch("xdg-failure");
        let old = root.join("data");
        write_atomic(&old.join("prefs.toml"), b"preferences").unwrap();
        let blocked = root.join("blocked");
        std::fs::write(&blocked, b"file").unwrap();
        assert_eq!(migrate_config(&old, &blocked.join("config")), old);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn config_migration_rolls_back_on_late_failure_and_retries_current_data() {
        let root = scratch("xdg-retry");
        let old = root.join("data");
        let new = root.join("config");
        write_atomic(&old.join("prefs.toml"), b"first").unwrap();
        write_atomic(&old.join("settings.toml"), b"old").unwrap();
        write_atomic(&old.join("themes/Dark.toml"), b"theme").unwrap();
        write_atomic(&new.join("settings.toml"), b"existing").unwrap();
        write_atomic(&new.join("themes"), b"blocks directory").unwrap();
        assert_eq!(migrate_config(&old, &new), old);
        assert!(!new.join("prefs.toml").exists());
        assert_eq!(read(&new.join("settings.toml")).unwrap(), b"existing");
        write_atomic(&old.join("prefs.toml"), b"updated").unwrap();
        std::fs::remove_file(new.join("themes")).unwrap();
        assert_eq!(migrate_config(&old, &new), new);
        assert_eq!(read(&new.join("prefs.toml")).unwrap(), b"updated");
        assert_eq!(read(&new.join("settings.toml")).unwrap(), b"existing");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn migration_waits_for_another_process_lock() {
        use std::sync::mpsc;
        use std::time::Duration;
        let root = scratch("xdg-lock");
        let old = root.join("data");
        let new = root.join("config");
        write_atomic(&old.join("prefs.toml"), b"preferences").unwrap();
        let lock = imp::migration_lock(&new).unwrap();
        let (tx, rx) = mpsc::channel();
        let old_thread = old.clone();
        let new_thread = new.clone();
        let worker = std::thread::spawn(move || {
            tx.send(()).unwrap();
            migrate_config(&old_thread, &new_thread)
        });
        rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!new.join(".migrated-from-data").exists());
        drop(lock);
        assert_eq!(worker.join().unwrap(), new);
        assert_eq!(read(&new.join("prefs.toml")).unwrap(), b"preferences");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn migration_skips_unreadable_source_when_destination_exists() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("xdg-unreadable");
        let old = root.join("data");
        let new = root.join("config");
        write_atomic(&old.join("prefs.toml"), b"old").unwrap();
        write_atomic(&new.join("prefs.toml"), b"new").unwrap();
        std::fs::set_permissions(old.join("prefs.toml"), std::fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(migrate_config(&old, &new), new);
        assert_eq!(read(&new.join("prefs.toml")).unwrap(), b"new");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn migrate_moves_the_old_folder_and_links_it() {
        let root = scratch("move");
        let (old, new) = (root.join("terminal-rs"), root.join("terminal"));
        write_atomic(&old.join("layouts/Desk.toml"), b"{}").unwrap();
        assert_eq!(migrate(&old, &new), new);
        assert_eq!(read(&new.join("layouts/Desk.toml")).unwrap(), b"{}");
        #[cfg(unix)]
        {
            assert_eq!(std::fs::read_link(&old).unwrap(), Path::new("terminal"), "relative to the link's folder");
            assert_eq!(read(&old.join("layouts/Desk.toml")).unwrap(), b"{}", "old builds still find the files");
        }
        // Later launches find the new folder and leave everything as it is.
        write_atomic(&new.join("settings.toml"), b"[]").unwrap();
        assert_eq!(migrate(&old, &new), new);
        assert_eq!(read(&new.join("settings.toml")).unwrap(), b"[]");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn migrate_never_replaces_an_existing_folder() {
        let root = scratch("keep");
        let (old, new) = (root.join("terminal-rs"), root.join("terminal"));
        write_atomic(&old.join("settings.toml"), b"old").unwrap();
        write_atomic(&new.join("settings.toml"), b"new").unwrap();
        assert_eq!(migrate(&old, &new), new);
        assert_eq!(read(&new.join("settings.toml")).unwrap(), b"new");
        assert_eq!(read(&old.join("settings.toml")).unwrap(), b"old", "the old folder is left alone");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn migrate_without_an_old_folder_creates_nothing() {
        let root = scratch("fresh");
        let (old, new) = (root.join("terminal-rs"), root.join("terminal"));
        assert_eq!(migrate(&old, &new), new);
        assert!(!old.exists() && !new.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn migrate_keeps_using_the_old_folder_when_it_cannot_move() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("stuck");
        let (old, new) = (root.join("terminal-rs"), root.join("terminal"));
        write_atomic(&old.join("settings.toml"), b"{}").unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();
        if std::fs::create_dir(root.join("probe")).is_ok() {
            // Running as root, where a read-only folder doesn't stop the move.
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::remove_dir_all(&root).unwrap();
            return;
        }
        let used = migrate(&old, &new);
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(used, old);
        assert_eq!(read(&old.join("settings.toml")).unwrap(), b"{}");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
