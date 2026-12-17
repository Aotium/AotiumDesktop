//! Reference-counted cleanup of the shared `libraries/`, `assets/` and cache trees.
//!
//! Every installed version points into one shared `libraries/` directory and one
//! shared `assets/objects` store (see [`crate::launch`]), so removing
//! `versions/<id>` frees only the profile itself. The jars and objects that
//! profile pulled stay behind — correct while another version still needs them,
//! waste once none does.
//!
//! This module answers that question by reference counting: it collects every
//! file the *remaining* versions can ask for and deletes the rest. The reference
//! set is a deliberate superset — every declared classifier rather than just
//! this OS's, no `rules` filtering, plus the Maven fallback for libraries
//! without a `downloads` block — so a sweep can never delete something a launch
//! would want.
//!
//! Two things are never touched: `assets/skins` and `assets/log_configs` (the
//! game writes them itself), and `<root>/resources` (legacy `map_to_resources`
//! mirrors). A version whose JSON cannot be read aborts the sweep instead of
//! guessing, because its references are unknowable.
//!
//! # The download cache
//!
//! `assets/objects` entries are **hardlinks** into MDT's content-addressed
//! registry (`<data>/cache/.mdt/registry`, pointed there by `MDT_HOME`), so
//! deleting the object alone frees nothing. The sweep therefore prunes the
//! registry too, and counts a hardlink set once: bytes only count when every
//! name of that inode is going away, otherwise the data survives under the other
//! name and nothing is reclaimed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use crate::discover::human_size;
use crate::launch;

mod language;
pub use language::{language_sweep, spawn_language_sweep};
mod maintenance;
pub use maintenance::{clear_cache, log_sweep, spawn_cache_clear, spawn_log_sweep};

/// One file a sweep wants gone, and what removing it is worth.
#[derive(Debug)]
struct Candidate {
    path: PathBuf,
    /// Bytes this file frees. Only the first name of a fully-removed hardlink set
    /// carries the size, so the set is counted once.
    frees: u64,
    /// Bytes that survive because this inode keeps another name outside the plan.
    held: u64,
}

/// What a sweep would delete, computed without touching the disk.
#[derive(Debug, Default)]
pub struct Plan {
    entries: Vec<Candidate>,
    /// Bytes that removing every entry frees in total.
    pub bytes: u64,
    /// Why nothing may be deleted, when the sweep has to stand down.
    pub skipped: Option<String>,
}

/// What a sweep actually did.
#[derive(Debug, Default)]
pub struct Sweep {
    /// Files removed.
    pub files: usize,
    /// Bytes freed.
    pub bytes: u64,
    /// Files that could not be removed.
    pub failed: usize,
    /// Removed files whose data survives under another name (hardlinks).
    pub linked: usize,
    /// Space those hardlinked files still occupy.
    pub linked_bytes: u64,
    /// Why the sweep stood down, when it did.
    pub skipped: Option<String>,
}

impl Sweep {
    /// One line for the status bar, empty when there is nothing to say.
    pub fn note(&self) -> String {
        if let Some(reason) = &self.skipped {
            return t!("core_cleanup_001", reason = reason).to_string();
        }
        if self.files == 0 && self.failed == 0 {
            return String::new();
        }
        let size = human_size(self.bytes);
        if self.failed > 0 {
            t!(
                "core_cleanup_002",
                arg1 = self.files,
                size = size,
                arg2 = self.failed
            )
            .to_string()
        } else {
            t!("core_cleanup_003", arg1 = self.files, size = size).to_string()
        }
    }

    /// The long form for the log pane: the short form hides why a thousand files
    /// can free almost nothing.
    pub fn detail(&self) -> Option<String> {
        if self.linked == 0 {
            return None;
        }
        Some(
            t!(
                "core_cleanup_004",
                arg1 = self.linked,
                arg2 = human_size(self.linked_bytes)
            )
            .to_string(),
        )
    }
}

/// What a language-only sweep did.
#[derive(Debug, Default)]
pub struct LanguageSweep {
    /// Files removed.
    pub files: usize,
    /// Bytes freed from the asset store.
    pub bytes: u64,
    /// Files that could not be removed.
    pub failed: usize,
    /// Why nothing may be deleted, when the sweep has to stand down.
    pub skipped: Option<String>,
}

impl LanguageSweep {
    /// One line for the settings page and the log.
    pub fn note(&self) -> String {
        if let Some(reason) = &self.skipped {
            return t!("core_cleanup_005", reason = reason).to_string();
        }
        if self.files == 0 && self.failed == 0 {
            return t!("core_cleanup_006").to_string();
        }
        let size = human_size(self.bytes);
        if self.failed > 0 {
            t!(
                "core_cleanup_007",
                arg1 = self.files,
                size = size,
                arg2 = self.failed
            )
            .to_string()
        } else {
            t!("core_cleanup_008", arg1 = self.files, size = size).to_string()
        }
    }
}

/// What clearing `data/cache` did.
#[derive(Debug, Default)]
pub struct CacheSweep {
    /// Files removed.
    pub files: usize,
    /// Bytes removed. Hardlinks may keep the data alive elsewhere, so this is
    /// the size of the removed names, not a promise about free space.
    pub bytes: u64,
    /// Entries that could not be removed.
    pub failed: usize,
    /// Why nothing may be deleted, when the directory is missing or unreadable.
    pub skipped: Option<String>,
}

impl CacheSweep {
    /// One line for the settings page and the log.
    pub fn note(&self) -> String {
        if let Some(reason) = &self.skipped {
            return t!("core_cleanup_009", reason = reason).to_string();
        }
        if self.files == 0 && self.failed == 0 {
            return t!("core_cleanup_010").to_string();
        }
        let size = human_size(self.bytes);
        if self.failed > 0 {
            t!(
                "core_cleanup_011",
                arg1 = self.files,
                size = size,
                arg2 = self.failed
            )
            .to_string()
        } else {
            t!("core_cleanup_012", arg1 = self.files, size = size).to_string()
        }
    }
}

/// What clearing log and crash files did.
#[derive(Debug, Default)]
pub struct LogSweep {
    /// Files removed.
    pub files: usize,
    /// Bytes removed.
    pub bytes: u64,
    /// Files skipped because another process still has them open.
    pub skipped: usize,
    /// Files that could not be removed for another reason.
    pub failed: usize,
}

impl LogSweep {
    /// One line for the settings page and the log.
    pub fn note(&self) -> String {
        if self.files == 0 && self.skipped == 0 && self.failed == 0 {
            return t!("core_cleanup_013").to_string();
        }
        let size = human_size(self.bytes);
        let mut note = t!("core_cleanup_014", arg1 = self.files, size = size).to_string();
        if self.skipped > 0 {
            note.push_str(t!("core_cleanup_015", arg1 = self.skipped).as_ref());
        }
        if self.failed > 0 {
            note.push_str(t!("core_cleanup_016", arg1 = self.failed).as_ref());
        }
        note
    }
}

/// Result of one disk-cleaning button.
#[derive(Debug)]
pub enum DiskReport {
    Languages(LanguageSweep),
    Cache(CacheSweep),
    Logs(LogSweep),
}

impl DiskReport {
    pub fn note(&self) -> String {
        match self {
            DiskReport::Languages(sweep) => sweep.note(),
            DiskReport::Cache(sweep) => sweep.note(),
            DiskReport::Logs(sweep) => sweep.note(),
        }
    }
}

/// Delete language objects not selected by any installed instance.
///
/// The asset index is deliberately left intact: the game reads it to enumerate
/// languages, and a missing object only means that locale cannot be selected
/// until it is downloaded again. A version with no readable `options.txt` keeps
/// every language, because guessing its selection could delete the one it uses.
fn object_path(objects_dir: &Path, hash: &str) -> PathBuf {
    objects_dir.join(&hash[..2]).join(hash)
}

/// Collect, then delete, everything the `installed` versions cannot need.
///
/// `installed` holds the directory names under `versions/` (not the `id` inside
/// each profile's JSON): that is what [`crate::launch::references`] reads.
///
/// `cache` is MDT's `MDT_HOME` when it lives inside this installation's data
/// directory; `None` leaves the download registry alone.
pub fn sweep(root: &Path, cache: Option<&Path>, installed: &[String]) -> Sweep {
    // Install/launch/training hold the shared side; wait for them before
    // deleting anything. While this guard is held no new version can appear.
    let _maintenance = crate::task::write();
    // The caller's list is a snapshot from uninstall time. Merge in what is on
    // disk now as well: an install that finished between the snapshot and this
    // sweep must keep its libraries. The union can only keep too much, which is
    // the safe direction for a deleter.
    let mut installed = installed.to_vec();
    for version in crate::discover::scan(root) {
        if !installed.contains(&version.dir) {
            installed.push(version.dir);
        }
    }
    let plan = plan(root, cache, &installed);
    if let Some(reason) = plan.skipped {
        return Sweep {
            skipped: Some(reason),
            ..Sweep::default()
        };
    }

    let mut sweep = Sweep::default();
    for entry in &plan.entries {
        match std::fs::remove_file(&entry.path) {
            Ok(()) => {
                sweep.files += 1;
                sweep.bytes += entry.frees;
                if entry.held > 0 {
                    sweep.linked += 1;
                    sweep.linked_bytes += entry.held;
                }
            }
            Err(_) => sweep.failed += 1,
        }
    }
    let mut roots = vec![
        root.join("libraries"),
        root.join("assets").join("objects"),
        root.join("assets").join("indexes"),
        root.join("assets").join("virtual"),
        root.join("resources"),
    ];
    if let Some(cache) = cache {
        roots.push(registry_dir(cache));
    }
    prune_empty_dirs(&roots);
    sweep
}

/// Run [`sweep`] on its own thread and report the result once.
///
/// A sweep walks `libraries/`, `assets/`, `resources/` and the download registry
/// and stats every candidate, so doing it on the UI thread would freeze the
/// alternate screen for as long as the delete takes. Uninstalling a version is
/// already async in every other respect (rescan, status), so the reclaim goes
/// the same way.
pub fn spawn(root: PathBuf, cache: Option<PathBuf>, installed: Vec<String>) -> Receiver<Sweep> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(sweep(&root, cache.as_deref(), &installed));
    });
    receiver
}

/// MDT's registry root, given the `MDT_HOME` it was pointed at.
pub fn registry_dir(cache: &Path) -> PathBuf {
    cache.join(".mdt").join("registry")
}

/// Everything a sweep would remove, or the reason it cannot run.
///
/// `installed` is a list of `versions/` directory names.
pub fn plan(root: &Path, cache: Option<&Path>, installed: &[String]) -> Plan {
    let libraries_dir = root.join("libraries");
    let assets_dir = root.join("assets");
    let indexes_dir = assets_dir.join("indexes");
    let objects_dir = assets_dir.join("objects");
    let virtual_dir = assets_dir.join("virtual");

    // 1. What the remaining versions may ask for.
    let mut keep_libraries: HashSet<PathBuf> = HashSet::new();
    let mut keep_indexes: HashSet<String> = HashSet::new();
    for id in installed {
        let references = match launch::references(root, id) {
            Ok(references) => references,
            Err(reason) => {
                return Plan {
                    skipped: Some(t!("core_cleanup_017", id = id, reason = reason).to_string()),
                    ..Plan::default()
                };
            }
        };
        keep_libraries.extend(references.libraries);
        if let Some(index) = references.asset_index {
            keep_indexes.insert(index);
        }
    }

    // 2. The asset objects those indexes name.
    let mut keep_objects: HashSet<String> = HashSet::new();
    let mut keep_index_hashes: HashSet<String> = HashSet::new();
    let mut keep_resources = false;
    for index in &keep_indexes {
        let path = indexes_dir.join(format!("{index}.json"));
        match read_index(&path) {
            Ok(Some(parsed)) => {
                keep_objects.extend(parsed.hashes);
                keep_resources |= parsed.maps_to_resources;
            }
            // A version pointing at an index that is not on disk has no objects
            // to protect, so there is nothing to fail on either.
            Ok(None) => {}
            Err(reason) => {
                return Plan {
                    skipped: Some(
                        t!("core_cleanup_018", index = index, reason = reason).to_string(),
                    ),
                    ..Plan::default()
                };
            }
        }
        // The registry's index cache is keyed by the JSON's own SHA-1.
        if let Ok(bytes) = std::fs::read(&path) {
            keep_index_hashes.insert(sha1_hex(&bytes));
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();

    // 3. Libraries: delete whatever no version declares.
    for path in files_under(&libraries_dir) {
        if !keep_libraries.contains(&path) {
            candidates.push(path);
        }
    }

    // 4. Asset indexes and their objects.
    for path in files_under(&indexes_dir) {
        let kept = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|id| keep_indexes.contains(id));
        if !kept {
            candidates.push(path);
        }
    }
    for path in files_under(&objects_dir) {
        if !kept_object(&path, &keep_objects) {
            candidates.push(path);
        }
    }

    // 5. Legacy `virtual/` mirrors are hardlinks, so they hold the data alive on
    //    their own once the object is gone: they have to go with their index.
    for path in files_under(&virtual_dir) {
        let kept = path
            .strip_prefix(&virtual_dir)
            .ok()
            .and_then(|rest| rest.components().next())
            .and_then(|first| first.as_os_str().to_str())
            .is_some_and(|id| keep_indexes.contains(id));
        if !kept {
            candidates.push(path);
        }
    }

    // 6. The legacy `map_to_resources` mirror. Its files are unnamed hardlinks
    //    (`resources/sound3/...`), so they cannot be reference counted by hash;
    //    and while one stays behind, its whole inode survives — that is why a
    //    sweep could delete every name it owned and still free nothing. The whole
    //    tree goes once no installed version maps into it.
    if !keep_resources {
        for path in files_under(&root.join("resources")) {
            candidates.push(path);
        }
    }

    // 7. The download registry, when it belongs to this installation. Without
    //    this the objects above free nothing: each one has a second name here.
    if let Some(cache) = cache {
        let registry = registry_dir(cache);
        if registry.is_dir() {
            collect_registry(
                &registry,
                &libraries_dir,
                &keep_libraries,
                &keep_objects,
                &keep_index_hashes,
                &mut candidates,
            );
        }
    }

    candidates.sort();
    candidates.dedup();

    let mut plan = Plan::default();
    let (entries, bytes) = weigh(candidates);
    plan.entries = entries;
    plan.bytes = bytes;
    plan
}

/// Whether an `assets/objects/<xx>/<hash>` file is still referenced.
fn kept_object(path: &Path, keep_objects: &HashSet<String>) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|hash| keep_objects.contains(hash))
}

/// Add the registry's unreferenced files to `out`.
///
/// Three layouts live here, and each is only touched when it matches the shape
/// MDT writes — anything unfamiliar is left alone:
///
/// ```text
/// src/<source>/<minecraftVersion>/main/<xx>/<sha1>     asset objects
/// <Modloader>/<version>/<maven path>                  library copies
/// index/<source>/.cache/<sha1 of the index JSON>      index cache
/// ```
fn collect_registry(
    registry: &Path,
    libraries_dir: &Path,
    keep_libraries: &HashSet<PathBuf>,
    keep_objects: &HashSet<String>,
    keep_index_hashes: &HashSet<String>,
    out: &mut Vec<PathBuf>,
) {
    for path in files_under(&registry.join("src")) {
        // `…/<version>/main/<xx>/<sha1>`: the `main` grandparent is what marks it.
        let under_main = path
            .parent()
            .and_then(Path::parent)
            .and_then(|dir| dir.file_name())
            .and_then(|name| name.to_str())
            == Some("main");
        let hash = path.file_name().and_then(|name| name.to_str());
        if !under_main || !hash.is_some_and(is_sha1) {
            continue;
        }
        if !hash.is_some_and(|hash| keep_objects.contains(hash)) {
            out.push(path);
        }
    }

    let Ok(entries) = std::fs::read_dir(registry) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if matches!(name.to_str(), Some("src") | Some("index")) || !entry.path().is_dir() {
            continue;
        }
        let base = entry.path();
        for path in files_under(&base) {
            let Ok(rest) = path.strip_prefix(&base) else {
                continue;
            };
            // Drop the `<version>` level; what remains is the Maven path that
            // `libraries/` uses too.
            let relative: PathBuf = rest.components().skip(1).collect();
            if relative.as_os_str().is_empty() {
                continue;
            }
            if !keep_libraries.contains(&libraries_dir.join(relative)) {
                out.push(path);
            }
        }
    }

    for path in files_under(&registry.join("index")) {
        let in_cache = path
            .parent()
            .and_then(|dir| dir.file_name())
            .and_then(|name| name.to_str())
            == Some(".cache");
        if !in_cache {
            continue;
        }
        let kept = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|hash| keep_index_hashes.contains(hash));
        if !kept {
            out.push(path);
        }
    }
}

/// Attach a byte value to each candidate, counting hardlink sets once.
///
/// A file only frees space when *every* name of its inode is being deleted. The
/// size is charged to the first such name; names whose inode survives elsewhere
/// are recorded as `held` so the caller can explain why nothing was reclaimed.
fn weigh(candidates: Vec<PathBuf>) -> (Vec<Candidate>, u64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let mut sets: HashMap<(u64, u64), (u64, u64, Vec<usize>)> = HashMap::new();
        let mut sizes: Vec<Option<u64>> = Vec::with_capacity(candidates.len());
        for (index, path) in candidates.iter().enumerate() {
            match path.metadata() {
                Ok(metadata) => {
                    sizes.push(Some(metadata.len()));
                    let set = sets.entry((metadata.dev(), metadata.ino())).or_insert((
                        metadata.nlink(),
                        metadata.len(),
                        Vec::new(),
                    ));
                    set.2.push(index);
                }
                Err(_) => sizes.push(None),
            }
        }

        let mut entries: Vec<Candidate> = candidates
            .into_iter()
            .map(|path| Candidate {
                path,
                frees: 0,
                held: 0,
            })
            .collect();
        let mut freed = 0u64;
        for (_, (nlink, size, indexes)) in sets {
            if indexes.len() as u64 == nlink {
                // Every name goes away, so the data does too.
                entries[indexes[0]].frees = size;
                freed += size;
            } else {
                for index in indexes {
                    entries[index].held = size;
                }
            }
        }
        (entries, freed)
    }
    #[cfg(not(unix))]
    {
        let mut freed = 0u64;
        let entries = candidates
            .into_iter()
            .map(|path| {
                let size = path.metadata().map_or(0, |metadata| metadata.len());
                freed += size;
                Candidate {
                    path,
                    frees: size,
                    held: 0,
                }
            })
            .collect();
        (entries, freed)
    }
}

/// Every regular file under `dir`, depth first.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(path),
                Ok(kind) if kind.is_file() => found.push(path),
                // A symlink is not followed and not removed: only the launcher's
                // own downloads are candidates.
                _ => {}
            }
        }
    }
    found
}

/// Whether `name` is a 40-character SHA-1 hex string.
fn is_sha1(name: &str) -> bool {
    name.len() == 40 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn sha1_hex(bytes: &[u8]) -> String {
    use sha1::Digest;
    let mut hasher = sha1::Sha1::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// What an asset index says, or `None` when the index is not on disk.
struct Index {
    hashes: HashSet<String>,
    /// Key/hash pairs, retained for the language-only sweep.
    objects: Vec<(String, String)>,
    /// `map_to_resources`: the legacy layout that also mirrors into
    /// `<root>/resources`, which is what keeps those inodes alive.
    maps_to_resources: bool,
}

/// Parse an asset index.
fn read_index(path: &Path) -> Result<Option<Index>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let json: serde_json::Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
    let mut hashes = HashSet::new();
    let mut named = Vec::new();
    if let Some(objects) = json.get("objects").and_then(|value| value.as_object()) {
        for (name, object) in objects {
            if let Some(hash) = object.get("hash").and_then(|value| value.as_str()) {
                hashes.insert(hash.to_string());
                named.push((name.clone(), hash.to_string()));
            }
        }
    }
    let maps_to_resources = json
        .get("map_to_resources")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    Ok(Some(Index {
        hashes,
        objects: named,
        maps_to_resources,
    }))
}

/// Remove directories left empty by a sweep, deepest first.
///
/// The roots themselves stay: the next install (and the game) expect them.
fn prune_empty_dirs(roots: &[PathBuf]) {
    for top in roots {
        let mut dirs: Vec<PathBuf> = Vec::new();
        collect_dirs(top, &mut dirs);
        dirs.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
        for dir in dirs {
            if dir == *top {
                continue;
            }
            let _ = std::fs::remove_dir(&dir);
        }
    }
}

fn collect_dirs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            let path = entry.path();
            collect_dirs(&path, out);
            out.push(path);
        }
    }
}

#[cfg(test)]
#[path = "cleanup/tests.rs"]
mod tests;
