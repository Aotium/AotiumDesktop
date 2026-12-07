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

    pub fn label(self) -> &'static str {
        match self {
            Source::Bmclapi => "BMCLAPI",
            Source::Mojang => "官方源",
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
    pub fn label(self) -> &'static str {
        match self {
            Loader::None => "无",
            Loader::Fabric => "Fabric",
            Loader::Ornithe => "Ornithe",
        }
    }

    /// What the picker calls this option for `mc_version`.
    ///
    /// A Fabric install always brings Fabric API with it, so that row names
    /// both; an Ornithe install brings the Standard Libraries. Vanilla is just
    /// the version, whatever the release is.
    pub fn display_label(self) -> &'static str {
        match self {
            Loader::Fabric => "Fabric Loader & API",
            Loader::Ornithe => "Ornithe & OSL",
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
    pub fn compatible(self, mc_version: &str) -> bool {
        match self {
            Loader::None => true,
            Loader::Ornithe => crate::ornithe::supported(mc_version),
            Loader::Fabric => ModLoader::Fabric.compatible_with(mc_version),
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
/// Takes the same list directory as an install (`data/缓存`) instead of MDT's
/// default `<root>/列表`: fetching the picker's list never writes a plan, so
/// the default would leave an empty `data/游戏/列表` behind on every start.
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
                        let _ =
                            sender.send(InstallEvent::Log(format!("Ornithe：{count} 个版本可用")));
                    }
                    Err(error) => {
                        let _ = sender.send(InstallEvent::Log(format!(
                            "Ornithe 版本列表获取失败（{error}）—— 不提供 Ornithe 选项"
                        )));
                    }
                },
                Err(error) => {
                    let _ = sender.send(InstallEvent::Log(format!(
                        "Ornithe 版本列表获取失败（{error}）—— 不提供 Ornithe 选项"
                    )));
                }
            }
            let versions = client
                .versions()
                .await
                .map_err(|error| Error::network(format!("获取版本列表失败: {error}")))?;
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

#[allow(clippy::too_many_arguments)]
fn spawn_install_with(
    root: PathBuf,
    deps: PathBuf,
    // Where the aria2 list goes (`data/缓存`); `None` keeps it in `<root>/列表`.
    list_dir: Option<PathBuf>,
    source: Source,
    version: String,
    loader: Loader,
    options: PackInstall,
) -> Receiver<InstallEvent> {
    spawn_worker(move |sender| {
        // A cleanup sweep must not delete libraries while this install writes
        // them. The guard lives for the whole install, not just the setup.
        let _maintenance = crate::task::read();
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
            let loader_version = match loader {
                Loader::None => None,
                Loader::Ornithe => {
                    let http = crate::http::async_client()?;
                    // The picker already fetched this list; a run that did not
                    // go through the picker still must not install blind.
                    crate::ornithe::ensure_supported(&http).await?;
                    if !crate::ornithe::supported(&version) {
                        return Err(Error::missing(format!(
                            "Ornithe 不支持 {version}（没有 Calamus 映射），请改选「无」或换一个版本"
                        )));
                    }
                    let _ = sender.send(InstallEvent::Log(format!(
                        "解析 {} 的最新版本…",
                        loader.label()
                    )));
                    let resolved = crate::ornithe::latest_loader(&http, &version).await?;
                    let _ = sender.send(InstallEvent::Log(format!(
                        "{} 版本 {resolved}",
                        loader.label()
                    )));
                    Some(resolved)
                }
                Loader::Fabric => {
                    let mdt_loader = loader.to_mdt().expect("checked above");
                    let resolved = match &options.loader_version {
                        Some(version) => {
                            let _ = sender.send(InstallEvent::Log(format!(
                                "{} 版本 {}（整合包指定）",
                                loader.label(),
                                version
                            )));
                            version.clone()
                        }
                        None => {
                            let _ = sender.send(InstallEvent::Log(format!(
                                "解析 {} 的最新版本…",
                                loader.label()
                            )));
                            let resolved =
                                resolve_loader_version(&client, mdt_loader, &version).await?;
                            let _ = sender.send(InstallEvent::Log(format!(
                                "{} 版本 {}",
                                loader.label(),
                                resolved
                            )));
                            resolved
                        }
                    };
                    Some(resolved)
                }
            };

            let _ = sender.send(InstallEvent::Log(format!(
                "安装 {version}（{}）",
                source.label()
            )));

            // MDT writes loader profiles into `<mc>-fabric-<loader>`, which is
            // also the directory an ordinary Fabric install uses. When a pack
            // is staged under its own id, move any such instance aside first
            // and put it back after the generated profile has been moved away.
            // An Ornithe install never stages a pack, so it never collides.
            let standard_id = options.instance_id.as_ref().and_then(|_| {
                if loader != Loader::Fabric {
                    return None;
                }
                loader_version
                    .as_ref()
                    .map(|loader_version| format!("{version}-fabric-{loader_version}"))
            });
            let preserved = match &standard_id {
                Some(id) => preserve_instance(&root, id)?,
                None => None,
            };

            // MDT only resolves metadata and writes the list; nothing is
            // downloaded here. aria2 (or the front-end) consumes the list.
            let plan = match (&loader_version, loader) {
                (_, Loader::Ornithe) => {
                    let planned = crate::ornithe::plan(
                        &client,
                        &version,
                        loader_version.as_deref().unwrap_or_default(),
                    )
                    .await;
                    match planned {
                        // MDT writes the list as part of planning; this plan is
                        // ours, so it has to be written here before aria2 reads
                        // it.
                        Ok(plan) => plan
                            .write(client.root_dir(), &list_dir)
                            .await
                            .map(|_| plan)
                            .map_err(|error| {
                                Error::internal(format!("无法写入下载清单：{error}"))
                            }),
                        Err(error) => Err(error),
                    }
                }
                (None, _) => client
                    .plan_vanilla(&version)
                    .await
                    .map_err(|error| describe(&error)),
                (Some(loader_version), _) => client
                    .plan_loader(
                        &version,
                        loader.to_mdt().expect("checked above"),
                        loader_version,
                    )
                    .await
                    .map_err(|error| describe(&error)),
            };
            let mut plan = match plan {
                Ok(plan) => plan,
                Err(error) => {
                    let _ = restore_instance(preserved);
                    return Err(error);
                }
            };
            if let Some(instance_id) = &options.instance_id {
                if let Err(error) = rename_plan(&mut plan, &root, instance_id) {
                    let _ = restore_instance(preserved);
                    return Err(error);
                }
            }
            restore_instance(preserved)?;
            let mods_added = if options.fabric_api {
                add_api(&mut plan, loader, &version, &sender).await
            } else {
                false
            };
            if let Some(pack) = &options.pack {
                let added = add_pack_files(&mut plan, pack);
                let _ = sender.send(InstallEvent::Log(format!(
                    "整合包文件：{added} 个（共 {} 个下载条目）",
                    plan.entries.len()
                )));
            }
            // `libraries/` and `assets/` are shared by every version, so a
            // second install of the same Minecraft version — vanilla first, then
            // Fabric — would move the same hundreds of megabytes again. Entries
            // an earlier install already finished are dropped from the list here;
            // `plan` keeps them, because the jar pass below and the integrity
            // record it writes still cover the whole install.
            let mut fetch = plan.clone();
            let skipped = drop_present(&mut fetch, client.root_dir());
            if skipped > 0 {
                let _ = sender.send(InstallEvent::Log(format!(
                    "已下载，跳过：{skipped} 个文件"
                )));
            }

            if mods_added || skipped > 0 {
                // MDT writes the aria2 list before returning the plan, so the
                // extra entries and the dropped ones have to be written back
                // before aria2 reads it.
                fetch
                    .write(client.root_dir(), &list_dir)
                    .await
                    .map_err(|error| Error::internal(format!("无法写入下载清单：{error}")))?;
            }
            let files = fetch.entries.len();
            let total_bytes = fetch.total_bytes();
            let list = fetch.path(&list_dir);

            // Whether this run actually replaces the client jar. The remap
            // rewrites it, so it only runs when the jar is fresh: an
            // already-remapped jar must not be remapped a second time.
            let client_entry = PathBuf::from("versions")
                .join(&fetch.id)
                .join(format!("{}.jar", fetch.id));
            let client_replaced = fetch.entries.iter().any(|entry| entry.path == client_entry);

            let _ = sender.send(InstallEvent::Log(format!(
                "清单：{files} 个文件 · {}",
                crate::discover::human_size(total_bytes)
            )));

            // aria2 is what moves the bytes; the plan only says what and where.
            let Some(binary) = crate::aria2::installed(&deps) else {
                return Err(Error::missing(
                    "还没安装 aria2c，请先在依赖页安装 aria2".to_string(),
                ));
            };
            let _ = sender.send(InstallEvent::Log(format!(
                "开始下载（{}）…",
                binary.display()
            )));
            let root_dir = root.clone();
            let mut done = 0usize;
            let log = sender.clone();
            let exit =
                crate::aria2::run_list(&binary, &list, &root_dir, std::process::id(), |file| {
                    done += 1;
                    let _ = log.send(InstallEvent::Log(file));
                })
                .map_err(|error| Error::internal(format!("无法启动 aria2c：{error}")))?;
            let _ = sender.send(InstallEvent::Log(format!(
                "aria2 结束（退出码 {exit}），已写入 {done} 个文件"
            )));

            // One verification, here: the list carries no checksum, so this is the
            // only place a file that was downloaded is judged. The skipped files
            // were judged when they were skipped (`drop_present`), against the
            // same two sources: the plan's hash, or the hash an earlier install
            // recorded for the file it finished with.
            let failed = fetch.verify(client.root_dir()).await;
            if !failed.is_empty() {
                let _ = sender.send(InstallEvent::Log(format!(
                    "校验：{} 个文件缺失或哈希不符",
                    failed.len()
                )));
                for entry in failed.iter().take(3) {
                    let _ = sender.send(InstallEvent::Log(format!("  {}", entry.path.display())));
                }
                return Err(Error::network(format!(
                    "校验未通过：{} 个文件缺失或哈希不符。请在版本列表里右键这个版本，选择「修复…」，只重下这些文件",
                    failed.len()
                )));
            }
            let _ = sender.send(InstallEvent::Log(format!("校验通过：{files} 个文件")));

            // aria2 fetched the raw Mojang files, so the client jar is still
            // signed and some libraries are sealed. Remapping rewrites game
            // classes, which the JVM refuses in a signed jar, and a sealed
            // package rejects the legacy agent's shim classes. MDT stripped both while
            // it still downloaded the files itself; now the install does it —
            // for every jar on the list, mods included. A jar that keeps its
            // signature is a jar the launcher cannot guarantee, and having two
            // kinds on disk is how a "works for me" bug is born.
            let mut normalized = 0usize;
            for entry in &plan.entries {
                if !entry
                    .path
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .ends_with(".jar")
                {
                    continue;
                }
                if crate::jar::normalize_at(&client.root_dir().join(&entry.path))? {
                    normalized += 1;
                }
            }
            if normalized > 0 {
                let _ = sender.send(InstallEvent::Log(format!(
                    "去签名 / 去密封：{normalized} 个 jar"
                )));
            }

            // Rewrite every class name in the client jar. This runs before the
            // hashes are recorded, so the repair state describes what is
            // actually on disk. A failure here fails the install: there is no
            // unmapped profile to fall back to.
            // A loader profile runs in the loader's namespace, so that is what
            // its jar is rewritten into; the launch tells Fabric the jar is
            // already intermediary and the loader skips its own game-remap pass.
            let target = match loader {
                Loader::Fabric if crate::mappings::has_intermediary(&version) => {
                    crate::mappings::Target::Intermediary
                }
                // Ornithe's loader compares against the same `intermediary`
                // name, but the classes come from Calamus, which names them
                // differently from Fabric's mapping set.
                Loader::Ornithe => crate::mappings::Target::Calamus,
                // A plain install, and a loader on the unobfuscated 26.x line
                // where Fabric has no intermediary to translate to.
                _ => crate::mappings::Target::Named,
            };
            let remap = if client_replaced {
                match remap_client(
                    &root,
                    &deps,
                    &list_dir,
                    source,
                    &version,
                    target,
                    &plan,
                    &sender,
                )
                .await?
                {
                    Some(namespace) => crate::repair::Remap::Namespace(namespace),
                    None => crate::repair::Remap::Unobfuscated,
                }
            } else {
                // The jar was already there; do not claim it was remapped now.
                crate::repair::Remap::Untouched
            };

            // The aria2 list only says what to fetch; natives jars also have to
            // be unpacked, or a pre-1.19 launch looks for a `<id>-natives`
            // directory nothing created.
            let mut unpacked = 0usize;
            for extraction in &plan.extractions {
                unpacked += crate::jar::extract_natives(
                    &client.root_dir().join(&extraction.jar),
                    &client.root_dir().join(&extraction.into),
                )?;
            }
            if unpacked > 0 {
                let _ = sender.send(InstallEvent::Log(format!(
                    "解压 natives：{unpacked} 个文件"
                )));
            }

            if let Some(pack) = &options.pack {
                let written = install_overrides(client.root_dir(), &plan.id, pack)?;
                if written > 0 {
                    let _ = sender.send(InstallEvent::Log(format!(
                        "整合包覆盖文件：{written} 个"
                    )));
                }
                crate::modpack::write_metadata(client.root_dir(), &plan.id, pack)?;
            }

            // The game writes its language choice in `options.txt` under its
            // own game directory, which for Aotium is the version directory.
            // Setting it here means a fresh install opens in Simplified Chinese
            // without a first-launch trip through the language menu.
            let language = language_code(client.root_dir(), &plan.id, &version);
            set_language(client.root_dir(), &plan.id, language)?;
            let _ = sender.send(InstallEvent::Log(format!(
                "游戏语言：简体中文（lang:{language}）"
            )));

            // Record the final hash of every jar now that normalization and the
            // remap are done. A repair checks jars against this file; the plan's
            // Mojang SHA-1 only describes the raw download.
            crate::repair::record_install_jars(client.root_dir(), &plan, remap)?;

            let _ = sender.send(InstallEvent::Finished {
                version: plan.id.clone(),
                loader: loader_version.map(|v| format!("{} {v}", loader.label())),
                bytes: total_bytes,
            });
            Ok(())
        })
    })
}

/// Rewrite the freshly installed client jar into readable class names.
///
/// Every failure is returned: the install reports the version as failed rather
/// than leaving an unmapped instance behind.
#[allow(clippy::too_many_arguments)]
async fn remap_client(
    root: &std::path::Path,
    deps: &std::path::Path,
    cache: &std::path::Path,
    source: Source,
    version: &str,
    target: crate::mappings::Target,
    plan: &mdt::plan::DownloadPlan,
    sender: &Sender<InstallEvent>,
) -> Result<Option<&'static str>> {
    let jar = root
        .join("versions")
        .join(&plan.id)
        .join(format!("{}.jar", plan.id));
    if !jar.is_file() {
        return Err(Error::missing(format!(
            "重映射：找不到客户端 jar {}",
            jar.display()
        )));
    }
    let log = sender.clone();
    remap_jar(
        root,
        deps,
        cache,
        source,
        version,
        target,
        &jar,
        library_classpath(root, plan),
        move |line| {
            let _ = log.send(InstallEvent::Log(line));
        },
    )
    .await
}

/// The library jars a plan links against, as the remapper's classpath.
///
/// They let it see which methods override something outside the mappings
/// (`toString`, interface defaults), so those are recognised instead of renamed
/// by accident.
pub(crate) fn library_classpath(
    root: &std::path::Path,
    plan: &mdt::plan::DownloadPlan,
) -> Vec<PathBuf> {
    let libraries = root.join("libraries");
    plan.entries
        .iter()
        .map(|entry| root.join(&entry.path))
        .filter(|path| {
            path.starts_with(&libraries)
                && path.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("jar"))
        })
        .collect()
}

/// Rewrite `jar` with the mappings for `mc_version`.
///
/// Shared by install and repair: both end with a freshly downloaded client jar
/// that has to be remapped before its hash is recorded, and neither may leave an
/// unmapped jar behind. The mappings are resolved by version — Mojang's ProGuard
/// file from the version JSON (1.14.4+), or Feather's Tiny v2 file for the older,
/// MCP-era releases; a version whose JSON has no mappings and is not that old is
/// already unobfuscated and is left alone.
///
/// `target` selects the namespace: `named` for a plain install, `intermediary`
/// for a Fabric profile, Calamus for an Ornithe one. A loader profile has to be
/// in the loader's own runtime namespace, and the jar is stamped with it
/// afterwards so the launch knows to declare it
/// (`fabric.gameMappingNamespace`) and the loader skips remapping.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn remap_jar(
    root: &std::path::Path,
    deps: &std::path::Path,
    cache: &std::path::Path,
    source: Source,
    mc_version: &str,
    target: crate::mappings::Target,
    jar: &std::path::Path,
    classpath: Vec<PathBuf>,
    log: impl Fn(String) + Send + 'static,
) -> Result<Option<&'static str>> {
    let client = MdtClient::builder()
        .mirror(source.to_mdt())
        .root_dir(root)
        .list_dir(cache)
        .build()
        .map_err(|error| Error::internal(format!("重映射：无法初始化下载器：{error}")))?;
    // Calamus comes from Ornithe's own Maven and covers versions Mojang's
    // manifest no longer lists, so the version JSON is only needed for the
    // mapping sets that quote it (Mojang's ProGuard file).
    let json = if target == crate::mappings::Target::Calamus {
        None
    } else {
        let (_, json) =
            mdt::manifest::fetch_version_json(client.downloader(), client.mirror(), mc_version)
                .await
                .map_err(|error| {
                    Error::network(format!("重映射：无法读取 {mc_version} 的版本清单：{error}"))
                })?;
        Some(json)
    };
    let http = crate::http::async_client()?;
    let Some(mappings) = crate::mappings::resolve(
        mc_version,
        target,
        json.as_ref(),
        cache,
        client.mirror(),
        &http,
    )
    .await?
    else {
        log(format!("重映射：{mc_version} 的核心文件没有混淆，跳过"));
        return Ok(None);
    };

    let (java, _) = crate::launch::find_java(&deps.join(crate::paths::JAVA))?;
    let tool = crate::tinyremapper::installed(deps)
        .ok_or_else(|| Error::missing("还没安装 TinyRemapper，请先在依赖页安装它".to_string()))?;
    log(format!(
        "重映射：{}（{} 个库）…",
        mappings.label,
        classpath.len()
    ));
    let request = crate::remap::Request {
        java,
        tool,
        input: jar.to_path_buf(),
        mappings: mappings.path,
        from: mappings.from.to_string(),
        to: mappings.to.to_string(),
        classpath,
    };
    let namespace = mappings.to;
    tokio::task::spawn_blocking(move || {
        crate::remap::run(&request, log)?;
        Ok::<_, Error>(())
    })
    .await
    .map_err(|error| Error::internal(format!("重映射线程异常结束：{error}")))??;
    // The launch reads this to know what the jar already is; a loader profile
    // rewritten into `intermediary` must say so, or the loader remaps it again
    // from `official` and finds nothing.
    crate::jar::stamp_mapping_namespace(jar, namespace)?;
    Ok(Some(namespace))
}

/// A jar that an install forces into `mods/`.
struct ModFile {
    /// File name under `mods/`.
    name: String,
    url: String,
    size: u64,
    /// `None` when the source publishes no digest this launcher can check.
    sha1: Option<String>,
}

/// Add the loader's API jar to the download list.
///
/// Fabric brings Fabric API, Ornithe brings the Standard Libraries. Returns
/// whether the plan grew, because the caller has to write the aria2 list again
/// when it did: MDT wrote it before this step ran.
///
/// Nothing here can fail the install. The API is mandatory in the sense that
/// every loader install asks for it, but a metadata or network hiccup must not
/// throw away the several hundred megabytes that are about to be downloaded, so
/// a failure is reported loudly and the install continues without it.
async fn add_api(
    plan: &mut mdt::plan::DownloadPlan,
    loader: Loader,
    mc_version: &str,
    sender: &Sender<InstallEvent>,
) -> bool {
    match loader {
        Loader::Fabric => add_fabric_api(plan, mc_version, sender).await,
        Loader::Ornithe => add_osl(plan, mc_version, sender).await,
        Loader::None => false,
    }
}

/// The Ornithe Standard Libraries bundle.
async fn add_osl(
    plan: &mut mdt::plan::DownloadPlan,
    mc_version: &str,
    sender: &Sender<InstallEvent>,
) -> bool {
    let _ = sender.send(InstallEvent::Log("Ornithe 标准库：解析版本…".to_string()));
    let osl = match crate::ornithe::osl(mc_version).await {
        Ok(Some(osl)) => osl,
        Ok(None) => {
            let _ = sender.send(InstallEvent::Log(format!(
                "Ornithe 标准库：没有适用于 {mc_version} 的版本 —— 未安装（缺少 API 的模组会报错）"
            )));
            return false;
        }
        Err(error) => {
            let _ = sender.send(InstallEvent::Log(format!(
                "Ornithe 标准库：获取失败（{error}）—— 未安装（缺少 API 的模组会报错）"
            )));
            return false;
        }
    };
    let _ = sender.send(InstallEvent::Log(format!(
        "Ornithe 标准库 {}（{}）",
        osl.version,
        crate::discover::human_size(osl.size)
    )));
    push_mod(
        plan,
        ModFile {
            name: osl.file_name(),
            url: osl.url,
            size: osl.size,
            sha1: osl.sha1,
        },
    )
}

async fn add_fabric_api(
    plan: &mut mdt::plan::DownloadPlan,
    mc_version: &str,
    sender: &Sender<InstallEvent>,
) -> bool {
    let _ = sender.send(InstallEvent::Log("Fabric API：解析版本…".to_string()));
    let api = match crate::fabric_api::resolve(mc_version).await {
        Ok(Some(api)) => api,
        Ok(None) => {
            let _ = sender.send(InstallEvent::Log(format!(
                "Fabric API：没有适用于 {mc_version} 的版本 —— 未安装（缺少 API 的模组会报错）"
            )));
            return false;
        }
        Err(error) => {
            let _ = sender.send(InstallEvent::Log(format!(
                "Fabric API：获取失败（{error}）—— 未安装（缺少 API 的模组会报错）"
            )));
            return false;
        }
    };
    let _ = sender.send(InstallEvent::Log(format!(
        "Fabric API {}（{}，{}）",
        api.version,
        api.origin.label(),
        crate::discover::human_size(api.size)
    )));
    push_mod(
        plan,
        ModFile {
            name: api.file_name(),
            url: api.url,
            size: api.size,
            sha1: api.sha1,
        },
    )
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
            return Err(Error::io(format!("无法读取 {}", path.display()), error));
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
    crate::fsutil::write_atomic(&path, body.as_bytes(), false)
        .map_err(|error| Error::io(format!("无法写入 {}", path.display()), error))
}

/// An ordinary loader instance moved out of the way while a pack is staged.
struct PreservedInstance {
    backup: PathBuf,
    original: PathBuf,
}

/// Move an existing `<mc>-fabric-<loader>` instance out of the pack's staging
/// path. The pack installer must create a fresh profile there, then rename it
/// to the pack id and put the ordinary instance back.
fn preserve_instance(
    root: &std::path::Path,
    standard_id: &str,
) -> Result<Option<PreservedInstance>> {
    let original = root.join("versions").join(standard_id);
    if !original.is_dir() {
        return Ok(None);
    }
    let staging = root.join(".aotium-staging");
    std::fs::create_dir_all(&staging)
        .map_err(|error| Error::io(format!("无法创建 {}", staging.display()), error))?;
    let mut backup = staging.join(standard_id);
    let mut suffix = 2;
    while backup.exists() {
        backup = staging.join(format!("{standard_id}-{suffix}"));
        suffix += 1;
    }
    std::fs::rename(&original, &backup).map_err(|error| {
        Error::io(
            format!(
                "无法暂存已有实例 {} 到 {}",
                original.display(),
                backup.display()
            ),
            error,
        )
    })?;
    Ok(Some(PreservedInstance { backup, original }))
}

/// Put the preserved instance back, removing a partial loader profile first.
fn restore_instance(preserved: Option<PreservedInstance>) -> Result<()> {
    let Some(preserved) = preserved else {
        return Ok(());
    };
    if preserved.original.exists() {
        std::fs::remove_dir_all(&preserved.original).map_err(|error| {
            Error::io(
                format!("无法移除临时实例 {}", preserved.original.display()),
                error,
            )
        })?;
    }
    std::fs::rename(&preserved.backup, &preserved.original).map_err(|error| {
        Error::io(
            format!(
                "无法恢复实例 {} 从 {}",
                preserved.original.display(),
                preserved.backup.display()
            ),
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
fn rename_plan(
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
        return Err(Error::busy(format!(
            "实例目录已存在：{}",
            new_dir.display()
        )));
    }
    std::fs::rename(&old_dir, &new_dir).map_err(|error| {
        Error::io(
            format!("无法把 {} 移动到 {}", old_dir.display(), new_dir.display()),
            error,
        )
    })?;

    let old_json = new_dir.join(format!("{old_id}.json"));
    let new_json = new_dir.join(format!("{new_id}.json"));
    let text = std::fs::read_to_string(&old_json)
        .map_err(|error| Error::io(format!("无法读取 {}", old_json.display()), error))?;
    let mut profile: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| Error::invalid(format!("版本文件无法解析：{error}")))?;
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
        .map_err(|error| Error::internal(format!("无法写入版本文件：{error}")))?;
    crate::fsutil::write_atomic(&new_json, &body, false)
        .map_err(|error| Error::io(format!("无法写入 {}", new_json.display()), error))?;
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
                        format!("无法把 {} 移动到 {}", from.display(), to.display()),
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
fn add_pack_files(plan: &mut mdt::plan::DownloadPlan, pack: &crate::modpack::Pack) -> usize {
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
fn install_overrides(
    root: &std::path::Path,
    instance: &str,
    pack: &crate::modpack::Pack,
) -> Result<usize> {
    let dir = root.join("versions").join(instance);
    for file in &pack.overrides {
        let target = dir.join(&file.path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| Error::io(format!("无法创建 {}", parent.display()), error))?;
        }
        std::fs::write(&target, &file.data)
            .map_err(|error| Error::io(format!("无法写入 {}", target.display()), error))?;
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
fn push_mod(plan: &mut mdt::plan::DownloadPlan, file: ModFile) -> bool {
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
fn drop_present(plan: &mut mdt::plan::DownloadPlan, root: &std::path::Path) -> usize {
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
            Error::network(format!(
                "获取 {} 版本列表失败: {error}",
                loader.display_name()
            ))
        })?;
    versions
        .loader
        .first()
        .map(|entry| entry.version.clone())
        .ok_or_else(|| {
            Error::missing(format!(
                "{} 没有适用于 {mc_version} 的版本",
                loader.display_name()
            ))
        })
}

/// Turn an [`MdtError`] into something a user can act on.
fn describe(error: &MdtError) -> Error {
    match error {
        MdtError::VersionNotFound(version) => {
            Error::missing(format!("镜像里没有版本 {version}（换一个镜像或检查拼写）"))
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
        .map_err(|error| Error::internal(format!("无法创建下载客户端：{error}")))
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    // A multi-thread runtime, not `current_thread`: the install drives dozens of
    // concurrent transfers while SHA-1 verification and JAR rewriting run beside
    // them, and both used to compete for the single reactor thread.
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|error| Error::internal(format!("无法创建异步运行时: {error}")))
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
            format!("，最大 {} ({name})", crate::discover::human_size(size))
        });
        self.send(InstallEvent::Log(format!(
            "元数据：{downloaded} 个文件，{}，{}/s{largest}",
            crate::discover::human_size(total_bytes),
            crate::discover::human_size(per_second as u64),
        )));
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
