use super::*;

/// An ordinary loader instance moved out of the way while a pack is staged.
pub(super) struct PreservedInstance {
    backup: PathBuf,
    original: PathBuf,
}

/// Move an existing `<mc>-fabric-<loader>` instance out of the pack's staging
/// path. The pack installer must create a fresh profile there, then rename it
/// to the pack id and put the ordinary instance back.
pub(super) fn preserve_instance(
    root: &std::path::Path,
    standard_id: &str,
) -> Result<Option<PreservedInstance>> {
    let original = root.join("versions").join(standard_id);
    if !original.is_dir() {
        return Ok(None);
    }
    let staging = root.join(".aotium-staging");
    std::fs::create_dir_all(&staging).map_err(|error| {
        Error::io(
            t!("core_install_pack_001", arg1 = staging.display()).to_string(),
            error,
        )
    })?;
    let mut backup = staging.join(standard_id);
    let mut suffix = 2;
    while backup.exists() {
        backup = staging.join(format!("{standard_id}-{suffix}"));
        suffix += 1;
    }
    std::fs::rename(&original, &backup).map_err(|error| {
        Error::io(
            t!(
                "core_install_pack_002",
                arg1 = original.display(),
                arg2 = backup.display()
            )
            .to_string(),
            error,
        )
    })?;
    Ok(Some(PreservedInstance { backup, original }))
}

/// Put the preserved instance back, removing a partial loader profile first.
pub(super) fn restore_instance(preserved: Option<PreservedInstance>) -> Result<()> {
    let Some(preserved) = preserved else {
        return Ok(());
    };
    if preserved.original.exists() {
        std::fs::remove_dir_all(&preserved.original).map_err(|error| {
            Error::io(
                t!("core_install_pack_003", arg1 = preserved.original.display()).to_string(),
                error,
            )
        })?;
    }
    std::fs::rename(&preserved.backup, &preserved.original).map_err(|error| {
        Error::io(
            t!(
                "core_install_pack_004",
                arg1 = preserved.original.display(),
                arg2 = preserved.backup.display()
            )
            .to_string(),
            error,
        )
    })
}

/// Move MDT's generated loader profile to the pack's own instance directory.
///
/// `plan_loader` names a profile `<mc>-fabric-<loader>` and writes it before a
/// download starts. Two packs on the same Minecraft/Fabric combination would
/// otherwise share one directory, so the plan's id, every planned path and the
/// profile JSON are rewritten together.
pub(super) fn rename_plan(
    plan: &mut mdt::plan::DownloadPlan,
    root: &std::path::Path,
    new_id: &str,
) -> Result<()> {
    let old_id = plan.id.clone();
    if old_id == new_id {
        return Ok(());
    }
    let old_dir = root.join("versions").join(&old_id);
    let new_dir = root.join("versions").join(new_id);
    if new_dir.exists() {
        return Err(Error::busy(
            t!("core_install_pack_005", arg1 = new_dir.display()).to_string(),
        ));
    }
    std::fs::rename(&old_dir, &new_dir).map_err(|error| {
        Error::io(
            t!(
                "core_install_pack_006",
                arg1 = old_dir.display(),
                arg2 = new_dir.display()
            )
            .to_string(),
            error,
        )
    })?;

    let old_json = new_dir.join(format!("{old_id}.json"));
    let new_json = new_dir.join(format!("{new_id}.json"));
    let text = std::fs::read_to_string(&old_json).map_err(|error| {
        Error::io(
            t!("core_install_pack_007", arg1 = old_json.display()).to_string(),
            error,
        )
    })?;
    let mut profile: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| Error::invalid(t!("core_install_pack_008", error = error).to_string()))?;
    if let Some(object) = profile.as_object_mut() {
        object.insert(
            "id".to_string(),
            serde_json::Value::String(new_id.to_string()),
        );
        if object.get("jar").and_then(|value| value.as_str()) == Some(old_id.as_str()) {
            object.insert(
                "jar".to_string(),
                serde_json::Value::String(new_id.to_string()),
            );
        }
        if object.get("inheritsFrom").and_then(|value| value.as_str()) == Some(old_id.as_str()) {
            object.remove("inheritsFrom");
        }
    }
    let body = serde_json::to_vec_pretty(&profile)
        .map_err(|error| Error::internal(t!("core_install_pack_009", error = error).to_string()))?;
    crate::fsutil::write_atomic(&new_json, &body, false).map_err(|error| {
        Error::io(
            t!("core_install_pack_010", arg1 = new_json.display()).to_string(),
            error,
        )
    })?;
    if old_json != new_json {
        let _ = std::fs::remove_file(&old_json);
    }

    let old_prefix = PathBuf::from("versions").join(&old_id);
    let new_prefix = PathBuf::from("versions").join(new_id);
    let old_jar = format!("{old_id}.jar");
    let new_jar = format!("{new_id}.jar");
    for entry in &mut plan.entries {
        if let Ok(rest) = entry.path.strip_prefix(&old_prefix) {
            entry.path = if rest == std::path::Path::new(&old_jar) {
                new_prefix.join(&new_jar)
            } else {
                new_prefix.join(rest)
            };
        }
    }
    for extraction in &mut plan.extractions {
        if let Ok(rest) = extraction.jar.strip_prefix(&old_prefix) {
            extraction.jar = new_prefix.join(rest);
        }
        if let Ok(rest) = extraction.into.strip_prefix(&old_prefix) {
            extraction.into = new_prefix.join(rest);
        }
        // The extraction target is a directory *named* after the version it was
        // downloaded as (`1.12.2-natives`), so the prefix rewrite above leaves
        // the old id in the folder name while the launch looks for
        // `<instance>-natives`. Rename it, both on disk and in the plan.
        let old_natives = format!("{old_id}-natives");
        if extraction.into.file_name().and_then(|name| name.to_str()) == Some(&old_natives) {
            let renamed = extraction.into.with_file_name(format!("{new_id}-natives"));
            // The plan's paths are relative to the game root.
            let (from, to) = (root.join(&extraction.into), root.join(&renamed));
            if from.is_dir() && !to.exists() {
                std::fs::rename(&from, &to).map_err(|error| {
                    Error::io(
                        t!(
                            "core_install_pack_011",
                            arg1 = from.display(),
                            arg2 = to.display()
                        )
                        .to_string(),
                        error,
                    )
                })?;
            }
            extraction.into = renamed;
        }
    }
    plan.id = new_id.to_string();
    Ok(())
}

/// Add every file a `.mrpack` lists to the same aria2 plan as the game files.
pub(super) fn add_pack_files(
    plan: &mut mdt::plan::DownloadPlan,
    pack: &crate::modpack::Pack,
) -> usize {
    let prefix = PathBuf::from("versions").join(&plan.id);
    let mut added = 0;
    for file in &pack.files {
        let path = prefix.join(&file.path);
        if plan.entries.iter().any(|entry| entry.path == path) {
            continue;
        }
        plan.entries.push(mdt::plan::PlanEntry {
            url: file.url.clone(),
            path,
            size: file.size,
            sha1: file.sha1.clone(),
        });
        added += 1;
    }
    added
}

/// Write `overrides/` and `client-overrides/` after the download verified.
pub(super) fn install_overrides(
    root: &std::path::Path,
    instance: &str,
    pack: &crate::modpack::Pack,
) -> Result<usize> {
    let dir = root.join("versions").join(instance);
    for file in &pack.overrides {
        let target = dir.join(&file.path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                Error::io(
                    t!("core_install_pack_012", arg1 = parent.display()).to_string(),
                    error,
                )
            })?;
        }
        std::fs::write(&target, &file.data).map_err(|error| {
            Error::io(
                t!("core_install_pack_013", arg1 = target.display()).to_string(),
                error,
            )
        })?;
        if target
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("jar"))
        {
            let _ = crate::jar::normalize_at(&target)?;
        }
    }
    Ok(pack.overrides.len())
}

/// Append a jar to `<install>/mods/`, unless the same path is already planned.
///
/// The install's own game directory is its version directory, so `mods/` sits
/// next to the version JSON and no other install can see it.
pub(super) fn push_mod(plan: &mut mdt::plan::DownloadPlan, file: ModFile) -> bool {
    let path = PathBuf::from("versions")
        .join(&plan.id)
        .join("mods")
        .join(&file.name);
    if plan.entries.iter().any(|existing| existing.path == path) {
        return false;
    }
    plan.entries.push(mdt::plan::PlanEntry {
        url: file.url,
        path,
        size: file.size,
        sha1: file.sha1,
    });
    true
}

/// Drop the entries whose destination already holds the right file.
///
/// Returns how many were dropped. This is not an optimization for a re-install of
/// the same version: `libraries/` and `assets/` live in the game root, so every
/// install of the same Minecraft version — the vanilla one and each loader on top
/// of it — names the same files. Downloading them again would cost the full size
/// of the game for nothing.
pub(super) fn drop_present(plan: &mut mdt::plan::DownloadPlan, root: &std::path::Path) -> usize {
    let records = crate::repair::installed_jars(root);
    let before = plan.entries.len();
    plan.entries
        .retain(|entry| !already_present(root, entry, &records));
    before - plan.entries.len()
}

/// Whether `entry`'s destination is already the file the entry describes.
///
/// The plan's hash answers for assets and indexes, and for a jar nothing has
/// touched. A jar that an install normalized (signature and sealing stripped) or
/// remapped deliberately no longer hashes to Mojang's value, so the final hash
/// that install recorded in `.aotium-integrity.json` is the only thing that can
/// prove it — the same record a repair uses.
fn already_present(
    root: &std::path::Path,
    entry: &mdt::plan::PlanEntry,
    records: &std::collections::BTreeMap<String, crate::repair::FileState>,
) -> bool {
    let path = root.join(&entry.path);
    let Ok(metadata) = std::fs::metadata(&path) else {
        return false;
    };
    // An empty file is a truncated download, not a finished one.
    if !metadata.is_file() || metadata.len() == 0 {
        return false;
    }
    if crate::repair::is_jar(&entry.path) {
        if let Some(record) = records.get(&crate::repair::state_key(&entry.path)) {
            return crate::repair::matches_record(&path, record);
        }
    }
    crate::repair::matches_plan(&path, entry)
}
