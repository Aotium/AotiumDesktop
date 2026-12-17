//! Scanning a `.minecraft/versions` directory.
//!
//! Only the fields the main screen shows are read, straight from the version
//! JSON, so a profile written by a loader installer (which may carry
//! `inheritsFrom` instead of a client JAR) still lists correctly.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::version::VersionKind;

/// One installed version directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalVersion {
    /// Directory name under `versions/`: the identity every path is built from.
    ///
    /// A hand-written profile may put a different `id` inside its JSON, and then
    /// the directory is the only name that still points at the files; everything
    /// that touches the disk must use this field.
    pub dir: String,
    /// The profile's own `id`, which is what `inheritsFrom` refers to.
    ///
    /// Normally the same as [`LocalVersion::dir`]; it is kept separate because
    /// `inheritsFrom` names a profile, not a directory.
    pub id: String,
    pub kind: VersionKind,
    /// `javaVersion.majorVersion`, when the profile pins one.
    pub java: Option<u32>,
    /// `inheritsFrom`, i.e. the vanilla version an older loader profile builds on.
    ///
    /// `None` for a self-contained loader install: it carries its vanilla fields
    /// itself, so nothing on disk has to be its parent.
    pub inherits: Option<String>,
    /// A mod-loader profile (self-contained or `inheritsFrom`), as opposed to a
    /// vanilla install. Decides the Java rule.
    pub loader: bool,
    /// `mainClass`, the first thing a launch layer needs.
    pub main_class: Option<String>,
    /// Whether a client JAR sits next to the profile.
    pub has_jar: bool,
    /// `releaseTime` as written, used only for ordering.
    pub release_time: Option<String>,
    /// Whether `<dir>/<dir>.json` parsed. A directory can survive an interrupted
    /// install without one; such a version is listed (so it can be removed) but
    /// is not launchable.
    pub has_profile: bool,
    /// Whether an AOT training run left a cache (and its metadata) here.
    ///
    /// Training always forces Java 28, and launching a cached version uses the
    /// JVM recorded in that metadata, so the UI reports Java 28 for these
    /// regardless of the profile's own `javaVersion`.
    pub aot: bool,
}

impl LocalVersion {
    /// The vanilla version this profile belongs to.
    ///
    /// A thin loader profile names its parent directly. A self-contained one
    /// has no parent, so the version has to come out of its id: the legacy
    /// spelling is `1.20.1+Fabric0.15.11`, while the self-contained installer
    /// writes `1.20.1-fabric-0.15.11`. Reading the latter as a game version
    /// would ask every metadata service for a version that does not exist.
    pub fn base_version(&self) -> &str {
        if let Some(parent) = &self.inherits {
            return parent;
        }
        base_from_id(&self.id)
    }
}

/// The Minecraft version encoded in a loader profile's id.
///
/// Both spellings the installer has used are understood: `1.20.1+Fabric0.15.11`
/// and the self-contained `1.20.1-fabric-0.15.11`.
pub(crate) fn base_from_id(id: &str) -> &str {
    if let Some((mc, _)) = id.split_once('+') {
        return mc;
    }
    // The loader's display name is not part of the marker, but the id's
    // middle segment is the loader id the installer used.
    const MARKERS: [&str; 6] = [
        "-fabric-",
        "-ornithe-",
        "-forge-",
        "-neoforge-",
        "-quilt-",
        "-liteloader-",
    ];
    for marker in MARKERS {
        if let Some((mc, _)) = id.split_once(marker) {
            return mc;
        }
    }
    id
}

/// List every version under `<root>/versions`.
///
/// A directory without a readable `<id>/<id>.json` is still listed (`kind` `-`)
/// rather than hidden: an interrupted install is something the user should see,
/// not a silently empty list.
pub fn scan(root: &Path) -> Vec<LocalVersion> {
    let versions_dir = root.join("versions");
    let Ok(entries) = std::fs::read_dir(&versions_dir) else {
        return Vec::new();
    };

    let mut found: Vec<LocalVersion> = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let dir = entry.path();
        let Some(id) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let has_jar = dir.join(format!("{id}.jar")).is_file();
        found.push(match read_profile(&dir, &id) {
            Some(profile) => profile,
            None => LocalVersion {
                dir: id.clone(),
                id: id.clone(),
                kind: VersionKind::Unknown,
                java: None,
                inherits: None,
                loader: false,
                main_class: None,
                has_jar,
                release_time: None,
                has_profile: false,
                aot: has_aot_cache(&dir, &id),
            },
        });
    }

    // Newest first, then by id so the order is stable when releaseTime ties or
    // is missing (loader profiles have no releaseTime of their own).
    found.sort_by(|a, b| {
        b.release_time
            .cmp(&a.release_time)
            .then_with(|| a.id.cmp(&b.id))
    });

    found
}

/// Rename one installed version, folder first.
///
/// The directory name is the identity every path is built from, so a rename is
/// a directory rename plus the files that carry the same name: the profile JSON,
/// the client jar, the legacy agent and the AOT artifacts. Subdirectories are
/// game data (`mods`, `logs`, `saves`) and move with the directory untouched.
///
/// A loader profile's `inheritsFrom` names its parent's profile id, so when the
/// renamed profile's own `id` matches the folder, both that id and every child
/// pointing at it are rewritten to the new name. Otherwise the JSON is left
/// alone: a hand-written profile may deliberately disagree with its folder.
pub fn rename_version(root: &Path, from: &str, to: &str) -> Result<()> {
    let to = to.trim();
    if !crate::fsutil::is_plain_component(from) || !crate::fsutil::is_plain_component(to) {
        return Err(Error::invalid(t!("core_discover_001", to = to).to_string()));
    }
    if from == to {
        return Ok(());
    }

    let versions_dir = root.join("versions");
    let old_dir = versions_dir.join(from);
    let new_dir = versions_dir.join(to);
    if !old_dir.is_dir() {
        return Err(Error::missing(
            t!("core_discover_002", from = from).to_string(),
        ));
    }
    if new_dir.exists() {
        return Err(Error::busy(t!("core_discover_003", to = to).to_string()));
    }

    std::fs::rename(&old_dir, &new_dir).map_err(|error| {
        Error::io(
            t!(
                "core_discover_004",
                arg1 = old_dir.display(),
                arg2 = new_dir.display()
            )
            .to_string(),
            error,
        )
    })?;

    // Rename `<from>.<ext>` files. Roll the whole move back if one of them
    // cannot be renamed: a half-renamed profile is worse than a failed rename.
    let prefix = format!("{from}.");
    let mut renamed: Vec<(PathBuf, PathBuf)> = Vec::new();
    let entries = match std::fs::read_dir(&new_dir) {
        Ok(entries) => entries,
        Err(error) => {
            let _ = std::fs::rename(&new_dir, &old_dir);
            return Err(Error::io(
                t!("core_discover_005", arg1 = new_dir.display()).to_string(),
                error,
            ));
        }
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let Some(rest) = name.strip_prefix(&prefix) else {
            continue;
        };
        if rest.is_empty()
            || !entry
                .file_type()
                .map(|kind| kind.is_file())
                .unwrap_or(false)
        {
            continue;
        }
        let source = entry.path();
        let target = new_dir.join(format!("{to}.{rest}"));
        if target.exists() {
            rollback_renames(&renamed, &new_dir, &old_dir);
            return Err(Error::busy(
                t!("core_discover_006", arg1 = target.display()).to_string(),
            ));
        }
        if let Err(error) = std::fs::rename(&source, &target) {
            rollback_renames(&renamed, &new_dir, &old_dir);
            return Err(Error::io(
                t!(
                    "core_discover_007",
                    arg1 = source.display(),
                    arg2 = target.display()
                )
                .to_string(),
                error,
            ));
        }
        renamed.push((source, target));
    }

    // The profile's own id is what children inherit from. Only follow it when
    // the profile agreed with its folder; a hand-written id stays as written.
    let follows_folder = rewrite_profile(&new_dir, from, to)?;
    rewrite_aot_metadata(&new_dir, from, to)?;
    if follows_folder {
        rewrite_dependents(&versions_dir, &new_dir, from, to)?;
    }
    Ok(())
}

/// Undo the file renames made so far, then put the directory back.
fn rollback_renames(renamed: &[(PathBuf, PathBuf)], new_dir: &Path, old_dir: &Path) {
    for (source, target) in renamed.iter().rev() {
        let _ = std::fs::rename(target, source);
    }
    let _ = std::fs::rename(new_dir, old_dir);
}

/// Rewrite the profile's `id`/`jar` fields when they named the old folder.
///
/// Returns whether the profile's `id` was the folder name, i.e. whether other
/// profiles that inherit from it need updating too.
fn rewrite_profile(dir: &Path, from: &str, to: &str) -> Result<bool> {
    let path = dir.join(format!("{to}.json"));
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(false);
    };
    let mut profile: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| Error::invalid(t!("core_discover_008", error = error).to_string()))?;
    let Some(object) = profile.as_object_mut() else {
        return Ok(false);
    };

    let follows_folder = object.get("id").and_then(|id| id.as_str()) == Some(from);
    let mut changed = false;
    if follows_folder {
        object.insert("id".to_string(), serde_json::Value::String(to.to_string()));
        changed = true;
    }
    if object.get("jar").and_then(|jar| jar.as_str()) == Some(from) {
        object.insert("jar".to_string(), serde_json::Value::String(to.to_string()));
        changed = true;
    }
    if changed {
        let body = serde_json::to_vec_pretty(&profile)
            .map_err(|error| Error::internal(t!("core_discover_009", error = error).to_string()))?;
        crate::fsutil::write_atomic(&path, &body, false).map_err(|error| {
            Error::io(
                t!("core_discover_010", arg1 = path.display()).to_string(),
                error,
            )
        })?;
    }
    Ok(follows_folder)
}

/// Rename the jar/agent file names recorded in the AOT metadata, if any.
fn rewrite_aot_metadata(dir: &Path, from: &str, to: &str) -> Result<()> {
    let path = dir.join(format!("{to}.aot.json"));
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let mut meta: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| Error::invalid(t!("core_discover_011", error = error).to_string()))?;
    let prefix = format!("{from}.");
    let mut changed = false;
    if let Some(object) = meta.as_object_mut() {
        for key in ["unsigned_jar", "agent"] {
            let Some(name) = object.get(key).and_then(|value| value.as_str()) else {
                continue;
            };
            let Some(rest) = name.strip_prefix(&prefix) else {
                continue;
            };
            object.insert(
                key.to_string(),
                serde_json::Value::String(format!("{to}.{rest}")),
            );
            changed = true;
        }
    }
    if changed {
        let body = serde_json::to_vec_pretty(&meta)
            .map_err(|error| Error::internal(t!("core_discover_012", error = error).to_string()))?;
        crate::fsutil::write_atomic(&path, &body, false).map_err(|error| {
            Error::io(
                t!("core_discover_013", arg1 = path.display()).to_string(),
                error,
            )
        })?;
    }
    Ok(())
}

/// Point every profile that inherited from the renamed one at its new id.
fn rewrite_dependents(versions_dir: &Path, renamed_dir: &Path, from: &str, to: &str) -> Result<()> {
    let Ok(entries) = std::fs::read_dir(versions_dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // The renamed profile is already updated, and unlike the others its own
        // name no longer equals its old id.
        if path == renamed_dir {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let Some(dir) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let profile_path = path.join(format!("{dir}.json"));
        let Ok(text) = std::fs::read_to_string(&profile_path) else {
            continue;
        };
        let Ok(mut profile) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(object) = profile.as_object_mut() else {
            continue;
        };
        if object.get("inheritsFrom").and_then(|id| id.as_str()) != Some(from) {
            continue;
        }
        object.insert(
            "inheritsFrom".to_string(),
            serde_json::Value::String(to.to_string()),
        );
        let body = serde_json::to_vec_pretty(&profile)
            .map_err(|error| Error::internal(t!("core_discover_014", error = error).to_string()))?;
        crate::fsutil::write_atomic(&profile_path, &body, false).map_err(|error| {
            Error::io(
                t!("core_discover_015", arg1 = profile_path.display()).to_string(),
                error,
            )
        })?;
    }
    Ok(())
}

/// Read `<dir>/<id>.json` into a [`LocalVersion`], or `None` if it is unreadable.
fn read_profile(dir: &Path, id: &str) -> Option<LocalVersion> {
    let profile = crate::profile::read_in(dir, id)?;
    Some(LocalVersion {
        dir: id.to_string(),
        id: profile.id.unwrap_or_else(|| id.to_string()),
        kind: profile.kind.unwrap_or_default(),
        java: profile.java,
        inherits: profile.inherits,
        loader: profile.loader,
        main_class: profile.main_class,
        has_jar: dir.join(format!("{id}.jar")).is_file(),
        release_time: profile.release_time,
        has_profile: true,
        aot: has_aot_cache(dir, id),
    })
}

/// A trained version has both the cache and the metadata naming its JVM.
fn has_aot_cache(dir: &Path, id: &str) -> bool {
    dir.join(format!("{id}.aot")).is_file() && dir.join(format!("{id}.aot.json")).is_file()
}

/// Pretty-print a byte count for the details pane.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Total size of a directory tree, best effort (0 on any error).
pub fn dir_size(path: &Path) -> u64 {
    fn walk(dir: &Path, total: &mut u64) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            // `entry.metadata()` follows symlinks: a self-referential link would
            // recurse forever, and a link to another tree would report bytes this
            // version does not own. `file_type` does not follow.
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                walk(&entry.path(), total);
            } else if file_type.is_file() {
                if let Ok(meta) = entry.metadata() {
                    *total += meta.len();
                }
            }
        }
    }
    let mut total = 0;
    walk(path, &mut total);
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, id: &str, json: &str) {
        let vdir = dir.join("versions").join(id);
        std::fs::create_dir_all(&vdir).unwrap();
        std::fs::write(vdir.join(format!("{id}.json")), json).unwrap();
    }

    #[test]
    fn scan_lists_vanilla_and_loader_profiles_newest_first() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            root,
            "1.8.9",
            r#"{"id":"1.8.9","type":"release","releaseTime":"2015-12-03T10:00:00+00:00",
                "javaVersion":{"majorVersion":8},"mainClass":"net.minecraft.client.main.Main"}"#,
        );
        write(
            root,
            "1.20.1+Fabric0.15.11",
            r#"{"id":"1.20.1+Fabric0.15.11","inheritsFrom":"1.20.1",
                "javaVersion":{"majorVersion":17},"mainClass":"net.fabricmc.loader.impl.launch.knot.KnotClient"}"#,
        );
        std::fs::write(
            root.join("versions/1.8.9/1.8.9.jar"),
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00",
        )
        .unwrap();

        let versions = scan(root);
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].id, "1.8.9", "releaseTime sorts first");
        assert_eq!(versions[0].java, Some(8));
        assert!(versions[0].has_jar);
        assert!(versions[1].id.contains('+'));
        assert_eq!(versions[1].base_version(), "1.20.1");
        assert!(!versions[1].has_jar);
    }

    #[test]
    fn a_loader_profile_is_marked_as_one() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(root, "1.20.1", r#"{"id":"1.20.1","type":"release"}"#);
        // Older install: a thin profile that inherits from the vanilla version.
        write(
            root,
            "1.20.1-fabric-0.15.11",
            r#"{"id":"1.20.1-fabric-0.15.11","inheritsFrom":"1.20.1"}"#,
        );
        // Self-contained install: no parent, a marker instead, and its own jar.
        write(
            root,
            "1.20.1-forge-47.2.0",
            r#"{"id":"1.20.1-forge-47.2.0","mdtLoader":{"id":"forge","version":"47.2.0"}}"#,
        );
        std::fs::write(
            root.join("versions/1.20.1-forge-47.2.0/1.20.1-forge-47.2.0.jar"),
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00",
        )
        .unwrap();

        let versions = scan(root);
        let by_id = |id: &str| versions.iter().find(|v| v.id == id).unwrap();
        assert_eq!(by_id("1.20.1-forge-47.2.0").base_version(), "1.20.1");
        assert!(by_id("1.20.1-fabric-0.15.11").loader);
        assert!(by_id("1.20.1-forge-47.2.0").loader);
        assert!(by_id("1.20.1-forge-47.2.0").has_jar);
        assert!(!by_id("1.20.1").loader, "vanilla stays vanilla");
    }

    #[test]
    fn scan_survives_a_broken_profile_and_an_empty_root() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("versions/half-installed")).unwrap();
        let versions = scan(tmp.path());
        assert_eq!(versions.len(), 1);
        assert_eq!(
            versions[0].kind,
            VersionKind::Unknown,
            "unreadable profile is still listed"
        );
        assert!(!versions[0].has_profile, "and it is marked unlaunchable");

        assert!(scan(&tmp.path().join("nowhere")).is_empty());
    }

    #[test]
    fn a_profile_id_may_differ_from_its_directory_but_paths_follow_the_directory() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            tmp.path(),
            "dir-name",
            r#"{"id":"real-id","type":"release"}"#,
        );
        let versions = scan(tmp.path());
        // The JSON id is what the UI shows and what `inheritsFrom` names…
        assert_eq!(versions[0].id, "real-id");
        // …but the directory is the only name that resolves on disk, so every
        // launch, uninstall and cleanup path is built from it.
        assert_eq!(versions[0].dir, "dir-name");
        assert!(tmp.path().join("versions").join(&versions[0].dir).is_dir());
    }

    #[test]
    fn sizes_are_human_readable() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(2048), "2.0 KiB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MiB");
    }

    #[test]
    fn a_trained_aot_cache_marks_the_version() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "26.1", r#"{"id":"26.1","type":"release"}"#);
        write(tmp.path(), "26.2", r#"{"id":"26.2","type":"release"}"#);
        let trained = tmp.path().join("versions").join("26.1");
        std::fs::write(trained.join("26.1.aot"), b"cache").unwrap();
        std::fs::write(
            trained.join("26.1.aot.json"),
            r#"{"java_major":28,"java_version":"28","unsigned_jar":"26.1.jar","agent":"26.1.aot-agent.jar"}"#,
        )
        .unwrap();

        let versions = scan(tmp.path());
        let find = |id: &str| versions.iter().find(|v| v.id == id).unwrap();
        assert!(find("26.1").aot);
        assert!(!find("26.2").aot, "a profile without a cache is not AOT");
    }

    #[cfg(unix)]
    #[test]
    fn directory_size_does_not_follow_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("real.bin"), vec![b'x'; 7]).unwrap();
        // A link back to the directory itself must not be walked forever, and a
        // link outside the tree must not make us count somebody else's bytes.
        std::os::unix::fs::symlink(".", tmp.path().join("loop")).unwrap();
        std::os::unix::fs::symlink("/", tmp.path().join("outside")).unwrap();
        assert_eq!(dir_size(tmp.path()), 7);
    }
}
