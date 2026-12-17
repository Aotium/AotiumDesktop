//! Verify an installed version and repair only the files that are wrong.
//!
//! MDT still owns the metadata: the repair rebuilds the same plan as an install
//! and then checks the files on disk. Normalized/patched/remapped jars cannot be
//! checked against Mojang's original SHA-1, so successful installs record the
//! final hashes of every jar in `.aotium-integrity.json`. Non-jar resources
//! (assets, indexes, logging config) keep using the plan's original hashes.
//!
//! The client jar is the one jar the repair cannot simply replace: a
//! re-downloaded copy is Mojang's raw, obfuscated file. It goes through the same
//! remap step an install uses, and the state remembers what that step produced
//! (`mapping`).
//!
//! Two cases need the jar fetched again rather than remapped in place: a jar
//! whose stamp names the wrong namespace (remapping it again would find none of
//! the names), and a jar the recorded state says was written by a build with
//! different bookkeeping. The plan's entry is put back on the download list and
//! aria2 fetches the raw file first. An instance installed before the remap step
//! existed is different: its jar is the untouched download, so it is remapped
//! where it lies.
//!
//! An instance installed before that sidecar existed gets a conservative
//! baseline: existing jars are recorded as-is, so the repair does not mass
//! redownload the whole library set just to change their signatures. Missing
//! jars are still repaired, and later repairs can check every jar.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::time::Instant;

use mdt::{MdtClient, ModLoader, ProgressReporter};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::install::Source;

const STATE_FILE: &str = ".aotium-integrity.json";
const STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct IntegrityState {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    files: BTreeMap<String, FileState>,
    /// Whether the client jar has been rewritten into readable class names.
    ///
    /// Installs before this step existed have the field missing (and therefore
    /// `false`), which is what tells a repair to remap once, even though the
    /// jar's recorded hash still matches: the bytes only change when the names
    /// do.
    #[serde(default)]
    remapped: bool,
    /// The namespace that rewrite produced: `named`, `intermediary`, `none`
    /// (the jar shipped unobfuscated), or empty for an install that predates
    /// this bookkeeping.
    ///
    /// A repair uses it to tell "already done" from "done by a build that wrote
    /// the wrong namespace" without guessing from the version.
    #[serde(default)]
    mapping: String,
}

impl IntegrityState {
    /// Record the namespace the client jar now carries.
    fn set_mapping(&mut self, namespace: Option<&str>) {
        self.mapping = namespace.unwrap_or("none").to_string();
        self.remapped = true;
    }
}

/// What an install did to the client jar's names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remap {
    /// Rewritten into this namespace.
    Namespace(&'static str),
    /// Nothing to rewrite: the core files shipped unobfuscated.
    Unobfuscated,
    /// This run did not replace the jar; the previous answer stands.
    Untouched,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct FileState {
    pub(crate) size: u64,
    pub(crate) sha1: Option<String>,
}

/// What the repair worker reports.
#[derive(Debug)]
pub enum Event {
    /// A line for the log pane.
    Log(String),
    /// Nothing left to fix.
    Finished {
        version: String,
        repaired: usize,
        checked: usize,
        seconds: f64,
    },
    Failed(String),
}

/// Check one installed version and repair the files that do not match.
///
/// `dir` is the directory name under `versions/`; `list_dir` is where the
/// temporary download list lives (`data/cache` from the GUI).
pub fn spawn(
    root: PathBuf,
    deps: PathBuf,
    list_dir: Option<PathBuf>,
    source: Source,
    dir: String,
) -> Receiver<Event> {
    crate::task::spawn_reporter(
        "aotium-repair",
        |error| Event::Failed(error.user_message()),
        move |sender| {
            // A cleanup sweep must not delete libraries while this repair writes
            // them, and two repairs/installs must not write one directory at once.
            let _maintenance = crate::task::read();
            let reporter = Reporter { sender };
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|error| {
                    Error::internal(t!("core_repair_001", error = error).to_string())
                })?;
            runtime.block_on(repair(&root, &deps, list_dir, source, &dir, &reporter))
        },
    )
}

#[derive(Clone)]
struct Reporter {
    sender: Sender<Event>,
}

impl Reporter {
    fn log(&self, line: impl Into<String>) {
        let _ = self.sender.send(Event::Log(line.into()));
    }
}

impl ProgressReporter for Reporter {
    fn status(&self, line: &str) {
        self.log(line.to_string());
    }

    fn progress(&self, _done: usize, _total: usize) {}

    fn finish(&self) {}
}

async fn repair(
    root: &Path,
    deps: &Path,
    list_dir: Option<PathBuf>,
    source: Source,
    version_dir: &str,
    report: &Reporter,
) -> Result<()> {
    let started = Instant::now();
    let list_dir = list_dir.unwrap_or_else(|| root.join(mdt::plan::LIST_DIR));
    let dir = root.join("versions").join(version_dir);
    if !dir.is_dir() {
        return Err(Error::missing(
            t!("core_repair_002", arg1 = dir.display()).to_string(),
        ));
    }

    let (plan, base_version, loader) =
        plan_for_installed(root, &list_dir, source, version_dir, report).await?;
    if plan.id != version_dir {
        return Err(Error::invalid(
            t!("core_repair_003", version_dir = version_dir, arg1 = plan.id).to_string(),
        ));
    }
    report.log(
        t!(
            "core_repair_004",
            arg1 = plan.entries.len(),
            arg2 = base_version
        )
        .to_string(),
    );

    let state_path = dir.join(STATE_FILE);
    let previous = load_state(&state_path);
    let mut state = previous.clone().unwrap_or_default();
    let mut bad = Vec::new();
    let legacy = previous.is_none();

    for entry in &plan.entries {
        let path = root.join(&entry.path);
        if is_jar(&entry.path) {
            if let Some(record) = state.files.get(&state_key(&entry.path)) {
                if !matches_record(&path, record) {
                    bad.push(entry.clone());
                }
            } else if legacy {
                // No post-install baseline. Trust a jar that is present and
                // record its current hash; a missing jar still needs repair.
                if let Some(record) = current_record(&path) {
                    state.files.insert(state_key(&entry.path), record);
                } else {
                    bad.push(entry.clone());
                }
            } else {
                // A jar from a new plan revision (e.g. an updated Fabric API)
                // has no record yet; download it and then establish the state.
                bad.push(entry.clone());
            }
        } else if !matches_plan(&path, entry) {
            bad.push(entry.clone());
        }
    }

    if legacy {
        report.log(t!("core_repair_005").to_string());
    }

    for entry in bad.iter().take(12) {
        report.log(t!("core_repair_006", arg1 = entry.path.display()).to_string());
    }
    if bad.len() > 12 {
        report.log(t!("core_repair_007", arg1 = bad.len() - 12).to_string());
    }

    // What the client jar should say it is. A loader profile must be in the
    // loader's namespace; everything else is named. The jar's own stamp is the
    // truth: a jar installed before this step has none, and a jar remapped by an
    // older launcher that wrote the wrong namespace has the wrong one.
    let client_jar = root
        .join("versions")
        .join(version_dir)
        .join(format!("{version_dir}.jar"));
    let expected = match loader {
        // Calamus names its namespace `intermediary` too, which is what the
        // loader compares against.
        crate::install::Loader::Ornithe => "intermediary",
        crate::install::Loader::Fabric if crate::mappings::has_intermediary(&base_version) => {
            "intermediary"
        }
        _ => "named",
    };
    let client_entry = PathBuf::from("versions")
        .join(version_dir)
        .join(format!("{version_dir}.jar"));
    let client_bad = bad.iter().any(|entry| entry.path == client_entry);
    let stamp = crate::jar::mapping_namespace(&client_jar);

    // The recorded namespace separates "already done" from "done by a build
    // that wrote the wrong one". An empty mapping predates the bookkeeping, so
    // the jar's own stamp is all there is; `none` means the version ships
    // unobfuscated and no namespace is expected at all.
    let stamp_wrong = stamp_is_wrong(state.remapped, &state.mapping, stamp.as_deref(), expected);

    // A wrong stamp cannot be fixed in place: the official names are gone from
    // the jar, so remapping it again would match nothing. Put the plan's entry
    // back on the download list and let aria2 fetch the raw jar first.
    if stamp_wrong && !client_bad {
        if let Some(entry) = plan.entries.iter().find(|entry| entry.path == client_entry) {
            report.log(t!("core_repair_008", expected = expected).to_string());
            bad.push(entry.clone());
        }
    }
    // Forcing the entry above changes the answer the remap step depends on.
    let client_bad = bad.iter().any(|entry| entry.path == client_entry);

    if bad.is_empty() {
        // An instance installed before the remap step has nothing wrong on
        // disk, but its client jar still carries obfuscated names. It is the
        // raw download, so remapping in place is correct.
        if !state.remapped {
            let namespace = remap_client(
                root,
                deps,
                &list_dir,
                source,
                version_dir,
                &base_version,
                loader,
                &plan,
                report,
            )
            .await?;
            state.set_mapping(namespace);
        }
        record_jars(root, &plan, &mut state)?;
        save_state(&state_path, &state)?;
        report.log(t!("core_repair_009").to_string());
        send_finished(report, version_dir, 0, plan.entries.len(), &started);
        return Ok(());
    }

    let Some(binary) = crate::aria2::installed(deps) else {
        return Err(Error::missing(t!("core_repair_010").to_string()));
    };

    let repair_plan = mdt::plan::DownloadPlan::new(format!("{}-repair", plan.id), bad.clone());
    let list = repair_plan
        .write(root, &list_dir)
        .await
        .map_err(|error| Error::internal(t!("core_repair_011", error = error).to_string()))?;
    report.log(
        t!(
            "core_repair_012",
            arg1 = bad.len(),
            arg2 = crate::discover::human_size(bad.iter().map(|entry| entry.size).sum())
        )
        .to_string(),
    );

    report.log(t!("core_repair_013", arg1 = binary.display()).to_string());
    let exit = crate::aria2::run_list(&binary, &list, root, std::process::id(), |file| {
        report.log(file);
    })
    .map_err(|error| Error::internal(t!("core_repair_014", error = error).to_string()))?;
    report.log(t!("core_repair_015", exit = exit).to_string());

    // A downloaded jar arrives as Mojang's original signed jar. Apply the same
    // post-download transforms as install before recording its final hash.
    let mut jar_failed = BTreeSet::new();
    for entry in &bad {
        if !is_jar(&entry.path) {
            continue;
        }
        let path = root.join(&entry.path);
        if !path.is_file() {
            jar_failed.insert(state_key(&entry.path));
            continue;
        }
        // A failed or skipped aria2 transfer must not be blessed below. Jars
        // are still Mojang's raw download at this point, so the plan's hash is
        // the right check; normalization runs only after it passes.
        if !matches_plan(&path, entry) {
            report.log(t!("core_repair_016", arg1 = entry.path.display()).to_string());
            jar_failed.insert(state_key(&entry.path));
            continue;
        }
        if let Err(problem) = crate::jar::normalize_at(&path) {
            report.log(
                t!(
                    "core_repair_017",
                    arg1 = entry.path.display(),
                    problem = problem
                )
                .to_string(),
            );
            jar_failed.insert(state_key(&entry.path));
        }
    }

    // The re-downloaded client jar is Mojang's raw file. Rewrite its names now,
    // before any hash is recorded: a failure fails the repair, exactly like an
    // install.
    if client_bad || !state.remapped {
        let namespace = remap_client(
            root,
            deps,
            &list_dir,
            source,
            version_dir,
            &base_version,
            loader,
            &plan,
            report,
        )
        .await?;
        state.set_mapping(namespace);
    }

    // Check the subset again: non-jars against the plan, jars after the
    // normalize pass. A jar that is still absent or failed to normalize is not
    // blessed.
    let mut still_bad = Vec::new();
    for entry in &bad {
        let path = root.join(&entry.path);
        if is_jar(&entry.path) {
            if jar_failed.contains(&state_key(&entry.path)) || current_record(&path).is_none() {
                still_bad.push(entry.clone());
            }
        } else if !matches_plan(&path, entry) {
            still_bad.push(entry.clone());
        }
    }
    if !still_bad.is_empty() {
        for entry in still_bad.iter().take(12) {
            report.log(t!("core_repair_018", arg1 = entry.path.display()).to_string());
        }
        return Err(Error::integrity(
            t!("core_repair_019", arg1 = still_bad.len()).to_string(),
        ));
    }

    // The plan knows which downloaded jars are natives archives. Re-extract the
    // whole set: it is idempotent and covers a jar that was replaced above.
    let mut unpacked = 0usize;
    for extraction in &plan.extractions {
        unpacked +=
            crate::jar::extract_natives(&root.join(&extraction.jar), &root.join(&extraction.into))?;
    }
    if unpacked > 0 {
        report.log(t!("core_repair_020", unpacked = unpacked).to_string());
    }

    record_jars(root, &plan, &mut state)?;
    save_state(&state_path, &state)?;
    send_finished(report, version_dir, bad.len(), plan.entries.len(), &started);
    Ok(())
}

/// Rewrite the installed client jar through the same path an install uses.
///
/// `base_version` is the Minecraft release the mappings belong to;
/// `version_dir` is the profile directory (which may carry a loader suffix).
#[allow(clippy::too_many_arguments)]
async fn remap_client(
    root: &Path,
    deps: &Path,
    cache: &Path,
    source: Source,
    version_dir: &str,
    base_version: &str,
    loader: crate::install::Loader,
    plan: &mdt::plan::DownloadPlan,
    report: &Reporter,
) -> Result<Option<&'static str>> {
    // A loader profile is rewritten into the loader's own namespace; a plain
    // install gets readable names. Ornithe's namespace is Calamus, which names
    // the same classes differently from Fabric's set.
    use crate::install::Loader;
    let target = match loader {
        Loader::Ornithe => crate::mappings::Target::Calamus,
        Loader::Fabric if crate::mappings::has_intermediary(base_version) => {
            crate::mappings::Target::Intermediary
        }
        _ => crate::mappings::Target::Named,
    };
    let jar = root
        .join("versions")
        .join(version_dir)
        .join(format!("{version_dir}.jar"));
    if !jar.is_file() {
        return Err(Error::missing(
            t!("core_repair_021", arg1 = jar.display()).to_string(),
        ));
    }
    report.log(t!("core_repair_022").to_string());
    let log = report.clone();
    crate::install::remap_jar(
        root,
        deps,
        cache,
        source,
        base_version,
        target,
        &jar,
        crate::install::library_classpath(root, plan),
        move |line| log.log(line),
    )
    .await
}

fn send_finished(
    report: &Reporter,
    version: &str,
    repaired: usize,
    checked: usize,
    started: &Instant,
) {
    let _ = report.sender.send(Event::Finished {
        version: version.to_string(),
        repaired,
        checked,
        seconds: started.elapsed().as_secs_f64(),
    });
}

/// Rebuild the MDT plan for an already installed version.
async fn plan_for_installed(
    root: &Path,
    list_dir: &Path,
    source: Source,
    dir_name: &str,
    report: &Reporter,
) -> Result<(mdt::plan::DownloadPlan, String, crate::install::Loader)> {
    let version_dir = root.join("versions").join(dir_name);
    let json_path = version_dir.join(format!("{dir_name}.json"));
    let text = std::fs::read_to_string(&json_path).map_err(|error| {
        Error::io(
            t!("core_repair_023", arg1 = json_path.display()).to_string(),
            error,
        )
    })?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| Error::invalid(t!("core_repair_024", error = error).to_string()))?;
    let id = value
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(dir_name);
    if id != dir_name {
        return Err(Error::invalid(
            t!("core_repair_025", id = id, dir_name = dir_name).to_string(),
        ));
    }
    if let Some(parent) = value
        .get("inheritsFrom")
        .and_then(serde_json::Value::as_str)
    {
        return Err(Error::invalid(
            t!("core_repair_026", parent = parent).to_string(),
        ));
    }
    let base = crate::discover::base_from_id(id).to_string();

    let marker = value.get("mdtLoader");
    let marker_id = marker
        .and_then(|marker| marker.get("id"))
        .and_then(serde_json::Value::as_str);
    let marker_version = marker
        .and_then(|marker| marker.get("version"))
        .and_then(serde_json::Value::as_str);
    let loader = match (marker_id, marker_version) {
        (Some("fabric"), Some(version)) => {
            Some((crate::install::Loader::Fabric, version.to_string()))
        }
        (Some("ornithe"), Some(version)) => {
            Some((crate::install::Loader::Ornithe, version.to_string()))
        }
        (None, _) => None,
        _ => {
            return Err(Error::invalid(t!("core_repair_027").to_string()));
        }
    };

    // MDT names the version directory it writes. Refuse a directory whose name
    // the rebuilt plan would not reproduce *before* planning, because planning
    // creates that directory and its version JSON as a side effect.
    let expected_id = match &loader {
        Some((crate::install::Loader::Fabric, loader_version)) => {
            mdt::installer::installer_version_id(&base, ModLoader::Fabric, loader_version)
        }
        Some((crate::install::Loader::Ornithe, loader_version)) => {
            crate::ornithe::version_id(&base, loader_version)
        }
        _ => base.clone(),
    };
    if expected_id != dir_name {
        return Err(Error::invalid(
            t!(
                "core_repair_028",
                dir_name = dir_name,
                expected_id = expected_id
            )
            .to_string(),
        ));
    }

    let client = MdtClient::builder()
        .mirror(source.to_mdt())
        .root_dir(root)
        .list_dir(list_dir)
        // Matches install, so the plan does not demand languages the install
        // deliberately skipped.
        .asset_language("zh_cn")
        .progress_reporter(report.clone())
        .build()
        .map_err(|error| Error::internal(t!("core_repair_029", error = error).to_string()))?;

    let plan = match &loader {
        Some((crate::install::Loader::Fabric, loader_version)) => {
            report.log(t!("core_repair_030", loader_version = loader_version).to_string());
            client
                .plan_loader(&base, ModLoader::Fabric, loader_version)
                .await
                .map_err(|error| {
                    Error::network(t!("core_repair_031", base = base, error = error).to_string())
                })?
        }
        Some((crate::install::Loader::Ornithe, loader_version)) => {
            report.log(t!("core_repair_032", loader_version = loader_version).to_string());
            let plan = crate::ornithe::plan(&client, &base, loader_version).await?;
            plan.write(client.root_dir(), list_dir)
                .await
                .map_err(|error| {
                    Error::internal(t!("core_repair_033", error = error).to_string())
                })?;
            plan
        }
        _ => client.plan_vanilla(&base).await.map_err(|error| {
            Error::network(t!("core_repair_034", base = base, error = error).to_string())
        })?,
    };

    // Repair only the game tree. Modrinth mods are deliberately left out:
    // resolving "latest" during a repair could add a second copy of a mod
    // beside the installed one.
    Ok((
        plan,
        base,
        loader
            .map(|(loader, _)| loader)
            .unwrap_or(crate::install::Loader::None),
    ))
}

pub(crate) fn is_jar(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("jar"))
}

/// Whether the client jar has to be fetched again before it can be remapped.
///
/// Remapping in place only works on the raw download: once a jar carries a
/// namespace, the official names it would be matched against are gone.
///
/// The recorded `mapping` is what says the jar was produced by a build that knew
/// what it was doing. An empty value is an install from before that bookkeeping,
/// and a stamp alone cannot be trusted there: a build whose converter wrote the
/// descriptors in the wrong namespace still stamped its half-renamed result
/// `named`. Those jars are fetched again once, and every later repair trusts the
/// record.
fn stamp_is_wrong(remapped: bool, mapping: &str, stamp: Option<&str>, expected: &str) -> bool {
    if !remapped || mapping == "none" {
        return false;
    }
    if mapping.is_empty() {
        // No provenance. A `named` jar may have come from the converter with the
        // descriptor bug, so fetch the raw file; an `intermediary` jar can only
        // have come from Fabric's published mappings, which were never wrong.
        return stamp != Some("intermediary");
    }
    stamp != Some(expected)
}

/// The key a destination has in the integrity state, independent of platform.
pub(crate) fn state_key(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn current_record(path: &Path) -> Option<FileState> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() == 0 {
        return None;
    }
    Some(FileState {
        size: metadata.len(),
        sha1: crate::fsutil::sha1_file(path).ok(),
    })
}

pub(crate) fn matches_record(path: &Path, record: &FileState) -> bool {
    let Some(actual) = current_record(path) else {
        return false;
    };
    actual.size == record.size
        && record
            .sha1
            .as_deref()
            .is_none_or(|expected| actual.sha1.as_deref() == Some(expected))
}

pub(crate) fn matches_plan(path: &Path, entry: &mdt::plan::PlanEntry) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !entry.size_match(metadata.len()) {
        return false;
    }
    entry.sha1.as_deref().is_none_or(|expected| {
        crate::fsutil::sha1_file(path)
            .ok()
            .as_deref()
            .is_some_and(|actual| actual == expected)
    })
}

fn record_jars(
    root: &Path,
    plan: &mdt::plan::DownloadPlan,
    state: &mut IntegrityState,
) -> Result<()> {
    state.version = STATE_VERSION;
    for entry in &plan.entries {
        if !is_jar(&entry.path) {
            continue;
        }
        if let Some(record) = current_record(&root.join(&entry.path)) {
            state.files.insert(state_key(&entry.path), record);
        }
    }
    Ok(())
}

fn load_state(path: &Path) -> Option<IntegrityState> {
    let text = std::fs::read_to_string(path).ok()?;
    let state: IntegrityState = serde_json::from_str(&text).ok()?;
    (state.version == STATE_VERSION).then_some(state)
}

fn save_state(path: &Path, state: &IntegrityState) -> Result<()> {
    let body = serde_json::to_vec_pretty(state)
        .map_err(|error| Error::internal(t!("core_repair_035", error = error).to_string()))?;
    crate::fsutil::write_atomic(path, &body, false).map_err(|error| {
        Error::io(
            t!("core_repair_036", arg1 = path.display()).to_string(),
            error,
        )
    })
}

/// Record the final jar hashes, and what the install did to the client jar.
///
/// Public because [`crate::install`] calls this once every jar rewrite is done.
///
/// [`Remap::Untouched`] keeps the previous answer: a reinstall must not bless
/// (or claim to have remapped) a jar it never touched.
pub fn record_install_jars(
    root: &Path,
    plan: &mdt::plan::DownloadPlan,
    remap: Remap,
) -> Result<()> {
    let version_dir = root.join("versions").join(&plan.id);
    let mut state = load_state(&version_dir.join(STATE_FILE)).unwrap_or_default();
    record_jars(root, plan, &mut state)?;
    match remap {
        Remap::Namespace(namespace) => state.set_mapping(Some(namespace)),
        Remap::Unobfuscated => state.set_mapping(None),
        Remap::Untouched => {}
    }
    save_state(&version_dir.join(STATE_FILE), &state)
}

/// The final (post-normalize, post-remap) state of every jar a finished install
/// recorded, merged across version directories.
///
/// The integrity state is per version, but the libraries and assets it covers are
/// shared by every version: installing Fabric after vanilla must know what the
/// vanilla install already proved before it downloads the same jars again. When
/// two versions disagree about one path the first record wins — the two only
/// differ if something outside the launcher rewrote a shared jar, and the plan's
/// own hash is then what the caller falls back to.
pub(crate) fn installed_jars(root: &Path) -> BTreeMap<String, FileState> {
    let mut records = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(root.join("versions")) else {
        return records;
    };
    for entry in entries.flatten() {
        let Some(state) = load_state(&entry.path().join(STATE_FILE)) else {
            continue;
        };
        for (path, file) in state.files {
            records.entry(path).or_insert(file);
        }
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jar_predicates_and_keys_are_safe() {
        assert!(is_jar(Path::new("a/b.JAR")));
        assert!(!is_jar(Path::new("a/b.json")));
        assert_eq!(state_key(Path::new("versions/x/a.jar")), "versions/x/a.jar");
    }

    #[test]
    fn a_state_file_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(STATE_FILE);
        let mut state = IntegrityState {
            version: STATE_VERSION,
            ..Default::default()
        };
        state.files.insert(
            "libraries/a.jar".into(),
            FileState {
                size: 3,
                sha1: Some("a9993e364706816aba3e25717850c26c9cd0d89d".into()),
            },
        );
        save_state(&path, &state).unwrap();
        let loaded = load_state(&path).unwrap();
        assert_eq!(loaded.version, STATE_VERSION);
        assert_eq!(loaded.files.len(), 1);
    }

    #[test]
    fn records_match_only_when_size_and_hash_agree() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.jar");
        std::fs::write(&path, b"abc").unwrap();
        let record = current_record(&path).unwrap();
        assert!(matches_record(&path, &record));
        std::fs::write(&path, b"abd").unwrap();
        assert!(!matches_record(&path, &record));
    }

    #[test]
    fn only_a_jar_with_a_foreign_namespace_is_fetched_again() {
        // A jar from before the remap step is the raw download: remap in place.
        assert!(!stamp_is_wrong(false, "", None, "named"));
        // Recorded as needing no namespace (26.x): never touch it.
        assert!(!stamp_is_wrong(true, "none", None, "named"));
        // The expected stamp: nothing to do.
        assert!(!stamp_is_wrong(true, "named", Some("named"), "named"));
        assert!(!stamp_is_wrong(
            true,
            "intermediary",
            Some("intermediary"),
            "intermediary"
        ));
        // Old bookkeeping: the stamp may belong to a half-renamed jar, so the
        // namespace it claims is not evidence. Fetch the raw jar once.
        assert!(stamp_is_wrong(true, "", None, "named"));
        assert!(stamp_is_wrong(true, "", Some("named"), "named"));
        // Fabric's published intermediary mappings never had the bug, so that
        // stamp is evidence enough and the 30 MB is not fetched again.
        assert!(!stamp_is_wrong(
            true,
            "",
            Some("intermediary"),
            "intermediary"
        ));
        // A loader profile written by the build that used `named`.
        assert!(stamp_is_wrong(true, "named", Some("named"), "intermediary"));
        // A stamp that does not match this profile at all.
        assert!(stamp_is_wrong(
            true,
            "intermediary",
            Some("intermediary"),
            "named"
        ));
    }

    #[test]
    fn a_state_without_the_remap_flag_reads_as_not_remapped() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(STATE_FILE);
        std::fs::write(&path, br#"{"version":1,"files":{}}"#).unwrap();
        let state = load_state(&path).unwrap();
        assert!(!state.remapped);
        assert!(state.mapping.is_empty(), "an old state knows no namespace");
        std::fs::write(&path, br#"{"version":1,"files":{},"remapped":true}"#).unwrap();
        assert!(load_state(&path).unwrap().remapped);
    }

    #[test]
    fn an_install_records_what_it_did_to_the_client_jar() {
        let tmp = tempfile::tempdir().unwrap();
        let version_dir = tmp.path().join("versions").join("1.20.1");
        std::fs::create_dir_all(&version_dir).unwrap();
        let plan = mdt::plan::DownloadPlan::new("1.20.1".to_string(), Vec::new());
        let state_path = version_dir.join(STATE_FILE);

        // A fresh install that rewrote the jar records its namespace.
        record_install_jars(tmp.path(), &plan, Remap::Namespace("named")).unwrap();
        let state = load_state(&state_path).unwrap();
        assert!(state.remapped);
        assert_eq!(state.mapping, "named");

        // An unobfuscated build records that no namespace is expected.
        record_install_jars(tmp.path(), &plan, Remap::Unobfuscated).unwrap();
        let state = load_state(&state_path).unwrap();
        assert!(state.remapped);
        assert_eq!(state.mapping, "none");

        // A reinstall that left the jar alone must not claim anything: start
        // from a state that was never remapped and record without remapping.
        std::fs::write(&state_path, br#"{"version":1,"files":{}}"#).unwrap();
        record_install_jars(tmp.path(), &plan, Remap::Untouched).unwrap();
        let state = load_state(&state_path).unwrap();
        assert!(
            !state.remapped,
            "a skipped remap must preserve the old answer"
        );
        assert!(state.mapping.is_empty());
    }

    #[test]
    fn an_old_state_version_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(STATE_FILE);
        std::fs::write(&path, br#"{"version":0,"files":{}}"#).unwrap();
        assert!(load_state(&path).is_none());
    }
}
