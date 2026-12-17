use super::*;

/// Clear everything inside `data/cache`, keeping the directory itself.
///
/// The download plans, the MDT registry and the helper jars all live here; none
/// of them is required to launch an installed game. The next install recreates
/// what it needs.
pub fn clear_cache(cache: &Path) -> CacheSweep {
    let _maintenance = crate::task::write();
    let entries = match std::fs::read_dir(cache) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return CacheSweep {
                skipped: Some(t!("core_cleanup_maintenance_001").to_string()),
                ..CacheSweep::default()
            };
        }
        Err(error) => {
            return CacheSweep {
                skipped: Some(t!("core_cleanup_maintenance_002", error = error).to_string()),
                ..CacheSweep::default()
            };
        }
    };

    let mut sweep = CacheSweep::default();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        let files = if is_dir {
            files_under(&path)
        } else {
            vec![path.clone()]
        };
        let bytes: u64 = files
            .iter()
            .filter_map(|file| file.metadata().ok().map(|metadata| metadata.len()))
            .sum();
        let removed = if is_dir {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match removed {
            Ok(()) => {
                sweep.files += files.len();
                sweep.bytes += bytes;
            }
            Err(_) => sweep.failed += 1,
        }
    }
    sweep
}

/// Run [`clear_cache`] on its own thread.
pub fn spawn_cache_clear(cache: PathBuf) -> Receiver<CacheSweep> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(clear_cache(&cache));
    });
    receiver
}

/// Delete log, crash-report and hs_err files anywhere under the data root.
///
/// A file another process still has open is skipped: the game may be writing
/// `latest.log`, and the launcher keeps its own `日志/aotium.log` open for the
/// whole session. Detection is platform-specific (see [`BusyFiles`]); the
/// launcher's active log is also protected explicitly so a platform without a
/// reliable check cannot unlink the file it is writing to.
pub fn log_sweep(data_root: &Path) -> LogSweep {
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    collect_logs(data_root, false, &mut candidates, &mut seen);
    // Scan after the walk, so the window in which a game can open `latest.log`
    // between detection and deletion is as small as the walk itself.
    let busy = BusyFiles::scan();

    let launcher_log = data_root.join(crate::paths::LOGS).join("aotium.log");
    let mut sweep = LogSweep::default();
    for path in candidates {
        if path == launcher_log {
            // The launcher owns this file for the whole session; even if the
            // platform check misses it, this one is never a safe deletion.
            sweep.skipped += 1;
            continue;
        }
        if busy.contains(&path) {
            sweep.skipped += 1;
            continue;
        }
        let size = path.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        match std::fs::remove_file(&path) {
            Ok(()) => {
                sweep.files += 1;
                sweep.bytes += size;
            }
            Err(_) => sweep.failed += 1,
        }
    }
    sweep
}

/// Run [`log_sweep`] on its own thread.
pub fn spawn_log_sweep(data_root: PathBuf) -> Receiver<LogSweep> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(log_sweep(&data_root));
    });
    receiver
}

fn collect_logs(
    dir: &Path,
    inside_log_dir: bool,
    out: &mut Vec<PathBuf>,
    seen: &mut HashSet<PathBuf>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => {
                let nested = inside_log_dir || is_log_dir(&path);
                collect_logs(&path, nested, out, seen);
            }
            Ok(kind)
                if kind.is_file()
                    && (inside_log_dir || is_log_file(&path))
                    && seen.insert(path.clone()) =>
            {
                out.push(path);
            }
            _ => {}
        }
    }
}

fn is_log_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.eq_ignore_ascii_case("logs")
                || name.eq_ignore_ascii_case("crash-reports")
                || name == crate::paths::LOGS
        })
}

fn is_log_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    name.starts_with("hs_err_pid")
        || name.ends_with(".log")
        || name.ends_with(".log.gz")
        || name.contains(".log.")
}

/// Open-file detection for the current platform.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct BusyFiles {
    inodes: HashSet<(u64, u64)>,
}

#[cfg(target_os = "linux")]
impl BusyFiles {
    fn scan() -> Self {
        use std::os::unix::fs::MetadataExt;

        let mut busy = Self::default();
        let Ok(processes) = std::fs::read_dir("/proc") else {
            return busy;
        };
        for process in processes.flatten() {
            let name = process.file_name();
            if !name
                .to_string_lossy()
                .bytes()
                .all(|byte| byte.is_ascii_digit())
            {
                continue;
            }
            let Ok(fds) = std::fs::read_dir(process.path().join("fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                if let Ok(metadata) = std::fs::metadata(fd.path()) {
                    busy.inodes.insert((metadata.dev(), metadata.ino()));
                }
            }
        }
        busy
    }

    fn contains(&self, path: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;

        path.metadata()
            .ok()
            .is_some_and(|metadata| self.inodes.contains(&(metadata.dev(), metadata.ino())))
    }
}

#[cfg(windows)]
struct BusyFiles;

#[cfg(windows)]
impl BusyFiles {
    fn scan() -> Self {
        Self
    }

    fn contains(&self, path: &Path) -> bool {
        use std::os::windows::fs::OpenOptionsExt;

        // No sharing means any existing handle makes this open fail. A
        // permission error also keeps the file, which is the safe direction.
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .is_err()
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
struct BusyFiles;

#[cfg(not(any(target_os = "linux", windows)))]
impl BusyFiles {
    fn scan() -> Self {
        Self
    }

    fn contains(&self, path: &Path) -> bool {
        // macOS has no /proc; lsof is the portable best effort. If it is not
        // installed the launcher's own log is still protected by path.
        std::process::Command::new("lsof")
            .arg("-t")
            .arg("--")
            .arg(path)
            .output()
            .map(|output| output.status.success() && !output.stdout.is_empty())
            .unwrap_or(false)
    }
}
