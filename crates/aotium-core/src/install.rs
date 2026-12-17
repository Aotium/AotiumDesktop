//! Download and install, driven from the UI through a channel.
//!
//! Same shape as [`crate::login`]: the work runs on its own thread with a
//! current-thread runtime, so the UI keeps redrawing while thousands of
//! files move. The reporter MDT calls into is a tiny shim that forwards to the
//! channel, which keeps every rendering decision in the UI layer.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use crate::error::{Error, Result};
use mdt::manifest;
use mdt::{MdtClient, MdtError, Mirror as MdtMirror, ModLoader, ProgressReporter};

mod pack;
mod remap;
mod runner;
use pack::*;
use remap::{add_api, remap_client};
pub(crate) use remap::{library_classpath, remap_jar};
use runner::spawn_install_with;

/// A jar that an install forces into `mods/`.
struct ModFile {
    /// File name under `mods/`.
    name: String,
    url: String,
    size: u64,
    /// `None` when the source publishes no digest this launcher can check.
    sha1: Option<String>,
}

/// Which source files come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Source {
    /// Official Mojang servers. The default: no third party in the path.
    #[default]
    Mojang,
    /// Community mirror, usually much faster from mainland China.
    Bmclapi,
}

impl Source {
    /// Every source, in the order the picker's switch draws them.
    pub const ALL: [Source; 2] = [Source::Mojang, Source::Bmclapi];

    pub fn label(self) -> String {
        match self {
            Source::Bmclapi => "BMCLAPI".to_string(),
            Source::Mojang => t!("core_install_001").to_string(),
        }
    }

    /// The other one: the switch is a two-way toggle.
    pub fn next(self) -> Self {
        match self {
            Source::Bmclapi => Source::Mojang,
            Source::Mojang => Source::Bmclapi,
        }
    }

    pub(crate) fn to_mdt(self) -> MdtMirror {
        match self {
            Source::Bmclapi => MdtMirror::BMCLAPI,
            Source::Mojang => MdtMirror::Mojang,
        }
    }
}

/// A mod loader the user can pick, or none at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Loader {
    #[default]
    None,
    Fabric,
    /// Fabric Loader on a version Fabric never supported, through Ornithe.
    Ornithe,
}

/// Every loader, in picker order.
pub const LOADERS: [Loader; 3] = [Loader::None, Loader::Fabric, Loader::Ornithe];

impl Loader {
    pub fn label(self) -> String {
        match self {
            Loader::None => t!("core_install_002").to_string(),
            Loader::Fabric => "Fabric".to_string(),
            Loader::Ornithe => "Ornithe".to_string(),
        }
    }

    /// What the picker calls this option for `mc_version`.
    ///
    /// A Fabric install always brings Fabric API with it, so that row names
    /// both; an Ornithe install brings the Standard Libraries. Vanilla is just
    /// the version, whatever the release is.
    pub fn display_label(self) -> String {
        match self {
            Loader::Fabric => "Fabric Loader & API".to_string(),
            Loader::Ornithe => "Ornithe & OSL".to_string(),
            Loader::None => self.label(),
        }
    }

    /// The MDT loader this one installs through, if any.
    ///
    /// Ornithe has no MDT installer: its profile, libraries and mappings are
    /// resolved by [`crate::ornithe`] instead of Fabric's meta API.
    fn to_mdt(self) -> Option<ModLoader> {
        match self {
            Loader::None | Loader::Ornithe => None,
            Loader::Fabric => Some(ModLoader::Fabric),
        }
    }

    /// Whether this loader exists for `mc_version`; `None` is always available.
    ///
    /// Ornithe's answer is the version set its metadata listed
    /// ([`crate::ornithe::refresh_supported`]): before that list has been
    /// fetched the loader is not offered, so an install can never start on a
    /// release whose Calamus mapping would 404.
    ///
    /// Fabric's answer is [`crate::version::fabric_supports`], not mdt's
    /// `compatible_with`: mdt treats every id it cannot parse as modern, which
    /// would offer Fabric for `b1.8.1`, `rd-113211` and the 1.13 snapshots.
    pub fn compatible(self, mc_version: &str) -> bool {
        match self {
            Loader::None => true,
            Loader::Ornithe => crate::ornithe::supported(mc_version),
            Loader::Fabric => crate::version::fabric_supports(mc_version),
        }
    }
}

/// One version offered by the mirror.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteVersion {
    pub id: String,
    pub kind: crate::version::VersionKind,
}

/// What the worker reports.
#[derive(Debug)]
pub enum InstallEvent {
    /// The picker's version list.
    Versions(Vec<RemoteVersion>),
    /// A line for the log pane.
    Log(String),
    /// Nothing left to do; the version directory now exists.
    Finished {
        version: String,
        loader: Option<String>,
        /// Bytes that actually crossed the network, for the speed summary.
        bytes: u64,
    },
    Failed(String),
}

/// Fetch the version list for the picker.
///
/// Takes the same list directory as an install (`data/cache`) instead of MDT's
/// default `<root>/list`: fetching the picker's list never writes a plan, so
/// the default would leave an empty `data/game/list` behind on every start.
pub fn spawn_versions(
    root: PathBuf,
    list_dir: Option<PathBuf>,
    source: Source,
) -> Receiver<InstallEvent> {
    spawn_worker(move |sender| {
        let list_dir = list_dir.unwrap_or_else(|| root.join(mdt::plan::LIST_DIR));
        let transferred = Arc::new(AtomicU64::new(0));
        let client = build_client(
            &root,
            &list_dir,
            source,
            sender.clone(),
            transferred.clone(),
        )?;
        let runtime = runtime()?;
        runtime.block_on(async move {
            // The Ornithe rows are only offered for versions its metadata lists;
            // ask first, so the picker never shows a loader that would 404 on
            // download. A failure here just leaves the rows out.
            match crate::http::async_client() {
                Ok(http) => match crate::ornithe::refresh_supported(&http).await {
                    Ok(count) => {
                        let _ = sender.send(InstallEvent::Log(
                            t!("core_install_003", count = count).to_string(),
                        ));
                    }
                    Err(error) => {
                        let _ = sender.send(InstallEvent::Log(
                            t!("core_install_004", error = error).to_string(),
                        ));
                    }
                },
                Err(error) => {
                    let _ = sender.send(InstallEvent::Log(
                        t!("core_install_005", error = error).to_string(),
                    ));
                }
            }
            let versions = client.versions().await.map_err(|error| {
                Error::network(t!("core_install_006", error = error).to_string())
            })?;
            let listed: Vec<RemoteVersion> = versions
                .into_iter()
                .map(|entry| RemoteVersion {
                    id: entry.id,
                    kind: match entry.version_type {
                        mdt::VersionType::Release => crate::version::VersionKind::Release,
                        mdt::VersionType::Snapshot => crate::version::VersionKind::Snapshot,
                        mdt::VersionType::OldBeta => crate::version::VersionKind::OldBeta,
                        mdt::VersionType::OldAlpha => crate::version::VersionKind::OldAlpha,
                        mdt::VersionType::Other => crate::version::VersionKind::Unknown,
                    },
                })
                .collect();
            let _ = sender.send(InstallEvent::Versions(listed));
            Ok::<(), Error>(())
        })
    })
}

/// Install `version` (plus `loader`, when not [`Loader::None`]).
///
/// A loader install always carries its API jar — Fabric API for Fabric, the
/// Ornithe Standard Libraries for Ornithe: nearly every mod links against one of
/// them, and a loader without it is a game that starts and then dies on the
/// first mod. There is no switch, because the alternative is a broken install
/// that looks finished.
pub fn spawn_install(
    root: PathBuf,
    deps: PathBuf,
    list_dir: Option<PathBuf>,
    source: Source,
    version: String,
    loader: Loader,
) -> Receiver<InstallEvent> {
    spawn_install_with(
        root,
        deps,
        list_dir,
        source,
        version,
        loader,
        PackInstall {
            fabric_api: true,
            ..PackInstall::default()
        },
    )
}

/// Install a parsed Modrinth pack. The caller has already decided the instance
/// name; the base profile is a normal Fabric install with the pack's exact
/// loader version and no extra Fabric API (the pack owns its mod list).
pub(crate) fn spawn_install_pack(
    root: PathBuf,
    deps: PathBuf,
    list_dir: Option<PathBuf>,
    source: Source,
    pack: crate::modpack::Pack,
    instance_id: String,
) -> Receiver<InstallEvent> {
    spawn_install_with(
        root,
        deps,
        list_dir,
        source,
        pack.minecraft.clone(),
        Loader::Fabric,
        PackInstall {
            instance_id: Some(instance_id),
            loader_version: Some(pack.fabric_loader.clone()),
            fabric_api: false,
            pack: Some(pack),
        },
    )
}

#[derive(Default)]
struct PackInstall {
    /// Rename MDT's generated `<mc>-fabric-<loader>` profile to this directory.
    instance_id: Option<String>,
    /// Use this loader version instead of the newest one.
    loader_version: Option<String>,
    /// Add Fabric API outside the pack list.
    fabric_api: bool,
    pack: Option<crate::modpack::Pack>,
}

/// The language code this client version expects in `options.txt`.
///
/// The spelling changed with the JSON language files: 1.8 and friends use
/// `zh_CN`, modern versions use `zh_cn`. Reading the client jar is more robust
/// than guessing a cutoff from the version id, and it also covers snapshots and
/// loader profiles whose id is not a plain Minecraft version. The version id is
/// only the fallback when the jar cannot be opened.
fn language_code(root: &std::path::Path, dir: &str, mc_version: &str) -> &'static str {
    let jar = root.join("versions").join(dir).join(format!("{dir}.jar"));
    if let Ok(file) = std::fs::File::open(&jar) {
        if let Ok(mut archive) = zip::ZipArchive::new(std::io::BufReader::new(file)) {
            for index in 0..archive.len() {
                let Ok(entry) = archive.by_index(index) else {
                    continue;
                };
                let Ok(name) = entry.name() else {
                    continue;
                };
                if name.eq_ignore_ascii_case("assets/minecraft/lang/en_us.json") {
                    return "zh_cn";
                }
                if name.eq_ignore_ascii_case("assets/minecraft/lang/en_US.lang") {
                    return "zh_CN";
                }
            }
        }
    }
    if crate::version::McVersion::parse(mc_version)
        .is_some_and(|version| version.at_least(1, 13, 0))
    {
        "zh_cn"
    } else {
        "zh_CN"
    }
}

/// Set `lang:` in the instance's `options.txt`, preserving every other option.
fn set_language(root: &std::path::Path, dir: &str, language: &str) -> Result<()> {
    let path = root.join("versions").join(dir).join("options.txt");
    let existing = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            return Err(Error::io(
                t!("core_install_007", arg1 = path.display()).to_string(),
                error,
            ));
        }
    };
    let mut lines: Vec<String> = existing.lines().map(str::to_string).collect();
    let wanted = format!("lang:{language}");
    let mut replaced = false;
    for line in &mut lines {
        if line.starts_with("lang:") {
            if !replaced {
                *line = wanted.clone();
                replaced = true;
            } else {
                // A duplicated key is not something the game writes, but keeping
                // the first and appending no second one is safer than leaving two
                // contradictory values.
                line.clear();
            }
        }
    }
    lines.retain(|line| !line.is_empty());
    if !replaced {
        lines.push(wanted);
    }
    let mut body = lines.join("\n");
    body.push('\n');
    crate::fsutil::write_atomic(&path, body.as_bytes(), false).map_err(|error| {
        Error::io(
            t!("core_install_008", arg1 = path.display()).to_string(),
            error,
        )
    })
}

/// Latest loader build for one Minecraft version.
///
/// Only the Fabric manifest is fetched: the install step fetches the Minecraft
/// manifest itself to resolve the version JSON, and fetching it here too was a
/// second round trip for data this function never reads.
async fn resolve_loader_version(
    client: &MdtClient,
    loader: ModLoader,
    mc_version: &str,
) -> Result<String> {
    let versions = manifest::fetch_fabric_manifest(client.downloader(), client.mirror())
        .await
        .map_err(|error| {
            Error::network(
                t!(
                    "core_install_009",
                    arg1 = loader.display_name(),
                    error = error
                )
                .to_string(),
            )
        })?;
    versions
        .loader
        .first()
        .map(|entry| entry.version.clone())
        .ok_or_else(|| {
            Error::missing(
                t!(
                    "core_install_010",
                    arg1 = loader.display_name(),
                    mc_version = mc_version
                )
                .to_string(),
            )
        })
}

/// Turn an [`MdtError`] into something a user can act on.
fn describe(error: &MdtError) -> Error {
    match error {
        MdtError::VersionNotFound(version) => {
            Error::missing(t!("core_install_011", version = version).to_string())
        }
        other => Error::network(other.to_string()),
    }
}

fn build_client(
    root: &PathBuf,
    list_dir: &std::path::Path,
    source: Source,
    sender: Sender<InstallEvent>,
    transferred: Arc<AtomicU64>,
) -> Result<MdtClient> {
    MdtClient::builder()
        .mirror(source.to_mdt())
        .root_dir(root)
        .list_dir(list_dir)
        // English is in `client.jar`; every other locale is a separate asset.
        // Aotium's UI is Chinese and a fresh install should not pull ~89 MiB
        // of translations the player never selected.
        .asset_language("zh_cn")
        .progress_reporter(Reporter {
            sender,
            transferred,
        })
        .build()
        .map_err(|error| Error::internal(t!("core_install_012", error = error).to_string()))
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    // A multi-thread runtime, not `current_thread`: the install drives dozens of
    // concurrent transfers while SHA-1 verification and JAR rewriting run beside
    // them, and both used to compete for the single reactor thread.
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|error| Error::internal(t!("core_install_013", error = error).to_string()))
}

fn spawn_worker<F>(work: F) -> Receiver<InstallEvent>
where
    F: FnOnce(Sender<InstallEvent>) -> Result<()> + Send + 'static,
{
    crate::task::spawn_reporter(
        "aotium-install",
        |error| InstallEvent::Failed(error.user_message()),
        work,
    )
}

/// Forwards MDT's progress callbacks to the UI channel.
struct Reporter {
    sender: Sender<InstallEvent>,
    transferred: Arc<AtomicU64>,
}

impl Reporter {
    fn send(&self, event: InstallEvent) {
        // A closed channel means the user cancelled; the download keeps going and
        // finishes on disk, which is the same trade-off as cancelling a login.
        let _ = self.sender.send(event);
    }
}

impl ProgressReporter for Reporter {
    fn status(&self, line: &str) {
        self.send(InstallEvent::Log(line.to_string()));
    }

    fn transferred(&self, bytes: u64) {
        self.transferred.fetch_add(bytes, Ordering::Relaxed);
    }

    fn progress(&self, _done: usize, _total: usize) {}

    fn progress_bytes(&self, _done: usize, _total: usize, _remaining_bytes: u64) {}

    fn summary(
        &self,
        downloaded: usize,
        total_bytes: u64,
        elapsed: Duration,
        largest: Option<(&str, u64)>,
    ) {
        // aria2 owns the transfer now; this only fires for the metadata the
        // client still fetches itself (indexes, profiles).
        if downloaded == 0 {
            return;
        }
        let per_second = if elapsed.as_secs_f64() > 0.0 {
            total_bytes as f64 / elapsed.as_secs_f64()
        } else {
            0.0
        };
        let largest = largest.map_or_else(String::new, |(name, size)| {
            t!(
                "core_install_014",
                arg1 = crate::discover::human_size(size),
                name = name
            )
            .to_string()
        });
        self.send(InstallEvent::Log(
            t!(
                "core_install_015",
                downloaded = downloaded,
                arg1 = crate::discover::human_size(total_bytes),
                arg2 = crate::discover::human_size(per_second as u64),
                largest = largest
            )
            .to_string(),
        ));
    }

    fn finish(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loader_labels_and_compatibility() {
        assert_eq!(Loader::None.label(), "无");
        assert_eq!(Loader::Fabric.label(), "Fabric");
        assert_eq!(Loader::Fabric.display_label(), "Fabric Loader & API");
        assert_eq!(Loader::None.display_label(), "无");
        assert!(Loader::None.compatible("1.8.9"));
        assert!(Loader::Fabric.compatible("1.14"));
        assert!(!Loader::Fabric.compatible("1.12.2"));
        // Not release-style, and not modern either.
        assert!(!Loader::Fabric.compatible("b1.8.1"));
        assert!(!Loader::Fabric.compatible("rd-113211"));
        assert!(!Loader::Fabric.compatible("13w01a"));
        assert!(Loader::Fabric.compatible("18w43b"));
        assert_eq!(Loader::Ornithe.label(), "Ornithe");
        assert_eq!(Loader::Ornithe.display_label(), "Ornithe & OSL");
    }

    #[test]
    fn ornithe_is_only_offered_for_versions_its_metadata_lists() {
        let _guard = crate::ornithe::test_guard();
        // Nothing has been fetched: no row, so no install can 404.
        assert!(!Loader::Ornithe.compatible("1.8.9"));
        assert!(LOADERS.contains(&Loader::Ornithe));

        crate::ornithe::mark_supported(&["1.8.9", "1.12.2"]);
        assert!(Loader::Ornithe.compatible("1.8.9"));
        assert!(Loader::Ornithe.compatible("1.12.2"));
        assert!(!Loader::Ornithe.compatible("1.7.10"));
        assert!(!Loader::Ornithe.compatible("1.20.1"));
        // Vanilla stays available for every version, loader or not.
        assert!(Loader::None.compatible("1.7.10"));
        crate::ornithe::mark_supported(&[]);
    }

    #[test]
    fn sources_have_labels_and_map_to_mdt() {
        assert_eq!(Source::Bmclapi.label(), "BMCLAPI");
        assert_eq!(Source::Mojang.label(), "官方源");
        // Official servers are the default; the mirror is one keypress away.
        assert_eq!(Source::default(), Source::Mojang);
    }

    /// Live check of the picker's data path: one manifest request, no install.
    ///
    /// ```sh
    /// cargo test -- --ignored live_version_list
    /// ```
    #[test]
    #[ignore = "network"]
    fn live_version_list_arrives_from_the_mirror() {
        let dir = std::env::temp_dir().join("aotium-live-versions");
        let receiver = spawn_versions(dir, None, Source::Mojang);
        let mut versions = Vec::new();
        while let Ok(event) = receiver.recv_timeout(std::time::Duration::from_secs(60)) {
            match event {
                InstallEvent::Versions(list) => {
                    versions = list;
                    break;
                }
                InstallEvent::Failed(message) => panic!("failed: {message}"),
                _ => {}
            }
        }
        assert!(versions.len() > 100, "got {} versions", versions.len());
        assert!(versions
            .iter()
            .any(|v| v.kind == crate::version::VersionKind::Release));
        assert!(versions.iter().all(|v| !v.id.is_empty()));
    }

    /// Full install of a small old version, to exercise the progress channel.
    ///
    /// ```sh
    /// cargo test -- --ignored live_install --nocapture
    /// ```
    /// Needs `aria2c` installed in a real dependency directory and ~600 MB of
    /// network: `cargo test -- --ignored live_install --nocapture`.
    #[test]
    #[ignore = "network + aria2c + ~600 MB"]
    fn live_install_downloads_runs_and_verifies() {
        let root = std::env::temp_dir().join("aotium-live-install");
        let _ = std::fs::remove_dir_all(&root);
        let deps = std::env::temp_dir().join("aotium-live-deps");
        std::fs::create_dir_all(crate::aria2::install_dir(&deps)).ok();
        let receiver = spawn_install(
            root.clone(),
            deps,
            None,
            Source::Mojang,
            "26.3".into(),
            Loader::None,
        );

        let mut files = 0usize;
        let mut finished = false;
        while let Ok(event) = receiver.recv_timeout(std::time::Duration::from_secs(1800)) {
            match event {
                InstallEvent::Log(line) => {
                    files +=
                        usize::from(line.starts_with("libraries/") || line.starts_with("assets/"));
                    eprintln!("log: {line}");
                }
                InstallEvent::Finished { version, .. } => {
                    assert_eq!(version, "26.3");
                    finished = true;
                    break;
                }
                InstallEvent::Failed(message) => panic!("failed: {message}"),
                InstallEvent::Versions(_) => {}
            }
        }
        assert!(finished, "no Finished event");
        assert!(root.join("versions/26.3/26.3.json").is_file());
        println!("aria2 reported {files} files");
        std::fs::remove_dir_all(&root).ok();
    }

    fn fabric_api_file() -> ModFile {
        ModFile {
            name: "fabric-api-0.116.18+1.21.1.jar".into(),
            url: "https://maven.fabricmc.net/x.jar".into(),
            sha1: Some("584d303f646287ee6be059ecb2fc451255be9ee9".into()),
            size: 2_453_884,
        }
    }

    #[test]
    fn a_normal_fabric_instance_survives_pack_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let standard = "1.20.1-fabric-0.15.11";
        let dir = root.join("versions").join(standard);
        std::fs::create_dir_all(dir.join("mods")).unwrap();
        std::fs::write(dir.join(format!("{standard}.json")), b"normal").unwrap();
        std::fs::write(dir.join("mods/keep.jar"), b"keep").unwrap();

        let preserved = preserve_instance(root, standard).unwrap().unwrap();
        assert!(!dir.exists(), "staged out of the loader id");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("partial.json"), b"generated").unwrap();

        restore_instance(Some(preserved)).unwrap();

        assert_eq!(
            std::fs::read(dir.join(format!("{standard}.json"))).unwrap(),
            b"normal"
        );
        assert_eq!(std::fs::read(dir.join("mods/keep.jar")).unwrap(), b"keep");
        assert!(!dir.join("partial.json").exists());
    }

    #[test]
    fn renaming_a_plan_moves_the_profile_and_every_planned_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let old = "1.20.1-fabric-0.15.11";
        let dir = root.join("versions").join(old);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{old}.json")),
            serde_json::json!({"id": old, "jar": old}).to_string(),
        )
        .unwrap();
        let mut plan = mdt::plan::DownloadPlan::new(
            old.to_string(),
            vec![mdt::plan::PlanEntry::new(
                "https://example/client.jar",
                PathBuf::from("versions")
                    .join(old)
                    .join(format!("{old}.jar")),
                1,
            )],
        );
        // A vanilla install extracts the natives under the id it was downloaded
        // as; the profile is renamed afterwards.
        let natives = dir.join(format!("{old}-natives"));
        std::fs::create_dir_all(&natives).unwrap();
        plan = plan.with_extractions(vec![mdt::Extraction {
            jar: PathBuf::from("versions").join(old).join("lwjgl.jar"),
            into: PathBuf::from("versions")
                .join(old)
                .join(format!("{old}-natives")),
        }]);

        rename_plan(&mut plan, root, "pack-test-1.0.0").unwrap();

        assert_eq!(plan.id, "pack-test-1.0.0");
        assert_eq!(
            plan.entries[0].path,
            PathBuf::from("versions/pack-test-1.0.0/pack-test-1.0.0.jar")
        );
        assert_eq!(
            plan.extractions[0].into,
            PathBuf::from("versions/pack-test-1.0.0/pack-test-1.0.0-natives")
        );
        assert!(
            root.join("versions/pack-test-1.0.0/pack-test-1.0.0-natives")
                .is_dir(),
            "the natives directory on disk is renamed too"
        );
        let profile =
            std::fs::read_to_string(root.join("versions/pack-test-1.0.0/pack-test-1.0.0.json"))
                .unwrap();
        let profile: serde_json::Value = serde_json::from_str(&profile).unwrap();
        assert_eq!(profile["id"], "pack-test-1.0.0");
        assert_eq!(profile["jar"], "pack-test-1.0.0");
        assert!(!dir.exists());
    }

    #[test]
    fn pack_files_are_placed_under_the_instance() {
        let mut plan = mdt::plan::DownloadPlan::new("pack-test-1.0.0".to_string(), Vec::new());
        let pack = crate::modpack::Pack {
            name: "Test".into(),
            version_id: "1".into(),
            summary: String::new(),
            minecraft: "1.20.1".into(),
            fabric_loader: "0.15.11".into(),
            files: vec![crate::modpack::PackFile {
                path: PathBuf::from("mods/a.jar"),
                url: "https://example/a.jar".into(),
                size: 12,
                sha1: None,
            }],
            overrides: Vec::new(),
        };

        assert_eq!(add_pack_files(&mut plan, &pack), 1);
        assert_eq!(
            plan.entries[0].path,
            PathBuf::from("versions/pack-test-1.0.0/mods/a.jar")
        );
        assert_eq!(add_pack_files(&mut plan, &pack), 0);
    }

    /// A forced mod lands in the install's own `mods/`, next to its version JSON.
    ///
    /// Sharing `versions/<id>/` with the game directory is what makes a mod
    /// global to this install and invisible to every other one.
    #[test]
    fn a_forced_mod_goes_into_the_installs_own_mods_directory() {
        let mut plan = mdt::plan::DownloadPlan::new("1.21.1+Fabric0.16.10".to_string(), Vec::new());
        assert!(push_mod(&mut plan, fabric_api_file()));
        let entry = &plan.entries[0];
        assert_eq!(
            entry.path,
            PathBuf::from("versions/1.21.1+Fabric0.16.10/mods/fabric-api-0.116.18+1.21.1.jar")
        );
        assert_eq!(
            entry.sha1.as_deref(),
            Some("584d303f646287ee6be059ecb2fc451255be9ee9")
        );
        assert_eq!(entry.size, 2_453_884);

        // Planning the same install twice must not queue the same file twice.
        assert!(!push_mod(&mut plan, fabric_api_file()));
        assert_eq!(plan.entries.len(), 1);
    }

    /// The aria2 list has to point at the `mods/` directory it created, or the
    /// loader finds nothing to load.
    #[test]
    fn the_aria2_list_writes_the_mod_jar_next_to_the_version() {
        let mut plan = mdt::plan::DownloadPlan::new("1.21.1+Fabric0.16.10".to_string(), Vec::new());
        push_mod(&mut plan, fabric_api_file());
        let list = plan.to_aria2(std::path::Path::new("/mc"));
        assert!(
            list.contains("dir=/mc/versions/1.21.1+Fabric0.16.10/mods"),
            "{list}"
        );
        assert!(
            list.contains("out=fabric-api-0.116.18+1.21.1.jar"),
            "{list}"
        );
    }

    /// The picker row names everything the install contains, because neither
    /// half can be installed without the other.
    #[test]
    fn loader_rows_name_the_mod_that_comes_with_them() {
        assert_eq!(Loader::Fabric.display_label(), "Fabric Loader & API");
        assert!(Loader::Fabric.compatible("1.21.1"));
        assert!(!Loader::Fabric.compatible("1.12.2"));
        assert_eq!(Loader::Fabric.label(), "Fabric");
    }

    #[test]
    fn setting_the_language_preserves_the_rest_of_options() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("versions/1.20.1")).unwrap();
        let options = root.join("versions/1.20.1/options.txt");
        std::fs::write(&options, "version:3465\nlang:en_us\nfov:0.5\n").unwrap();

        set_language(root, "1.20.1", "zh_cn").unwrap();

        let text = std::fs::read_to_string(&options).unwrap();
        assert!(text.contains("lang:zh_cn\n"), "{text}");
        assert!(!text.contains("lang:en_us"), "{text}");
        assert!(text.contains("fov:0.5\n"), "{text}");
        assert_eq!(text.matches("lang:").count(), 1, "{text}");
    }

    #[test]
    fn setting_the_language_creates_options_when_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("versions/1.8.9")).unwrap();

        set_language(root, "1.8.9", "zh_CN").unwrap();

        assert_eq!(
            std::fs::read_to_string(root.join("versions/1.8.9/options.txt")).unwrap(),
            "lang:zh_CN\n"
        );
    }

    #[test]
    fn the_language_spelling_comes_from_the_client_jar() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("versions/old")).unwrap();
        let mut zip =
            zip::ZipWriter::new(std::fs::File::create(root.join("versions/old/old.jar")).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("assets/minecraft/lang/en_US.lang", options)
            .unwrap();
        zip.finish().unwrap();

        assert_eq!(language_code(root, "old", "1.8.9"), "zh_CN");

        std::fs::create_dir_all(root.join("versions/new")).unwrap();
        let mut zip =
            zip::ZipWriter::new(std::fs::File::create(root.join("versions/new/new.jar")).unwrap());
        zip.start_file("assets/minecraft/lang/en_us.json", options)
            .unwrap();
        zip.finish().unwrap();
        assert_eq!(language_code(root, "new", "26.3"), "zh_cn");
    }

    /// A second install of the same Minecraft version shares `libraries/` and
    /// `assets/` with the first one, so it must not download them again.
    ///
    /// A shared jar is the hard case: install strips signatures, so the file on
    /// disk never hashes to the value the plan names. What proves it is the
    /// record the finished install wrote, next to its own version JSON.
    #[test]
    fn a_second_install_skips_the_shared_files_it_already_has() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        // An asset: the plan's own hash is the check.
        let asset = root.join("assets/objects/3d/asset");
        std::fs::create_dir_all(asset.parent().unwrap()).unwrap();
        std::fs::write(&asset, b"asset bytes").unwrap();
        let asset_sha1 = crate::fsutil::sha1_file(&asset).unwrap();

        // A shared library jar, already normalized by the vanilla install: its
        // bytes no longer hash to Mojang's SHA-1, only the record does.
        let jar = root.join("libraries/net/example/lib.jar");
        std::fs::create_dir_all(jar.parent().unwrap()).unwrap();
        std::fs::write(&jar, b"normalized jar").unwrap();
        let jar_sha1 = crate::fsutil::sha1_file(&jar).unwrap();
        let jar_size = std::fs::metadata(&jar).unwrap().len();
        let state = root.join("versions/1.21.1/.aotium-integrity.json");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        std::fs::write(
            &state,
            serde_json::json!({
                "version": 1,
                "files": {
                    "libraries/net/example/lib.jar": {
                        "size": jar_size,
                        "sha1": jar_sha1,
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let mut plan = mdt::plan::DownloadPlan::new(
            "1.21.1+fabric0.16.10".to_string(),
            vec![
                mdt::plan::PlanEntry {
                    url: "https://example/asset".into(),
                    path: PathBuf::from("assets/objects/3d/asset"),
                    size: std::fs::metadata(&asset).unwrap().len(),
                    sha1: Some(asset_sha1),
                },
                // Mojang's hash, which the normalized copy on disk does not have.
                mdt::plan::PlanEntry {
                    url: "https://example/lib.jar".into(),
                    path: PathBuf::from("libraries/net/example/lib.jar"),
                    size: jar_size,
                    sha1: Some("0".repeat(40)),
                },
                // Not on disk: still has to be downloaded.
                mdt::plan::PlanEntry::new(
                    "https://example/missing.jar",
                    "libraries/net/example/missing.jar",
                    10,
                ),
                // Present but wrong: a truncated asset is not a finished one.
                mdt::plan::PlanEntry {
                    url: "https://example/truncated".into(),
                    path: PathBuf::from("assets/objects/3d/truncated"),
                    size: 100,
                    sha1: Some("1".repeat(40)),
                },
            ],
        );
        let truncated = root.join("assets/objects/3d/truncated");
        std::fs::create_dir_all(truncated.parent().unwrap()).unwrap();
        std::fs::write(&truncated, b"short").unwrap();

        assert_eq!(drop_present(&mut plan, root), 2);
        let left: Vec<String> = plan
            .entries
            .iter()
            .map(|entry| entry.path.display().to_string())
            .collect();
        assert_eq!(
            left,
            vec![
                "libraries/net/example/missing.jar".to_string(),
                "assets/objects/3d/truncated".to_string(),
            ]
        );
    }

    #[test]
    fn errors_are_explained_in_user_terms() {
        let message = describe(&MdtError::VersionNotFound("9.9.9".into()));
        assert_eq!(message.kind(), crate::error::Kind::Missing);
        assert!(message.to_string().contains("9.9.9"), "{message}");
        assert!(message.to_string().contains("镜像"), "{message}");
    }
}
