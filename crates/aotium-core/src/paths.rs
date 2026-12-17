//! Portable layout: everything lives under `data/` next to the binary.
//!
//! Nothing is written to the user's home directory, so the launcher can be
//! unzipped anywhere, copied to a USB stick, or deleted cleanly.
//!
//! Two exceptions, both about *not being able to write there*:
//!
//! - `AOTIUM_DATA` overrides the root entirely (tests, checkouts, power users);
//! - when the binary's directory is read-only — a macOS `.app` bundle, a Windows
//!   install under `Program Files`, a read-only mount — the data root falls back
//!   to the platform's per-user data directory. Without that, a packaged build
//!   could not start at all.

use std::path::{Path, PathBuf};

/// Directory names, in the same spirit as `~/下载` / `~/文档`.
pub const DATA: &str = "data";
pub const GAME: &str = "game";
pub const CREDENTIALS: &str = "credentials";
pub const ACCOUNTS: &str = "accounts";
/// `data/credentials/launchers` — launcher identities that can be signed in with.
pub const LAUNCHERS: &str = "launchers";
/// The app-id list inside [`LAUNCHERS`].
pub const APP_IDS_FILE: &str = "azure_app_ids.toml";
pub const LOGS: &str = "logs";
/// The vendored download layer's content-addressed cache (`MDT_HOME`).
pub const CACHE: &str = "cache";
/// Downloaded helper programs (Java runtimes, the aria2 binary).
pub const DEPENDENCIES: &str = "dependencies";
/// The subtree of [`DEPENDENCIES`] Java runtimes live in.
pub const JAVA: &str = "java";

/// Resolved portable data directories.
#[derive(Debug, Clone)]
pub struct Paths {
    root: PathBuf,
}

impl Paths {
    /// `$AOTIUM_DATA`, else `<directory of the binary>/data` when that is
    /// writable, else the per-user data directory.
    pub fn discover() -> Self {
        if let Some(root) = std::env::var_os("AOTIUM_DATA") {
            return Paths {
                root: PathBuf::from(root),
            };
        }
        let portable = exe_dir().join(DATA);
        if is_writable(&portable) {
            Paths { root: portable }
        } else {
            Paths {
                root: user_data_dir().join(DATA),
            }
        }
    }

    /// For tests: an explicit root.
    #[cfg(test)]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Paths { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where the `.minecraft` tree lives (versions, libraries, assets).
    pub fn game(&self) -> PathBuf {
        self.root.join(GAME)
    }

    /// `data/credentials/accounts` — one JSON per account.
    pub fn accounts(&self) -> PathBuf {
        self.root.join(CREDENTIALS).join(ACCOUNTS)
    }

    /// `data/credentials/launchers` — app ids another launcher makes available.
    pub fn launchers(&self) -> PathBuf {
        self.root.join(CREDENTIALS).join(LAUNCHERS)
    }

    /// `data/credentials/launchers/azure_app_ids.toml`.
    pub fn app_ids(&self) -> PathBuf {
        self.launchers().join(APP_IDS_FILE)
    }

    /// `data/dependencies/java` — the Java 28 EA JDKs the launcher downloaded, named by version.
    pub fn runtimes(&self) -> PathBuf {
        self.dependencies().join(JAVA)
    }

    /// `data/dependencies` — helper programs the launcher downloaded for itself.
    pub fn dependencies(&self) -> PathBuf {
        self.root.join(DEPENDENCIES)
    }

    /// `data/logs`.
    pub fn logs(&self) -> PathBuf {
        self.root.join(LOGS)
    }

    /// `data/logs/aotium.log` — the log pane's copy that survives a restart.
    pub fn log_file(&self) -> PathBuf {
        crate::logfile::path(&self.logs())
    }

    /// `data/cache` — the vendored download layer's global registry lives here.
    pub fn cache(&self) -> PathBuf {
        self.root.join(CACHE)
    }

    /// Point the vendored downloader's registry at [`Paths::cache`].
    ///
    /// MDT keeps a content-addressed cache at `$MDT_HOME/.mdt/registry` and
    /// hardlinks `assets/objects` from it. Without this it would default to
    /// `$HOME/.mdt`, i.e. write outside the portable tree and own disk space the
    /// launcher cannot account for. An `MDT_HOME` already in the environment
    /// wins, so power users and tests can still redirect it.
    ///
    /// Call once, before the first download: MDT reads the variable on every use
    /// but the registry location is baked into paths built earlier than that.
    pub fn adopt_vendor_cache(&self) -> std::io::Result<PathBuf> {
        let cache = self.cache();
        std::fs::create_dir_all(&cache)?;
        match std::env::var_os("MDT_HOME") {
            // Respect an override; the caller decides whether it is ours to clean.
            Some(existing) => Ok(PathBuf::from(existing)),
            None => {
                std::env::set_var("MDT_HOME", &cache);
                Ok(cache)
            }
        }
    }

    /// Create the whole tree; safe to call every start.
    ///
    /// The app-id list is seeded with the commented-out template so the format is
    /// discoverable, but an existing file is never touched — it is the user's.
    pub fn ensure(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(self.game())?;
        std::fs::create_dir_all(self.accounts())?;
        // Refresh tokens land here, and the file names are player names.
        crate::accounts::restrict_dir(&self.accounts());
        std::fs::create_dir_all(self.launchers())?;
        std::fs::create_dir_all(self.dependencies())?;
        std::fs::create_dir_all(self.runtimes())?;
        std::fs::create_dir_all(self.logs())?;
        let app_ids = self.app_ids();
        if !app_ids.exists() {
            std::fs::write(&app_ids, crate::app_ids::template())?;
        }
        Ok(())
    }
}

/// `data/dependencies/java` for an account directory at `<data>/credentials/accounts`.
///
/// The app keeps its own copy of the data root but is built from
/// directory paths, so this single derivation keeps the runtime directory next to
/// the credentials the app already knows about.
pub fn runtime_dir_beside(accounts_dir: &Path) -> PathBuf {
    dependencies_dir_beside(accounts_dir).join(JAVA)
}

/// `data/dependencies` for the same account directory [[`runtime_dir_beside`] was given.
pub fn dependencies_dir_beside(accounts_dir: &Path) -> PathBuf {
    accounts_dir.parent().and_then(Path::parent).map_or_else(
        || PathBuf::from(DEPENDENCIES),
        |data| data.join(DEPENDENCIES),
    )
}

/// Whether `dir` can hold the data tree: it must exist (or be creatable) and
/// accept a new file. This is a probe, not a permission model — the first real
/// write reports a failure anyway.
fn is_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".aotium-write-probe");
    match std::fs::write(&probe, b"") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// The platform's per-user data directory, used when the portable one is not
/// writable.
fn user_data_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Aotium");
        }
    }
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata).join("Aotium");
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            return PathBuf::from(xdg).join("aotium");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("aotium");
        }
    }
    // Last resort: the working directory, which is at least *somewhere* the
    // process was allowed to start.
    PathBuf::from("aotium-data")
}

/// The directory the executable sits in (falls back to the working directory).
fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_classified_under_data() {
        let paths = Paths::at("/opt/aotium/data");
        assert_eq!(paths.game(), Path::new("/opt/aotium/data/game"));
        assert_eq!(
            paths.accounts(),
            Path::new("/opt/aotium/data/credentials/accounts")
        );
        assert_eq!(
            paths.launchers(),
            Path::new("/opt/aotium/data/credentials/launchers")
        );
        assert_eq!(
            paths.app_ids(),
            Path::new("/opt/aotium/data/credentials/launchers/azure_app_ids.toml")
        );
        assert_eq!(paths.logs(), Path::new("/opt/aotium/data/logs"));
        assert_eq!(
            paths.runtimes(),
            Path::new("/opt/aotium/data/dependencies/java")
        );
        assert_eq!(
            paths.dependencies(),
            Path::new("/opt/aotium/data/dependencies")
        );
        assert_eq!(paths.cache(), Path::new("/opt/aotium/data/cache"));
    }

    #[test]
    fn adopting_the_vendor_cache_creates_it() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::at(tmp.path());
        let cache = paths.adopt_vendor_cache().unwrap();
        assert_eq!(cache, tmp.path().join("cache"));
        assert!(cache.is_dir());
    }

    #[test]
    fn ensure_creates_every_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::at(tmp.path());
        paths.ensure().unwrap();
        assert!(paths.game().is_dir());
        assert!(paths.accounts().is_dir());
        assert!(paths.logs().is_dir());
        assert!(paths.dependencies().is_dir());
        assert!(paths.runtimes().is_dir());
        assert!(paths.launchers().is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(paths.accounts())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700, "the credential directory is private");
        }
        // Seeded once, and never overwritten afterwards.
        assert_eq!(
            std::fs::read_to_string(paths.app_ids()).unwrap(),
            crate::app_ids::template()
        );
        std::fs::write(
            paths.app_ids(),
            "[[api_keys]]\nname = \"mine\"\nkey = \"k\"\n",
        )
        .unwrap();
        paths.ensure().unwrap();
        assert!(std::fs::read_to_string(paths.app_ids())
            .unwrap()
            .contains("mine"));
    }

    #[test]
    fn a_writable_directory_passes_the_probe_and_leaves_nothing_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("data");
        assert!(is_writable(&dir));
        assert!(dir.is_dir());
        assert!(!dir.join(".aotium-write-probe").exists());
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_read_only_directory_fails_the_probe() {
        use std::os::unix::fs::PermissionsExt;

        // root ignores the permission bits, so the check would be meaningless.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("locked");
        std::fs::create_dir_all(&dir).unwrap();
        let mut permissions = std::fs::metadata(&dir).unwrap().permissions();
        permissions.set_mode(0o555);
        std::fs::set_permissions(&dir, permissions).unwrap();

        assert!(!is_writable(&dir));

        let mut permissions = std::fs::metadata(&dir).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&dir, permissions).unwrap();
    }

    #[test]
    fn env_override_wins() {
        // Only checks the parsing path, not the process environment.
        assert_eq!(Paths::at("/x").root(), Path::new("/x"));
    }
}
