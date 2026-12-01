//! Watch the DES script's directory so replacing the file counts as a save.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher, event::ModifyKind};

const QUIET_PERIOD: Duration = Duration::from_millis(150);

pub struct ScriptWatch {
    _watcher: RecommendedWatcher,
    last_change: Arc<Mutex<Option<Instant>>>,
}

impl ScriptWatch {
    pub fn new(path: &Path, ctx: egui::Context) -> anyhow::Result<Self> {
        let path = std::path::absolute(path)?;
        let directory =
            path.parent().ok_or_else(|| anyhow::anyhow!("script path needs a parent directory"))?.canonicalize()?;
        let filename = path.file_name().ok_or_else(|| anyhow::anyhow!("script path needs a filename"))?;
        let mut paths = vec![directory.join(filename)];
        if let Ok(target) = path.canonicalize()
            && !paths.contains(&target)
        {
            paths.push(target);
        }

        let directories: Vec<PathBuf> = paths.iter().filter_map(|path| path.parent().map(Path::to_path_buf)).collect();
        let last_change = Arc::new(Mutex::new(None));
        let signal = last_change.clone();
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| match event {
            Ok(event) if is_script_change(&event, &paths) => {
                *signal.lock().expect("script watcher lock") = Some(Instant::now());
                ctx.request_repaint_after(QUIET_PERIOD);
            }
            Err(error) => tracing::warn!("watching DES script: {error:#}"),
            _ => {}
        })?;
        for directory in directories {
            watcher.watch(&directory, RecursiveMode::NonRecursive)?;
        }
        Ok(Self { _watcher: watcher, last_change })
    }

    pub fn take_reload(&self, ctx: &egui::Context) -> bool {
        let mut signal = self.last_change.lock().expect("script watcher lock");
        let Some(last) = *signal else { return false };
        if let Some(remaining) = QUIET_PERIOD.checked_sub(last.elapsed()) {
            drop(signal);
            ctx.request_repaint_after(remaining);
            false
        } else {
            *signal = None;
            true
        }
    }
}

fn is_script_change(event: &Event, paths: &[PathBuf]) -> bool {
    matches!(event.kind, EventKind::Any | EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_))
        && !matches!(event.kind, EventKind::Modify(ModifyKind::Metadata(_)))
        && event.paths.iter().any(|path| paths.contains(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watches_in_place_saves_and_replacements() {
        let dir = crate::worker::config_dir().join("des-watch-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("des.rhai");
        std::fs::write(&path, "[]").unwrap();
        let ctx = egui::Context::default();
        let watch = ScriptWatch::new(&path, ctx.clone()).unwrap();
        let wait_for_reload = || {
            let start = Instant::now();
            while !watch.take_reload(&ctx) {
                assert!(start.elapsed() < Duration::from_secs(5), "did not receive script save event");
                std::thread::sleep(Duration::from_millis(10));
            }
        };

        std::fs::write(&path, "[1]").unwrap();
        wait_for_reload();
        crate::storage::write_atomic(&path, b"[2]").unwrap();
        wait_for_reload();

        drop(watch);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
