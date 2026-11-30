//! Reading a trained AOT cache next to a version.
//!
//! Training lives in [`crate::aot`]; this module decides whether the artifacts
//! are present, whether the exact JVM build they were trained with is still
//! installed, and which JVM options every AOT phase has to share.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// JVM options that training, assembly and replay all have to carry.
///
/// `-XX:+AOTStreamableObjects` makes the cache writer stream an object larger
/// than `MIN_GC_REGION_ALIGNMENT` (256 KiB) instead of refusing to archive it.
/// Sodium grows `sun.util.locale.BaseLocale`'s cache to a 262,160 B
/// `ConcurrentHashMap` node array — 16 bytes over that limit — and the array
/// sits deep in the object graph, where the writer cannot silently skip it, so
/// the assembly ends in `unrecoverable_writing_error`. It is a diagnostic flag,
/// hence the unlock in front of it.
///
/// The three command lines must agree. The configuration records flag state and
/// the JVM disables a cache whose recorded state differs, so a run that trained
/// with these options and replayed without them would lose the cache silently —
/// the most expensive failure mode this feature has.
pub(crate) const AOT_JVM_OPTIONS: [&str; 2] = [
    "-XX:+UnlockDiagnosticVMOptions",
    "-XX:+AOTStreamableObjects",
];

/// Puts [`AOT_JVM_OPTIONS`] at the front of a JVM command line exactly once.
///
/// Front is the only position that always works: `-XX:+AOTStreamableObjects` is
/// rejected unless `-XX:+UnlockDiagnosticVMOptions` was parsed first, and
/// anything behind the main class is an application argument, not a VM option.
/// Profiles that add `--add-exports` already pass the unlock themselves, so
/// existing copies are dropped before the pair is spliced in — one copy per
/// option keeps the training, assembly and replay lines comparable by eye.
pub(crate) fn ensure_aot_jvm_options(args: &mut Vec<String>) {
    args.retain(|arg| !AOT_JVM_OPTIONS.contains(&arg.as_str()));
    let mut options: Vec<String> = AOT_JVM_OPTIONS
        .iter()
        .map(|option| option.to_string())
        .collect();
    options.append(args);
    *args = options;
}

/// The AOT cache and the exact JVM it was trained with, if both still exist.
///
/// The metadata lives next to the cache in the version directory, so uninstall
/// removes both and a moved profile keeps working.
pub(super) struct AotSelection {
    pub(super) cache: PathBuf,
    pub(super) java: PathBuf,
    pub(super) java_major: u32,
    pub(super) unsigned_jar: PathBuf,
    pub(super) agent: PathBuf,
    /// The cache recorded its class path relative to the version directory.
    pub(super) classpath_relative: bool,
}

pub(super) fn aot_cache(
    version_dir: &Path,
    version_dir_name: &str,
    runtimes: &Path,
) -> Option<AotSelection> {
    match aot_lookup(version_dir, version_dir_name, runtimes) {
        AotLookup::Ready(selection) => Some(selection),
        AotLookup::Absent | AotLookup::Broken(_) => None,
    }
}

/// Whether a trained version's AOT cache can be used, for the launcher log.
///
/// `None` means the version was never trained (no cache artifacts); `Err` names
/// the artifact that is missing or stale, so a version that *was* trained does
/// not silently launch without its cache.
pub fn aot_status(
    version_dir: &Path,
    version_dir_name: &str,
    runtimes: &Path,
) -> Option<Result<String>> {
    match aot_lookup(version_dir, version_dir_name, runtimes) {
        AotLookup::Absent => None,
        AotLookup::Ready(selection) => Some(Ok(format!("Java {}", selection.java_major))),
        AotLookup::Broken(reason) => Some(Err(Error::invalid(reason))),
    }
}

/// One trained version's files, or why they cannot be used.
enum AotLookup {
    /// No `.aot` / `.aot.json` at all: the version was never trained.
    Absent,
    Ready(AotSelection),
    Broken(String),
}

#[derive(serde::Deserialize)]
struct AotMeta {
    java_major: u32,
    java_version: String,
    unsigned_jar: String,
    agent: String,
    /// Caches trained by older launchers recorded absolute class paths.
    #[serde(default)]
    classpath_relative: bool,
    /// Size of the client jar when training ran. A jar rewritten since (the
    /// normalization that drops signing residue) no longer matches the cache.
    #[serde(default)]
    unsigned_jar_size: Option<u64>,
}

fn aot_lookup(version_dir: &Path, version_dir_name: &str, runtimes: &Path) -> AotLookup {
    let cache = version_dir.join(format!("{version_dir_name}.aot"));
    let meta_path = version_dir.join(format!("{version_dir_name}.aot.json"));
    if !cache.is_file() && !meta_path.is_file() {
        return AotLookup::Absent;
    }
    if !cache.is_file() {
        return AotLookup::Broken("缺少 .aot 缓存文件".to_string());
    }
    let Ok(text) = std::fs::read_to_string(&meta_path) else {
        return AotLookup::Broken("缺少 .aot.json 元数据".to_string());
    };
    let Ok(meta) = serde_json::from_str::<AotMeta>(&text) else {
        return AotLookup::Broken("AOT 元数据损坏".to_string());
    };
    // Only Java 28 EA is ever used. A cache trained on anything else is stale,
    // and running it would silently fall back to a different JVM.
    if meta.java_major != crate::java::FEATURE {
        return AotLookup::Broken(format!(
            "训练时使用的是 Java {}，现在只用 Java {} EA，请重新训练",
            meta.java_version,
            crate::java::FEATURE
        ));
    }
    let Some(java) = crate::java::installed_runtimes(runtimes)
        .into_iter()
        .find(|runtime| {
            runtime.jdk && runtime.version == meta.java_version && runtime.major == meta.java_major
        })
    else {
        return AotLookup::Broken(format!(
            "训练时使用的 Java {}（major {}）已不在依赖目录，或已被换成了 JRE",
            meta.java_version, meta.java_major
        ));
    };
    let unsigned_jar = version_dir.join(&meta.unsigned_jar);
    let agent = version_dir.join(&meta.agent);
    let Ok(jar_meta) = std::fs::metadata(&unsigned_jar) else {
        return AotLookup::Broken(format!("缺少 {}", meta.unsigned_jar));
    };
    if meta.unsigned_jar_size != Some(jar_meta.len()) {
        return AotLookup::Broken(format!(
            "{} 在训练后被改写过，AOT 缓存已过期，请重新训练",
            meta.unsigned_jar
        ));
    }
    if !agent.is_file() {
        return AotLookup::Broken(format!("缺少 {}", meta.agent));
    }
    AotLookup::Ready(AotSelection {
        cache,
        java: java.java,
        java_major: meta.java_major,
        unsigned_jar,
        agent,
        classpath_relative: meta.classpath_relative,
    })
}
