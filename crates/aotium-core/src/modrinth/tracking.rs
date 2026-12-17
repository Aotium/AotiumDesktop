use super::*;

// ---- installed-file tracking ---------------------------------------------

/// A jar the launcher put in `mods/`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedMod {
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub version_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub version_number: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub sha1: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Sidecar {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    mods: Vec<TrackedMod>,
}

/// `<instance>/mods/.aotium-mods.json`.
pub fn sidecar_path(version_dir: &Path) -> PathBuf {
    version_dir.join("mods").join(".aotium-mods.json")
}

/// Mods the launcher owns in this instance. An unreadable sidecar is treated as
/// empty rather than failing the page; the jars are still on disk and the next
/// install starts a fresh record.
pub fn installed(version_dir: &Path) -> Vec<TrackedMod> {
    read_sidecar(version_dir).mods
}

fn read_sidecar(version_dir: &Path) -> Sidecar {
    let text = match std::fs::read_to_string(sidecar_path(version_dir)) {
        Ok(text) => text,
        Err(_) => return Sidecar::default(),
    };
    let mut sidecar: Sidecar = serde_json::from_str(&text).unwrap_or_default();
    if sidecar.version > SIDECAR_VERSION {
        return Sidecar::default();
    }
    sidecar
        .mods
        .retain(|entry| safe_file_name(&entry.filename).is_some());
    sidecar
}

pub(super) fn write_sidecar(version_dir: &Path, mods: &[TrackedMod]) -> Result<()> {
    let path = sidecar_path(version_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            Error::io(
                t!("core_modrinth_tracking_001", arg1 = parent.display()).to_string(),
                error,
            )
        })?;
    }
    let sidecar = Sidecar {
        version: SIDECAR_VERSION,
        mods: mods.to_vec(),
    };
    let body = serde_json::to_vec_pretty(&sidecar).map_err(|error| {
        Error::internal(t!("core_modrinth_tracking_002", error = error).to_string())
    })?;
    crate::fsutil::write_atomic(&path, &body, false).map_err(|error| {
        Error::io(
            t!("core_modrinth_tracking_003", arg1 = path.display()).to_string(),
            error,
        )
    })
}

/// Remove one launcher-owned jar and its sidecar entry.
///
/// Only entries in the sidecar are candidates: a jar the player added by hand
/// is not ours to delete, even if the caller knows its name.
pub fn remove_tracked(version_dir: &Path, filename: &str) -> Result<()> {
    let Some(name) = safe_file_name(filename) else {
        return Err(Error::invalid(
            t!("core_modrinth_tracking_004", filename = filename).to_string(),
        ));
    };
    let mut sidecar = read_sidecar(version_dir);
    let Some(index) = sidecar.mods.iter().position(|entry| entry.filename == name) else {
        return Ok(());
    };
    let path = version_dir.join("mods").join(&name);
    if path.is_file() {
        std::fs::remove_file(&path).map_err(|error| {
            Error::io(
                t!("core_modrinth_tracking_005", arg1 = path.display()).to_string(),
                error,
            )
        })?;
    }
    sidecar.mods.remove(index);
    write_sidecar(version_dir, &sidecar.mods)
}

/// A filename that can only name one file directly under `mods/`.
pub(super) fn safe_file_name(filename: &str) -> Option<String> {
    if filename.is_empty()
        || filename == "."
        || filename == ".."
        || filename.contains(['/', '\\', '\0'])
    {
        return None;
    }
    Some(filename.to_string())
}
