//! Modrinth modpacks (`.mrpack`) for Fabric instances.
//!
//! A pack is a ZIP with `modrinth.index.json`, a list of files to download and
//! two override trees. Only Fabric is accepted: a Forge, NeoForge or Quilt pack
//! is rejected with the loader it asked for, never silently installed as
//! something else. Search and version lists apply the same rule before a pack
//! is ever shown, so an unsupported pack is not a row that only fails later.
//!
//! Installation reuses the normal version installer: the pack's Minecraft and
//! Fabric versions become the base profile, pack files are added to the same
//! aria2 list, and overrides are written after the download has been verified.
//! The finished instance keeps a small `.aotium-pack.json` beside its profile so
//! exporting it does not have to guess the pack name or its dependencies.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::install::{self, InstallEvent, Source};

/// The index every `.mrpack` carries.
pub const INDEX: &str = "modrinth.index.json";
/// The exported pack's metadata, kept beside the instance profile.
pub const METADATA: &str = ".aotium-pack.json";
const OVERRIDES: &str = "overrides/";
const CLIENT_OVERRIDES: &str = "client-overrides/";
const MAX_INDEX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_OVERRIDE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PACK_BYTES: u64 = 512 * 1024 * 1024;

/// One file listed in `modrinth.index.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackFile {
    /// Path relative to the instance directory (`mods/foo.jar`, `config/…`).
    pub path: PathBuf,
    pub url: String,
    pub size: u64,
    pub sha1: Option<String>,
}

/// A file from `overrides/` or `client-overrides/`, already read into memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverrideFile {
    pub path: PathBuf,
    pub data: Vec<u8>,
}

/// A parsed pack, ready to hand to the installer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pack {
    pub name: String,
    pub version_id: String,
    pub summary: String,
    pub minecraft: String,
    pub fabric_loader: String,
    pub files: Vec<PackFile>,
    pub overrides: Vec<OverrideFile>,
}

/// The sidecar written for an installed pack.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PackMetadata {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version_id: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub minecraft: String,
    #[serde(default)]
    pub fabric_loader: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIndex {
    format_version: u32,
    game: String,
    version_id: String,
    name: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    files: Vec<RawFile>,
    #[serde(default)]
    dependencies: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFile {
    path: String,
    #[serde(default)]
    hashes: RawHashes,
    #[serde(default)]
    env: Option<RawEnv>,
    #[serde(default)]
    downloads: Vec<String>,
    #[serde(default)]
    file_size: u64,
}

#[derive(Debug, Default, Deserialize)]
struct RawHashes {
    #[serde(default)]
    sha1: Option<String>,
    #[serde(default)]
    sha512: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RawEnv {
    #[serde(default)]
    client: Option<String>,
}

/// Parse one `.mrpack` from disk.
pub fn read_path(path: &Path) -> Result<Pack> {
    let file = File::open(path).map_err(|error| {
        Error::io(
            t!("core_modpack_001", arg1 = path.display()).to_string(),
            error,
        )
    })?;
    let mut archive = zip::ZipArchive::new(std::io::BufReader::new(file))
        .map_err(|error| Error::invalid(t!("core_modpack_002", error = error).to_string()))?;

    let index = {
        let mut entry = archive
            .by_name(INDEX)
            .map_err(|_| Error::invalid(t!("core_modpack_003", INDEX = INDEX).to_string()))?;
        if entry.size() > MAX_INDEX_BYTES {
            return Err(Error::invalid(t!("core_modpack_004").to_string()));
        }
        let mut text = String::new();
        entry
            .read_to_string(&mut text)
            .map_err(|error| Error::io(t!("core_modpack_005").to_string(), error))?;
        text
    };
    let mut pack = parse_index(&index)?;

    let mut override_bytes = 0u64;
    // `client-overrides/` wins over `overrides/`, regardless of ZIP order.
    let mut overrides: BTreeMap<PathBuf, (u8, Vec<u8>)> = BTreeMap::new();
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| Error::invalid(t!("core_modpack_006", error = error).to_string()))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry
            .name()
            .map_err(|error| Error::invalid(t!("core_modpack_007", error = error).to_string()))?
            .to_string();
        let (priority, relative) = if let Some(relative) = name.strip_prefix(CLIENT_OVERRIDES) {
            (1, relative)
        } else if let Some(relative) = name.strip_prefix(OVERRIDES) {
            (0, relative)
        } else {
            continue;
        };
        let path = safe_relative(relative)?;
        override_bytes = override_bytes.saturating_add(entry.size());
        if override_bytes > MAX_OVERRIDE_BYTES {
            return Err(Error::invalid(t!("core_modpack_008").to_string()));
        }
        let mut data = Vec::with_capacity(entry.size().min(MAX_OVERRIDE_BYTES) as usize);
        entry.read_to_end(&mut data).map_err(|error| {
            Error::io(
                t!("core_modpack_009", relative = relative).to_string(),
                error,
            )
        })?;
        match overrides.get(&path) {
            Some((existing, _)) if *existing > priority => {}
            _ => {
                overrides.insert(path, (priority, data));
            }
        }
    }
    pack.overrides = overrides
        .into_iter()
        .map(|(path, (_, data))| OverrideFile { path, data })
        .collect();
    Ok(pack)
}

/// Parse the index alone. Public for tests and for previewing a pack.
pub fn parse_index(text: &str) -> Result<Pack> {
    let raw: RawIndex = serde_json::from_str(text)
        .map_err(|error| Error::invalid(t!("core_modpack_010", error = error).to_string()))?;
    if raw.format_version != 1 {
        return Err(Error::invalid(
            t!("core_modpack_011", arg1 = raw.format_version).to_string(),
        ));
    }
    if raw.game != "minecraft" {
        return Err(Error::invalid(
            t!("core_modpack_012", arg1 = raw.game).to_string(),
        ));
    }
    let (minecraft, fabric_loader) = pack_dependencies(&raw.dependencies)?;

    let mut files = Vec::new();
    for file in raw.files {
        if !client_installs(file.env.as_ref()) {
            continue;
        }
        let path = safe_relative(&file.path)?;
        let Some(url) = file
            .downloads
            .into_iter()
            .find(|url| url.starts_with("https://") || url.starts_with("http://"))
        else {
            return Err(Error::invalid(
                t!("core_modpack_013", arg1 = path.display()).to_string(),
            ));
        };
        files.push(PackFile {
            path,
            url,
            size: file.file_size,
            sha1: file.hashes.sha1.filter(|hash| is_hex(hash, 40)),
        });
        let _ = file.hashes.sha512;
    }

    Ok(Pack {
        name: raw.name,
        version_id: raw.version_id,
        summary: raw.summary,
        minecraft,
        fabric_loader,
        files,
        overrides: Vec::new(),
    })
}

fn pack_dependencies(dependencies: &BTreeMap<String, String>) -> Result<(String, String)> {
    let minecraft = dependencies
        .get("minecraft")
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| Error::invalid(t!("core_modpack_014").to_string()))?
        .clone();
    let mut unsupported = Vec::new();
    for key in dependencies.keys() {
        if !matches!(key.as_str(), "minecraft" | "fabric-loader") {
            unsupported.push(key.clone());
        }
    }
    if !unsupported.is_empty() {
        return Err(Error::invalid(
            t!("core_modpack_015", arg1 = unsupported.join(", ")).to_string(),
        ));
    }
    let fabric_loader = dependencies
        .get("fabric-loader")
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| Error::invalid(t!("core_modpack_016").to_string()))?
        .clone();
    Ok((minecraft, fabric_loader))
}

fn client_installs(env: Option<&RawEnv>) -> bool {
    !matches!(
        env.and_then(|env| env.client.as_deref()),
        Some("unsupported")
    )
}

fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Reject absolute paths, `..`, empty components and Windows drive tricks.
fn safe_relative(raw: &str) -> Result<PathBuf> {
    if raw.is_empty() || raw.contains('\0') || raw.contains('\\') {
        return Err(Error::invalid(
            t!("core_modpack_017", raw = raw).to_string(),
        ));
    }
    let mut path = PathBuf::new();
    for part in raw.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains(':') {
            return Err(Error::invalid(
                t!("core_modpack_018", raw = raw).to_string(),
            ));
        }
        path.push(part);
    }
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err(Error::invalid(
            t!("core_modpack_019", raw = raw).to_string(),
        ));
    }
    Ok(path)
}

/// Download one pack file and install it. `cache` receives the `.mrpack` itself.
#[allow(clippy::too_many_arguments)]
pub fn spawn_install_url(
    root: PathBuf,
    deps: PathBuf,
    list_dir: Option<PathBuf>,
    source: Source,
    cache: PathBuf,
    version: crate::modrinth::Version,
    title: String,
) -> Receiver<InstallEvent> {
    crate::task::spawn_reporter(
        "aotium-modpack-install",
        |error| InstallEvent::Failed(error.user_message()),
        move |sender| {
            let Some(file) = version.pack_file().cloned() else {
                return Err(Error::invalid(t!("core_modpack_020").to_string()));
            };
            let _ = sender.send(InstallEvent::Log(
                t!(
                    "core_modpack_021",
                    arg1 = file.filename,
                    arg2 = crate::discover::human_size(file.size)
                )
                .to_string(),
            ));
            let path = cache.join(format!("{}.mrpack", safe_file_stem(&version.id)));
            std::fs::create_dir_all(&cache).map_err(|error| {
                Error::io(
                    t!("core_modpack_022", arg1 = cache.display()).to_string(),
                    error,
                )
            })?;
            download_pack(&file, &path)?;
            let pack = read_path(&path)?;
            let instance_id = unique_instance_id(&root, &instance_base(&pack, &title));
            let _ = sender.send(InstallEvent::Log(
                t!(
                    "core_modpack_023",
                    arg1 = pack.name,
                    arg2 = pack.minecraft,
                    arg3 = pack.fabric_loader
                )
                .to_string(),
            ));
            forward(
                install::spawn_install_pack(root, deps, list_dir, source, pack, instance_id),
                sender,
            );
            Ok(())
        },
    )
}

/// Import a local `.mrpack` and install it.
pub fn spawn_install_file(
    root: PathBuf,
    deps: PathBuf,
    list_dir: Option<PathBuf>,
    source: Source,
    path: PathBuf,
) -> Receiver<InstallEvent> {
    crate::task::spawn_reporter(
        "aotium-modpack-import",
        |error| InstallEvent::Failed(error.user_message()),
        move |sender| {
            let pack = read_path(&path)?;
            let fallback = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_string)
                .unwrap_or_else(|| t!("core_modpack_024").to_string());
            let instance_id = unique_instance_id(&root, &instance_base(&pack, &fallback));
            let _ = sender.send(InstallEvent::Log(
                t!(
                    "core_modpack_025",
                    arg1 = pack.name,
                    arg2 = pack.minecraft,
                    arg3 = pack.fabric_loader
                )
                .to_string(),
            ));
            forward(
                install::spawn_install_pack(root, deps, list_dir, source, pack, instance_id),
                sender,
            );
            Ok(())
        },
    )
}

fn forward(receiver: Receiver<InstallEvent>, sender: Sender<InstallEvent>) {
    while let Ok(event) = receiver.recv() {
        let terminal = matches!(
            event,
            InstallEvent::Finished { .. } | InstallEvent::Failed(_)
        );
        let _ = sender.send(event);
        if terminal {
            break;
        }
    }
}

fn download_pack(file: &crate::modrinth::File, path: &Path) -> Result<()> {
    if file.size > MAX_PACK_BYTES {
        return Err(Error::invalid(t!("core_modpack_026").to_string()));
    }
    let client = crate::http::blocking_client(Duration::from_secs(600))?;
    let response = client
        .get(&file.url)
        .send()
        .map_err(|error| Error::network(t!("core_modpack_027", error = error).to_string()))?;
    if !response.status().is_success() {
        return Err(Error::network(
            t!("core_modpack_028", arg1 = response.status()).to_string(),
        ));
    }
    let bytes = response
        .bytes()
        .map_err(|error| Error::network(t!("core_modpack_029", error = error).to_string()))?;
    if bytes.len() as u64 > MAX_PACK_BYTES {
        return Err(Error::invalid(t!("core_modpack_030").to_string()));
    }
    if let Some(expected) = file.hashes.sha1.as_deref() {
        use sha1::Digest as _;
        let actual = hex::encode(sha1::Sha1::digest(&bytes));
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(Error::network(t!("core_modpack_031").to_string()));
        }
    }
    if let Some(expected) = file.hashes.sha512.as_deref() {
        use sha2::Digest as _;
        let actual = hex::encode(sha2::Sha512::digest(&bytes));
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(Error::network(t!("core_modpack_032").to_string()));
        }
    }
    crate::fsutil::write_atomic(path, &bytes, false).map_err(|error| {
        Error::io(
            t!("core_modpack_033", arg1 = path.display()).to_string(),
            error,
        )
    })
}

fn safe_file_stem(value: &str) -> String {
    let mut out = String::new();
    for character in value.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
            out.push(character);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "modpack".to_string()
    } else {
        out.chars().take(64).collect()
    }
}

fn instance_base(pack: &Pack, fallback: &str) -> String {
    let name = if pack.name.trim().is_empty() {
        fallback
    } else {
        &pack.name
    };
    format!(
        "pack-{}-{}",
        safe_file_stem(name),
        safe_file_stem(&pack.version_id)
    )
}

/// Pick a free `versions/<dir>` name without touching an existing instance.
fn unique_instance_id(root: &Path, base: &str) -> String {
    let versions = root.join("versions");
    let mut candidate = base.to_string();
    let mut suffix = 2;
    while versions.join(&candidate).exists() {
        candidate = format!("{base}-{suffix}");
        suffix += 1;
    }
    candidate
}

/// The sidecar of an installed pack, when there is one.
pub fn installed_metadata(version_dir: &Path) -> Option<PackMetadata> {
    let text = std::fs::read_to_string(version_dir.join(METADATA)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Write the sidecar used by export.
pub fn write_metadata(root: &Path, instance: &str, pack: &Pack) -> Result<()> {
    let metadata = PackMetadata {
        name: pack.name.clone(),
        version_id: pack.version_id.clone(),
        summary: pack.summary.clone(),
        minecraft: pack.minecraft.clone(),
        fabric_loader: pack.fabric_loader.clone(),
    };
    let path = root.join("versions").join(instance).join(METADATA);
    let body = serde_json::to_vec_pretty(&metadata)
        .map_err(|error| Error::internal(t!("core_modpack_034", error = error).to_string()))?;
    crate::fsutil::write_atomic(&path, &body, false).map_err(|error| {
        Error::io(
            t!("core_modpack_035", arg1 = path.display()).to_string(),
            error,
        )
    })
}

// ---- export --------------------------------------------------------------

/// Reports from an export worker.
#[derive(Debug)]
pub enum ExportEvent {
    Finished { path: PathBuf, files: usize },
    Failed(String),
}

/// Export one installed Fabric instance as a self-contained `.mrpack`.
///
/// Files are placed in `overrides/`; the original download URLs are not known
/// for jars that were installed by hand, so the index lists no downloads. The
/// result installs offline and keeps every config, resource pack and mod.
pub fn spawn_export(root: PathBuf, instance: String, path: PathBuf) -> Receiver<ExportEvent> {
    crate::task::spawn_reporter(
        "aotium-modpack-export",
        |error| ExportEvent::Failed(error.user_message()),
        move |sender| {
            // Export reads the instance while an install or cleanup could be
            // rewriting it; share the same reader lock as a launch.
            let _maintenance = crate::task::read();
            let files = export_instance(&root, &instance, &path)?;
            let _ = sender.send(ExportEvent::Finished { path, files });
            Ok(())
        },
    )
}

fn export_instance(root: &Path, instance: &str, output: &Path) -> Result<usize> {
    let version_dir = root.join("versions").join(instance);
    if !version_dir.is_dir() {
        return Err(Error::missing(
            t!("core_modpack_036", arg1 = version_dir.display()).to_string(),
        ));
    }
    let metadata =
        read_metadata(&version_dir).unwrap_or_else(|| derive_metadata(&version_dir, instance));
    let metadata = metadata?;
    if metadata.minecraft.is_empty() || metadata.fabric_loader.is_empty() {
        return Err(Error::invalid(t!("core_modpack_037").to_string()));
    }

    let index = serde_json::json!({
        "formatVersion": 1,
        "game": "minecraft",
        "versionId": if metadata.version_id.is_empty() { instance } else { &metadata.version_id },
        "name": if metadata.name.is_empty() { instance } else { &metadata.name },
        "summary": metadata.summary,
        "files": [],
        "dependencies": {
            "minecraft": metadata.minecraft,
            "fabric-loader": metadata.fabric_loader,
        }
    });
    let index = serde_json::to_vec_pretty(&index)
        .map_err(|error| Error::internal(t!("core_modpack_038", error = error).to_string()))?;

    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            Error::io(
                t!("core_modpack_039", arg1 = parent.display()).to_string(),
                error,
            )
        })?;
    }
    let file = File::create(output).map_err(|error| {
        Error::io(
            t!("core_modpack_040", arg1 = output.display()).to_string(),
            error,
        )
    })?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file(INDEX, options).map_err(|error| {
        Error::io(
            t!("core_modpack_041").to_string(),
            std::io::Error::other(error),
        )
    })?;
    zip.write_all(&index).map_err(|error| {
        Error::io(
            t!("core_modpack_042").to_string(),
            std::io::Error::other(error),
        )
    })?;

    let mut count = 0usize;
    let mut files = Vec::new();
    collect_export_files(&version_dir, Path::new(""), &mut files)?;
    for relative in files {
        let source = version_dir.join(&relative);
        let Ok(mut input) = File::open(&source) else {
            continue;
        };
        let name = format!("overrides/{}", slash_path(&relative));
        zip.start_file(name, options).map_err(|error| {
            Error::io(
                t!("core_modpack_043").to_string(),
                std::io::Error::other(error),
            )
        })?;
        std::io::copy(&mut input, &mut zip).map_err(|error| {
            Error::io(
                t!("core_modpack_044", arg1 = source.display()).to_string(),
                error,
            )
        })?;
        count += 1;
    }
    zip.finish().map_err(|error| {
        Error::io(
            t!("core_modpack_045", arg1 = output.display()).to_string(),
            std::io::Error::other(error),
        )
    })?;
    Ok(count)
}

fn read_metadata(version_dir: &Path) -> Option<Result<PackMetadata>> {
    let text = std::fs::read_to_string(version_dir.join(METADATA)).ok()?;
    Some(
        serde_json::from_str(&text)
            .map_err(|error| Error::invalid(t!("core_modpack_046", error = error).to_string())),
    )
}

fn derive_metadata(version_dir: &Path, instance: &str) -> Result<PackMetadata> {
    let text =
        std::fs::read_to_string(version_dir.join(format!("{instance}.json"))).map_err(|error| {
            Error::io(
                t!("core_modpack_047", instance = instance).to_string(),
                error,
            )
        })?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| Error::invalid(t!("core_modpack_048", error = error).to_string()))?;
    let id = value
        .get("id")
        .and_then(|value| value.as_str())
        .unwrap_or(instance);
    let fabric_loader = value
        .pointer("/mdtLoader/version")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    let minecraft = value
        .get("inheritsFrom")
        .and_then(|value| value.as_str())
        .or_else(|| {
            id.split_once("-fabric-")
                .or_else(|| id.split_once("+Fabric"))
                .or_else(|| id.split_once("+fabric"))
                .map(|(base, _)| base)
        })
        .unwrap_or("")
        .to_string();
    Ok(PackMetadata {
        name: instance.to_string(),
        version_id: instance.to_string(),
        summary: String::new(),
        minecraft,
        fabric_loader,
    })
}

fn collect_export_files(dir: &Path, prefix: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let entries = std::fs::read_dir(dir).map_err(|error| {
        Error::io(
            t!("core_modpack_049", arg1 = dir.display()).to_string(),
            error,
        )
    })?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let relative = prefix.join(&name);
        let file_type = entry.file_type().ok();
        if file_type.is_some_and(|kind| kind.is_dir()) {
            if skip_dir(&relative) {
                continue;
            }
            collect_export_files(&path, &relative, out)?;
        } else if file_type.is_some_and(|kind| kind.is_file()) && !skip_file(&relative) {
            out.push(relative);
        }
    }
    Ok(())
}

fn skip_dir(path: &Path) -> bool {
    let Some(first) = path
        .components()
        .next()
        .and_then(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
    else {
        return true;
    };
    matches!(
        first,
        "logs"
            | "crash-reports"
            | "saves"
            | "screenshots"
            | "natives"
            | "cache"
            | "local"
            | "downloads"
            | "backups"
            | ".aotium-aot"
    ) || first.starts_with(".aotium")
}

fn skip_file(path: &Path) -> bool {
    // Root files are the profile, the client jar and player state. A pack's
    // content lives in directories; these are neither portable nor wanted.
    if path.components().count() == 1 {
        return true;
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    name == METADATA
        || name == ".aotium-mods.json"
        || name == "options.txt"
        || name == "servers.dat"
        || name == "usercache.json"
        || name == "launcher_profiles.json"
        || name.starts_with("hs_err_")
        || name.starts_with("replay_pid")
        || name.ends_with(".log")
        || name.ends_with(".aot")
        || name.ends_with(".aot.json")
        || name.ends_with(".aot-agent.jar")
        || name.ends_with(".legacy-agent.jar")
}

fn slash_path(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(dependencies: &str, files: &str) -> String {
        format!(
            r#"{{
                "formatVersion": 1,
                "game": "minecraft",
                "versionId": "1.0.0",
                "name": "Test Pack",
                "summary": "summary",
                "files": {files},
                "dependencies": {dependencies}
            }}"#
        )
    }

    #[test]
    fn a_fabric_pack_keeps_required_client_files() {
        let pack = parse_index(&index(
            r#"{"minecraft":"1.20.1","fabric-loader":"0.15.11"}"#,
            r#"[
                {"path":"mods/a.jar","downloads":["https://cdn/a.jar"],"fileSize":12,
                 "hashes":{"sha1":"0123456789012345678901234567890123456789"},
                 "env":{"client":"required"}},
                {"path":"mods/server.jar","downloads":["https://cdn/b.jar"],"fileSize":12,
                 "env":{"client":"unsupported"}}
            ]"#,
        ))
        .unwrap();
        assert_eq!(pack.minecraft, "1.20.1");
        assert_eq!(pack.fabric_loader, "0.15.11");
        assert_eq!(pack.files.len(), 1);
        assert_eq!(pack.files[0].path, PathBuf::from("mods/a.jar"));
        assert!(pack.files[0].sha1.is_some());
    }

    #[test]
    fn non_fabric_loaders_are_rejected_with_their_name() {
        for loader in ["forge", "neoforge", "quilt-loader"] {
            let error = parse_index(&index(
                &format!(r#"{{"minecraft":"1.20.1","{loader}":"1"}}"#),
                "[]",
            ))
            .unwrap_err();
            assert_eq!(
                error.kind(),
                crate::error::Kind::Invalid,
                "{loader}: {error}"
            );
            assert!(error.to_string().contains(loader), "{loader}: {error}");
        }
    }

    #[test]
    fn a_pack_without_fabric_is_rejected() {
        let error = parse_index(&index(r#"{"minecraft":"1.20.1"}"#, "[]")).unwrap_err();
        assert!(error.to_string().contains("fabric-loader"), "{error}");
    }

    #[test]
    fn paths_may_not_escape_the_instance() {
        for path in [
            "../evil.jar",
            "/etc/passwd",
            "mods/../../evil.jar",
            "C:/evil.jar",
        ] {
            let text = index(
                r#"{"minecraft":"1.20.1","fabric-loader":"0.15.11"}"#,
                &format!(r#"[{{"path":"{path}","downloads":["https://cdn/a.jar"],"fileSize":1}}]"#),
            );
            assert!(parse_index(&text).is_err(), "accepted {path}");
        }
    }

    #[test]
    fn an_exported_instance_is_a_valid_pack() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let version = root.join("versions").join("pack-test-1.0.0");
        std::fs::create_dir_all(version.join("mods")).unwrap();
        std::fs::create_dir_all(version.join("config")).unwrap();
        std::fs::create_dir_all(version.join("logs")).unwrap();
        std::fs::write(
            version.join("pack-test-1.0.0.json"),
            r#"{"id":"pack-test-1.0.0","mdtLoader":{"id":"fabric","version":"0.15.11"},"inheritsFrom":"1.20.1"}"#,
        )
        .unwrap();
        std::fs::write(version.join("mods/a.jar"), b"jar").unwrap();
        std::fs::write(version.join("config/a.toml"), b"cfg").unwrap();
        std::fs::write(version.join("options.txt"), b"not exported").unwrap();
        std::fs::write(version.join("logs/latest.log"), b"not exported").unwrap();
        write_metadata(
            root,
            "pack-test-1.0.0",
            &Pack {
                name: "Test Pack".into(),
                version_id: "1.0.0".into(),
                summary: "summary".into(),
                minecraft: "1.20.1".into(),
                fabric_loader: "0.15.11".into(),
                files: Vec::new(),
                overrides: Vec::new(),
            },
        )
        .unwrap();
        let output = root.join("out.mrpack");
        let count = export_instance(root, "pack-test-1.0.0", &output).unwrap();
        assert_eq!(count, 2);

        let file = File::open(&output).unwrap();
        let mut archive = zip::ZipArchive::new(std::io::BufReader::new(file)).unwrap();
        let mut text = String::new();
        archive
            .by_name(INDEX)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert!(text.contains("\"fabric-loader\": \"0.15.11\""), "{text}");
        assert!(text.contains("\"minecraft\": \"1.20.1\""), "{text}");
        assert!(archive.by_name("overrides/mods/a.jar").is_ok());
        assert!(archive.by_name("overrides/config/a.toml").is_ok());
        assert!(archive.by_name("overrides/options.txt").is_err());
        assert!(archive.by_name("overrides/logs/latest.log").is_err());
    }
}
