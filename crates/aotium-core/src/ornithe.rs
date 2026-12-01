//! Ornithe: the Fabric/Quilt toolchain for 1.14.4 and every version below it.
//!
//! Ornithe is not a fork of the loader — its profiles run the upstream
//! `net.fabricmc:fabric-loader` — it is the *mapping* and library layer that
//! makes the loader usable on versions Fabric never supported: Calamus
//! (intermediary), Feather (named) and the Standard Libraries (OSL, the API jar
//! that goes into `mods/`).
//!
//! Three endpoints, all on `meta.ornithemc.net`:
//!
//! - `/v3/versions/gen2/intermediary` — the versions Calamus covers. This is the
//!   only honest answer to "does Ornithe exist for this release", so the picker
//!   asks it before offering the loader instead of letting an install 404.
//! - `/v3/versions/gen2/fabric-loader/{game}/{loader}/profile/json` — the loader
//!   profile, in Fabric's own profile shape.
//! - `/v3/versions/gen2/libraries/{game}` — extra libraries the profile needs on
//!   old versions (slf4j, log4j 2.19, log4j-patch, fastutil, gson, …). A launch
//!   that skips them runs the 2014 log4j.
//!
//! The vanilla half comes from Ornithe's own mirror of the version manifests
//! (`ornithemc.net/mc-versions/gen2`): it is Mojang's JSON with Mojang's URLs,
//! normalized to the modern `arguments` form, and it also covers versions
//! Mojang's manifest no longer lists.

use std::collections::HashSet;
use std::sync::{OnceLock, RwLock};

use serde::Deserialize;
use serde_json::Value;

use crate::error::{Error, Result};

/// Ornithe's metadata host.
pub const META: &str = "https://meta.ornithemc.net";

/// Where the version manifests live, one directory per Calamus generation.
pub const MANIFESTS: &str = "https://ornithemc.net/mc-versions";

/// The Calamus generation to install.
///
/// `2` is what `intermediary_generations` reports as both latest and stable, and
/// it is not interchangeable with `1`: the two name the same classes
/// differently, so a jar remapped for one is broken in the other.
pub const GENERATION: u32 = 2;

/// The Modrinth project that publishes the OSL bundle.
const OSL_PROJECT: &str = "osl";

/// The name of the OSL jar in `mods/`, matching the Modrinth file name.
const OSL_FILE: &str = "ornithe-standard-libraries";

/// The marker id written into the profile, and the id the repair reads back.
pub const LOADER_ID: &str = "ornithe";

/// `versions/<dir>` for an Ornithe install of one loader version.
pub fn version_id(game: &str, loader: &str) -> String {
    format!("{game}-{LOADER_ID}-{loader}")
}

// ---- which versions exist ------------------------------------------------

fn supported_set() -> &'static RwLock<HashSet<String>> {
    static SET: OnceLock<RwLock<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| RwLock::new(HashSet::new()))
}

/// Whether this launcher can start `version` through the loader at all.
///
/// Clients up to 1.5.2 start as an applet: Fabric Loader routes them through its
/// own `AppletMain`, which implements `java.applet.*` — a package JDK 28 no
/// longer has. A plain install of those versions goes through the launcher's
/// legacy agent, which replaces the entry point; a loader profile cannot, because
/// that agent is a `javaagent` transformer and Knot defines the game's classes
/// without consulting it. So Ornithe is not offered there, rather than installed
/// and then found to crash on the first launch.
///
/// The test is the version id, not the jar: the picker has to answer before
/// anything is downloaded. Releases before 1.6 and the alpha/beta/classic ids are
/// applet era; snapshots (digit-led ids such as `13w41b`) are not.
pub fn launchable(version: &str) -> bool {
    match crate::version::McVersion::parse(version) {
        Some(parsed) => parsed.at_least(1, 6, 0),
        None => version
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_digit()),
    }
}

/// Whether Calamus has mappings for `version`.
///
/// Empty until [`refresh_supported`] has run once; the picker then offers no
/// Ornithe row rather than one that fails at download time.
pub fn supported(version: &str) -> bool {
    supported_set()
        .read()
        .is_ok_and(|set| set.contains(version))
}

/// Make sure the supported set has been fetched once.
///
/// The picker fills it when it loads the version list, but a repair can run in
/// a fresh process, so anything that *acts* on a version asks here first. A
/// non-empty set is trusted: a second refresh would only cost a request.
pub async fn ensure_supported(client: &reqwest::Client) -> Result<()> {
    if supported_set().read().is_ok_and(|set| !set.is_empty()) {
        return Ok(());
    }
    refresh_supported(client).await.map(|_| ())
}

/// Serializes tests that install a fake supported set: it is process-global, so
/// two tests marking it at once would see each other's entries.
#[cfg(test)]
pub(crate) fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

/// Replace the supported set; for tests, which cannot reach the metadata host.
#[cfg(test)]
pub(crate) fn mark_supported(ids: &[&str]) {
    if let Ok(mut set) = supported_set().write() {
        *set = ids.iter().map(|id| (*id).to_string()).collect();
    }
}

/// Fetch (or refresh) the set of versions Ornithe covers.
///
/// Returns how many versions are known. A failure leaves the previous set in
/// place, so a transient metadata error does not hide the loader.
pub async fn refresh_supported(client: &reqwest::Client) -> Result<usize> {
    let url = format!("{META}/v3/versions/gen{GENERATION}/intermediary");
    let text = get_text(client, &url, "Ornithe 版本列表").await?;
    let entries: Vec<Intermediary> = serde_json::from_str(&text)
        .map_err(|error| Error::invalid(format!("Ornithe 版本列表格式错误：{error}")))?;
    let ids: HashSet<String> = entries.into_iter().map(|entry| entry.version).collect();
    if ids.is_empty() {
        return Err(Error::invalid(format!("{url} 没有列出任何版本")));
    }
    let count = ids.len();
    if let Ok(mut set) = supported_set().write() {
        *set = ids;
    }
    Ok(count)
}

#[derive(Debug, Deserialize)]
struct Intermediary {
    version: String,
}

#[derive(Debug, Deserialize)]
struct LoaderEntry {
    loader: LoaderMeta,
}

#[derive(Debug, Deserialize)]
struct LoaderMeta {
    version: String,
    #[serde(default)]
    stable: bool,
}

/// The newest loader version Ornithe publishes for `game`.
///
/// The list is not sorted by anything a caller can rely on, and a beta is not
/// what an install wants, so a stable entry wins and the highest one is picked.
pub async fn latest_loader(client: &reqwest::Client, game: &str) -> Result<String> {
    let url = format!("{META}/v3/versions/gen{GENERATION}/fabric-loader/{game}");
    let text = get_text(client, &url, &format!("Ornithe {game} 的加载器版本")).await?;
    let entries: Vec<LoaderEntry> = serde_json::from_str(&text)
        .map_err(|error| Error::invalid(format!("Ornithe 加载器列表格式错误：{error}")))?;
    let pick = |stable: bool| {
        entries
            .iter()
            .filter(|entry| entry.loader.stable == stable)
            .map(|entry| entry.loader.version.clone())
            .max_by(|left, right| compare_versions(left, right))
    };
    pick(true)
        .or_else(|| pick(false))
        .ok_or_else(|| Error::missing(format!("Ornithe 没有为 {game} 发布加载器")))
}

/// Order two `x.y.z` version strings without pulling in a semver crate.
fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    let parse = |value: &str| -> Vec<u64> {
        value
            .split(['.', '-', '+'])
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect()
    };
    parse(left).cmp(&parse(right))
}

// ---- the profile ---------------------------------------------------------

async fn get_text(client: &reqwest::Client, url: &str, what: &str) -> Result<String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| Error::network(format!("{what}：无法访问 {url}：{error}")))?;
    if !response.status().is_success() {
        return Err(Error::network(format!(
            "{what}：{url} → HTTP {}",
            response.status()
        )));
    }
    response
        .text()
        .await
        .map_err(|error| Error::network(format!("{what}：读取响应失败：{error}")))
}

/// The loader profile for one version, exactly as Ornithe serves it.
async fn profile(client: &reqwest::Client, game: &str, loader: &str) -> Result<Value> {
    let url =
        format!("{META}/v3/versions/gen{GENERATION}/fabric-loader/{game}/{loader}/profile/json");
    let text = get_text(client, &url, &format!("Ornithe {game} 的加载器配置")).await?;
    serde_json::from_str(&text)
        .map_err(|error| Error::invalid(format!("Ornithe 加载器配置格式错误：{error}")))
}

/// The extra libraries a launch of this version needs on top of the profile.
async fn extra_libraries(client: &reqwest::Client, game: &str) -> Vec<Value> {
    let url = format!("{META}/v3/versions/gen{GENERATION}/libraries/{game}");
    let Ok(text) = get_text(client, &url, "Ornithe 附加库").await else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<Value>>(&text).unwrap_or_default()
}

/// The vanilla half: Ornithe's copy of the version JSON.
///
/// Returned as text (written to disk as-is) and as a parsed value (merged into
/// the profile). Its download URLs are Mojang's, so the mirror rules apply.
async fn vanilla(client: &reqwest::Client, game: &str) -> Result<(String, Value)> {
    let url = format!("{MANIFESTS}/gen{GENERATION}/version/manifest/{game}.json");
    let text = get_text(client, &url, &format!("Minecraft {game} 的版本清单")).await?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| Error::invalid(format!("Minecraft {game} 的版本清单格式错误：{error}")))?;
    Ok((text, value))
}

/// Resolve an Ornithe install and write its version JSON and download list.
///
/// The profile is self-contained exactly like the Fabric installs: the vanilla
/// fields are folded in and `inheritsFrom` is dropped, so nothing on disk has to
/// name a parent that may not be installed.
pub async fn plan(client: &mdt::MdtClient, game: &str, loader: &str) -> Result<mdt::DownloadPlan> {
    let http = crate::http::async_client()?;
    ensure_supported(&http).await?;
    if !supported(game) {
        return Err(Error::missing(format!(
            "Ornithe 没有 {game} 的映射，无法安装"
        )));
    }
    let mut profile = profile(&http, game, loader).await?;
    let (vanilla_text, vanilla_value) = vanilla(&http, game).await?;
    let vanilla: mdt::VersionJson = serde_json::from_str(&vanilla_text).map_err(|error| {
        Error::invalid(format!("Minecraft {game} 的版本清单缺少安装字段：{error}"))
    })?;
    let id = version_id(game, loader);

    let extra = extra_libraries(&http, game).await;
    if let Some(libraries) = profile.get_mut("libraries").and_then(Value::as_array_mut) {
        libraries.extend(extra);
    }
    let merged =
        mdt::installer::merge_vanilla_profile(&vanilla_value, &profile, &id, LOADER_ID, loader);

    let vdir = client.root_dir().join("versions").join(&id);
    std::fs::create_dir_all(&vdir)
        .map_err(|error| Error::io(format!("无法创建 {}", vdir.display()), error))?;
    let json_path = vdir.join(format!("{id}.json"));
    let text = serde_json::to_string_pretty(&merged)
        .map_err(|error| Error::internal(format!("无法写出 {id} 的版本清单：{error}")))?;
    crate::fsutil::write_atomic(&json_path, text.as_bytes(), false)
        .map_err(|error| Error::io(format!("无法写入 {}", json_path.display()), error))?;

    let mut entries = Vec::new();
    let mut extractions = Vec::new();
    for task in
        mdt::downloader::build_tasks_from_version_json_into(&vanilla, client.root_dir(), &id)
    {
        let Ok(path) = task.dest_path.strip_prefix(client.root_dir()) else {
            continue;
        };
        if let Some(into) = task
            .extract_to
            .as_deref()
            .and_then(|into| into.strip_prefix(client.root_dir()).ok())
        {
            extractions.push(mdt::Extraction {
                jar: path.to_path_buf(),
                into: into.to_path_buf(),
            });
        }
        entries.push(mdt::PlanEntry {
            url: task.url,
            path: path.to_path_buf(),
            size: task.size,
            sha1: Some(task.sha1).filter(|sha1| !sha1.is_empty()),
        });
    }
    entries.extend(mdt::plan::entries_from_libraries(&merged));

    let urls = mdt::ManifestUrls::try_new(client.mirror())
        .map_err(|error| Error::internal(format!("无法读取镜像配置：{error}")))?;
    if let Some(asset_index) = &vanilla.asset_index {
        entries.extend(
            mdt::asset::plan_objects(
                client.root_dir(),
                asset_index,
                client.downloader(),
                client.mirror(),
                &urls,
                client.reporter().as_ref(),
                Some("zh_cn"),
            )
            .await
            .map_err(|error| Error::network(format!("{game} 的资源索引读取失败：{error}")))?,
        );
    }
    mdt::plan::apply_mirror_to_entries(&mut entries, &urls, client.mirror());
    // The Calamus, loader and extra-library entries carry no digest; fetch the
    // `.sha1` sidecars so aria2 can still check them.
    mdt::plan::fill_missing_hashes(
        client.downloader(),
        client.reporter().as_ref(),
        &mut entries,
        &urls,
        client.mirror(),
    )
    .await;

    Ok(mdt::DownloadPlan::new(id, entries).with_extractions(extractions))
}

// ---- Ornithe Standard Libraries -----------------------------------------

/// One OSL jar for `mods/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Osl {
    /// The upstream version, e.g. `0.26.3`.
    pub version: String,
    pub url: String,
    pub sha1: Option<String>,
    pub size: u64,
}

impl Osl {
    pub fn file_name(&self) -> String {
        format!("{OSL_FILE}-{}.jar", self.version)
    }
}

/// Resolve the OSL bundle for one game version.
///
/// OSL ships one jar per release that covers every version in its range, so the
/// Modrinth answer for the game version is already the right artifact. `Ok(None)`
/// means no release lists this version; the install then goes on without it.
pub async fn osl(game: &str) -> Result<Option<Osl>> {
    let client = crate::http::async_client()?;
    let url = format!(
        "https://api.modrinth.com/v2/project/{OSL_PROJECT}/version?game_versions=%5B%22{game}%22%5D&loaders=%5B%22{LOADER_ID}%22%5D"
    );
    let text = get_text(&client, &url, "Ornithe 标准库").await?;
    let versions: Vec<ModrinthVersion> = serde_json::from_str(&text)
        .map_err(|error| Error::invalid(format!("Modrinth 响应格式错误：{error}")))?;
    let Some(version) = versions
        .into_iter()
        .max_by(|left, right| left.date_published.cmp(&right.date_published))
    else {
        return Ok(None);
    };
    let Some(file) = version
        .files
        .iter()
        .find(|file| file.primary)
        .or_else(|| version.files.first())
    else {
        return Ok(None);
    };
    Ok(Some(Osl {
        version: version.version_number,
        url: file.url.clone(),
        sha1: file.hashes.sha1.clone(),
        size: file.size,
    }))
}

#[derive(Debug, Deserialize)]
struct ModrinthVersion {
    version_number: String,
    #[serde(default)]
    date_published: String,
    #[serde(default)]
    files: Vec<ModrinthFile>,
}

#[derive(Debug, Deserialize)]
struct ModrinthFile {
    #[serde(default)]
    url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    primary: bool,
    #[serde(default)]
    hashes: ModrinthHashes,
}

#[derive(Debug, Default, Deserialize)]
struct ModrinthHashes {
    #[serde(default)]
    sha1: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_id_names_the_loader_and_its_version() {
        assert_eq!(version_id("1.8.9", "0.20.1"), "1.8.9-ornithe-0.20.1");
    }

    #[test]
    fn loader_versions_compare_as_numbers() {
        assert_eq!(
            compare_versions("0.10.0", "0.9.9"),
            std::cmp::Ordering::Greater
        );
        assert_eq!(
            compare_versions("0.20.1", "0.20.1"),
            std::cmp::Ordering::Equal
        );
    }

    #[test]
    fn applet_era_versions_are_not_offered() {
        // The applet clients: Fabric Loader needs `java.applet`, JDK 28 removed it.
        assert!(!launchable("1.5.2"));
        assert!(!launchable("1.4.7"));
        assert!(!launchable("b1.7.3"));
        assert!(!launchable("a1.2.6"));
        assert!(!launchable("c0.0.12a_03"));
        // Everything with a `main` class can use the loader.
        assert!(launchable("1.6.1"));
        assert!(launchable("1.6.4"));
        assert!(launchable("1.7.10"));
        assert!(launchable("1.8.9"));
        assert!(launchable("1.12.2"));
        // Snapshots are digit-led ids the parser does not know, and they are not
        // applet era: 1.6 snapshots already had `main`.
        assert!(launchable("13w41b"));
    }

    #[test]
    fn the_osl_file_name_follows_the_version() {
        let osl = Osl {
            version: "0.26.3".into(),
            url: "https://example.invalid/x.jar".into(),
            sha1: None,
            size: 1,
        };
        assert_eq!(osl.file_name(), "ornithe-standard-libraries-0.26.3.jar");
    }
}
