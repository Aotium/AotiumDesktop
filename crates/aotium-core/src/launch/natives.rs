//! Where a version's native libraries live, and the ASCII mirror LWJGL 3.1/3.2
//! needs when the data directory is not ASCII.

use std::path::{Path, PathBuf};

/// Where the natives were extracted, if this version needs them.
pub(super) fn find_natives(
    version_dir: &Path,
    version_id: &str,
    parents: &[String],
) -> Option<PathBuf> {
    let mut candidates = vec![version_dir.join(format!("{version_id}-natives"))];
    let versions = version_dir.parent();
    for parent in parents {
        candidates.push(version_dir.join(format!("{parent}-natives")));
        if let Some(versions) = versions {
            candidates.push(versions.join(parent).join(format!("{parent}-natives")));
        }
    }
    // An instance renamed after its install keeps the `-natives` directory it
    // was downloaded under (`1.12.2-natives` inside `versions/原版1.12.2`),
    // because renaming rewrote the directory prefix but not that folder's own
    // name. Accept it when it is the only natives directory beside the version.
    let beside: Vec<PathBuf> = std::fs::read_dir(version_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with("-natives"))
        })
        .collect();
    if let [only] = beside.as_slice() {
        candidates.push(only.clone());
    }
    candidates.into_iter().find(|path| path.is_dir())
}

/// Whether the class path contains LWJGL 3.1/3.2.
///
/// Those versions' Linux loader converts the path with `MemoryStack.ASCII`
/// before `dlopen`; LWJGL 3.3+ uses UTF-8 and does not need the mirror.
pub(super) fn lwjgl_needs_ascii_natives(classpath: &[PathBuf]) -> bool {
    classpath.iter().any(|entry| {
        let entry = entry.to_string_lossy().replace('\\', "/");
        entry.contains("/lwjgl/3.1.") || entry.contains("/lwjgl/3.2.")
    })
}

/// A stable, ASCII-only path for a natives directory that lives under a
/// non-ASCII one. A symlink keeps the files where the installer put them.
pub(super) fn ascii_natives_mirror(natives: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::symlink;

    if !natives.is_dir() || natives.as_os_str().is_ascii() {
        return None;
    }
    let base = ascii_temp_dir()?;
    let uid = unsafe { libc::geteuid() };
    let dir = base.join(format!("aotium-natives-{uid}"));
    std::fs::create_dir_all(&dir).ok()?;
    let link = dir.join(short_path_hash(natives));
    match std::fs::symlink_metadata(&link) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let _ = std::fs::remove_file(&link);
        }
        // Never replace a real file or directory somebody else put here.
        Ok(_) => return None,
        Err(_) => {}
    }
    symlink(natives, &link).ok()?;
    Some(link)
}

/// A temp directory whose path is ASCII, so LWJGL can hand it to `dlopen`.
pub(super) fn ascii_temp_dir() -> Option<PathBuf> {
    let mut candidates = vec![std::env::temp_dir()];
    candidates.push(PathBuf::from("/tmp"));
    candidates.push(PathBuf::from("/var/tmp"));
    candidates
        .into_iter()
        .find(|dir| dir.as_os_str().is_ascii() && std::fs::create_dir_all(dir).is_ok())
}

/// A short hex name for a path, used only to keep mirrors apart.
pub(super) fn short_path_hash(path: &Path) -> String {
    use sha1::Digest;

    let mut hasher = sha1::Sha1::new();
    hasher.update(path.as_os_str().as_encoded_bytes());
    hasher.finalize()[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
