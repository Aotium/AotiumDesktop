//! One launcher per data directory.
//!
//! Two instances sharing `data/` race on the log file, `config.toml`, the download
//! cache and the version tree — and an uninstall sweep in one deletes files the
//! other is still reading. The coordination in [`crate::task`] is a process-local
//! `RwLock`, so it cannot see the other window.
//!
//! The lock is an OS advisory lock on a file that is opened but never written:
//! the kernel drops it when the process exits or dies, so a crash cannot leave a
//! stale lock behind (the reason a plain "create a lock file" scheme is not
//! enough).

use std::fs::{File, OpenOptions};
use std::path::Path;

use crate::error::{Error, Result};

/// Held for the life of the process; closing it releases the lock.
#[derive(Debug)]
pub struct InstanceLock {
    /// Never read; the lock lives on the open handle.
    _file: File,
}

/// Take the lock for `data_root`.
///
/// Returns [`Error::busy`] when another process holds it.
pub fn acquire(data_root: &Path) -> Result<InstanceLock> {
    std::fs::create_dir_all(data_root).map_err(|error| {
        Error::io(
            t!("core_instance_001", arg1 = data_root.display()).to_string(),
            error,
        )
    })?;
    let path = data_root.join("instance.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        // Do not truncate: the file is only an anchor for the lock.
        .truncate(false)
        .open(&path)
        .map_err(|error| {
            Error::io(
                t!("core_instance_002", arg1 = path.display()).to_string(),
                error,
            )
        })?;

    if try_lock(&file) {
        Ok(InstanceLock { _file: file })
    } else {
        Err(Error::busy(
            t!("core_instance_003", arg1 = data_root.display()).to_string(),
        ))
    }
}

fn try_lock(file: &File) -> bool {
    use std::os::unix::io::AsRawFd;

    // `flock` is the portable answer on Unix: released on close, on exit, and
    // on crash, and it does not interact with the byte-range locks `fcntl`
    // users rely on.
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    result == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_launcher_on_the_same_data_directory_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let first = acquire(tmp.path()).expect("first lock");
        let error = acquire(tmp.path()).expect_err("second lock");
        assert_eq!(error.kind(), crate::error::Kind::Busy);
        assert!(error.to_string().contains("另一个 Aotium"), "{error}");
        drop(first);
    }

    #[test]
    fn the_lock_is_released_when_the_holder_goes_away() {
        let tmp = tempfile::tempdir().unwrap();
        drop(acquire(tmp.path()).expect("first lock"));
        // A crash and a clean exit look the same to the next instance: the
        // kernel released the lock either way.
        acquire(tmp.path()).expect("the lock is free again");
    }

    #[test]
    fn acquiring_creates_the_data_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("data");
        acquire(&root).expect("lock");
        assert!(root.join("instance.lock").is_file());
        assert!(root.is_dir());
    }
}
