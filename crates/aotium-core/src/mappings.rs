//! The class-name mappings for one Minecraft version.
//!
//! Every install rewrites the client jar, so every install needs a mapping set.
//! There are exactly two sources here, and the version decides which one:
//!
//! - **1.14.4 and later**: Mojang's own ProGuard mappings, published in the
//!   version JSON as `client_mappings`. They are converted to Tiny v2 (the
//!   obfuscated side becomes `official`, the readable side `named`) so the same
//!   remapper reads them as it reads everything else.
//! - **older releases**: Feather, Ornithe's CC0 named mappings, already Tiny v2
//!   with `official`/`intermediary`/`named`. Its `-mergedv2.jar` carries all
//!   three namespaces in `mappings/mappings.tiny`, so one pass reaches `named`.
//!
//! A version whose JSON has no `client_mappings` and is not older than 1.14.4 is
//! a build Mojang shipped unobfuscated (26.x, and the 25w45a+ experimental
//! cores); there is nothing to rewrite and [`resolve`] returns `None` instead of
//! inventing a mapping.
//!
//! Everything is cached under `<cache>/映射` and verified against the digest the
//! source publishes: SHA-1 from the version JSON or the Maven `.sha1` sidecar.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// Bumped whenever [`proguard_to_tiny`] changes what it writes; it is part of the
/// cache file name, so a converter fix does not reuse an old, wrong file.
const CONVERTER: u32 = 2;

/// The first release Mojang published mappings for (19w36a backfilled 1.14.4).
const MOJANG_SINCE: (u32, u32, u32) = (1, 14, 4);

/// Ornithe's Feather, on its own Maven.
const FEATHER_METADATA: &str =
    "https://maven.ornithemc.net/releases/net/ornithemc/feather/maven-metadata.xml";
const FEATHER_REPO: &str = "https://maven.ornithemc.net/releases/net/ornithemc/feather";

/// Fabric's own Maven, for the namespace a loader profile runs in.
const FABRIC_MAVEN: &str = "https://maven.fabricmc.net/net/fabricmc/intermediary";

/// Ornithe's Maven, for the namespace an Ornithe profile runs in.
const CALAMUS_REPO: &str = "https://maven.ornithemc.net/releases/net/ornithemc";

/// Which namespace the jar is rewritten into.
///
/// A plain install is only ever run by the launcher, so the readable `named`
/// namespace is the useful target. A loader profile runs inside the loader's own
/// namespace instead: Fabric's is `intermediary`, and a jar in any other
/// namespace would be remapped by the loader at first launch (and be broken,
/// because the loader maps from `official`).
///
/// Ornithe runs the same loader and therefore the same runtime namespace name,
/// but its mappings are Calamus, not Fabric's: the two name the same classes
/// differently, so a jar remapped with one is broken by the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Named,
    Intermediary,
    Calamus,
}

impl Target {
    fn to(self) -> &'static str {
        match self {
            Target::Named => "named",
            // Calamus calls its namespace `intermediary` too, which is what the
            // loader compares against; only the mapping *file* differs.
            Target::Intermediary | Target::Calamus => "intermediary",
        }
    }
}

/// One mapping set ready for the remapper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mappings {
    /// The Tiny v2 file on disk.
    pub path: PathBuf,
    /// The namespace the jar is in.
    pub from: &'static str,
    /// The namespace the jar is rewritten into.
    pub to: &'static str,
    /// A line for the install log.
    pub label: String,
}

/// Where a version's mappings come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Mojang's ProGuard mappings, from the version JSON.
    Json,
    /// Feather's Tiny v2 mappings.
    Feather,
    /// Nothing to do: the core files are already unobfuscated.
    AlreadyNamed,
}

/// Whether Fabric publishes an `intermediary` mapping for `version`.
///
/// Every obfuscated release Fabric supports has one; the unobfuscated 26.x line
/// does not, because there is nothing to translate. A loader profile on such a
/// release runs in `official` and needs no remap at all.
pub fn has_intermediary(version: &str) -> bool {
    crate::version::McVersion::parse(version).is_some_and(|parsed| parsed.major < 26)
}

/// What to use for `version` when the version JSON has (or has not) mappings.
///
/// 1.14.4 and later published no JSON mappings only when the build itself is
/// unobfuscated (26.x and the 25w45a+ experimental cores); anything older is the
/// MCP era, covered by Feather.
pub fn source_for(version: &str, json_has_mappings: bool) -> Source {
    if json_has_mappings {
        return Source::Json;
    }
    match crate::version::McVersion::parse(version) {
        Some(parsed) if (parsed.major, parsed.minor, parsed.patch) >= MOJANG_SINCE => {
            Source::AlreadyNamed
        }
        // A version this launcher cannot parse (ancient ids) is still a jar with
        // obfuscated names, so it goes to Feather rather than being skipped.
        _ => Source::Feather,
    }
}

/// Resolve (and download, once) the mappings for `version`.
///
/// `json` is the version JSON the install already fetched. Returns `None` when
/// the downloaded core files are not obfuscated, which is the only case where no
/// mapping exists — never a fallback for a failed mapping download.
pub async fn resolve(
    version: &str,
    target: Target,
    json: Option<&mdt::VersionJson>,
    cache: &Path,
    mirror: &mdt::Mirror,
    client: &reqwest::Client,
) -> Result<Option<Mappings>> {
    let dir = cache.join("映射");
    std::fs::create_dir_all(&dir)
        .map_err(|error| Error::io(format!("无法创建 {}", dir.display()), error))?;

    if target == Target::Calamus {
        return calamus(version, &dir, client).await.map(Some);
    }

    if target == Target::Intermediary {
        // 26.x ships unobfuscated and Fabric has no intermediary for it; the jar
        // is already what the loader will run.
        if !has_intermediary(version) {
            return Ok(None);
        }
        return intermediary(version, &dir, client).await.map(Some);
    }

    let official = json
        .and_then(|json| json.downloads.as_ref())
        .and_then(|downloads| downloads.get("client_mappings"));
    match source_for(version, official.is_some()) {
        Source::Json => {
            let artifact = official.expect("checked above");
            mojang(version, artifact, &dir, mirror, client)
                .await
                .map(Some)
        }
        Source::Feather => feather(version, &dir, client).await.map(Some),
        Source::AlreadyNamed => Ok(None),
    }
}

/// The Tiny v2 file for a Mojang mapping set, converting the ProGuard text once.
async fn mojang(
    version: &str,
    artifact: &mdt::downloader::Artifact,
    dir: &Path,
    mirror: &mdt::Mirror,
    client: &reqwest::Client,
) -> Result<Mappings> {
    let tiny = dir.join(format!("{version}-mojang-{CONVERTER}.tiny"));
    if tiny.is_file() {
        return Ok(Mappings {
            path: tiny,
            from: "official",
            to: "named",
            label: format!("Mojang 映射 {version}"),
        });
    }

    let text_file = dir.join(format!(".{version}-mojang.txt"));
    let mut urls = Vec::new();
    if let Ok(table) = mdt::ManifestUrls::try_new(mirror) {
        urls.push(table.apply_mirror(&artifact.url, mirror));
    }
    if !urls.iter().any(|url| url == &artifact.url) {
        urls.push(artifact.url.clone());
    }
    let sha1 = (!artifact.sha1.is_empty()).then_some(artifact.sha1.as_str());
    download(client, &urls, &text_file, sha1, "Mojang 映射").await?;

    let text = std::fs::read_to_string(&text_file)
        .map_err(|error| Error::io(format!("无法读取 {}", text_file.display()), error))?;
    let converted = proguard_to_tiny(&text)?;
    crate::fsutil::write_atomic(&tiny, converted.as_bytes(), false)
        .map_err(|error| Error::io(format!("无法写入 {}", tiny.display()), error))?;
    let _ = std::fs::remove_file(&text_file);

    Ok(Mappings {
        path: tiny,
        from: "official",
        to: "named",
        label: format!("Mojang 映射 {version}"),
    })
}

/// The Tiny v2 file for Feather's mapping set of one release.
async fn feather(version: &str, dir: &Path, client: &reqwest::Client) -> Result<Mappings> {
    let tiny = dir.join(format!("{version}-feather.tiny"));
    if tiny.is_file() {
        return Ok(Mappings {
            path: tiny,
            from: "official",
            to: "named",
            label: format!("Feather 映射 {version}"),
        });
    }

    let metadata = get_text(client, FEATHER_METADATA, "Feather 版本索引").await?;
    let artifact = feather_artifact(&metadata, version).ok_or_else(|| {
        Error::missing(format!(
            "Feather 没有 {version} 的映射（只覆盖到 1.14.4，且从 Infdev 起）"
        ))
    })?;

    let dir_url = format!("{FEATHER_REPO}/{}", encode(&artifact));
    let jar_name = format!("feather-{artifact}-mergedv2.jar");
    let jar_url = format!("{dir_url}/{}", encode(&jar_name));
    let sha1 = get_text(client, &format!("{jar_url}.sha1"), "Feather 校验值")
        .await
        .ok()
        .map(|text| {
            text.split_whitespace()
                .next()
                .unwrap_or_default()
                .to_string()
        })
        .filter(|sha1| sha1.len() == 40);

    let archive = dir.join(format!(".{version}-feather.jar"));
    download(
        client,
        &[jar_url],
        &archive,
        sha1.as_deref(),
        "Feather 映射",
    )
    .await?;
    let bytes = std::fs::read(&archive)
        .map_err(|error| Error::io(format!("无法读取 {}", archive.display()), error))?;
    let body = extract_mappings(&bytes)?;
    crate::fsutil::write_atomic(&tiny, &body, false)
        .map_err(|error| Error::io(format!("无法写入 {}", tiny.display()), error))?;
    let _ = std::fs::remove_file(&archive);

    Ok(Mappings {
        path: tiny,
        from: "official",
        to: "named",
        label: format!("Feather 映射 {artifact}"),
    })
}

/// Fabric's intermediary mappings for one release.
///
/// This is the namespace Fabric Loader runs production profiles in. A client jar
/// already rewritten to it, with `fabric.gameMappingNamespace=intermediary` on
/// the command line, makes the loader's own game-remap step a no-op — it
/// compares the declared game namespace with the runtime one and returns the
/// input untouched.
async fn intermediary(version: &str, dir: &Path, client: &reqwest::Client) -> Result<Mappings> {
    let tiny = dir.join(format!("{version}-intermediary.tiny"));
    if tiny.is_file() {
        return Ok(Mappings {
            path: tiny,
            from: "official",
            to: Target::Intermediary.to(),
            label: format!("Fabric intermediary {version}"),
        });
    }

    let jar_name = format!("intermediary-{version}-v2.jar");
    let jar_url = format!("{FABRIC_MAVEN}/{version}/{jar_name}");
    let sha1 = get_text(
        client,
        &format!("{jar_url}.sha1"),
        "Fabric intermediary 校验值",
    )
    .await
    .ok()
    .map(|text| {
        text.split_whitespace()
            .next()
            .unwrap_or_default()
            .to_string()
    })
    .filter(|sha1| sha1.len() == 40);

    let archive = dir.join(format!(".{version}-intermediary.jar"));
    download(
        client,
        &[jar_url],
        &archive,
        sha1.as_deref(),
        "Fabric intermediary 映射",
    )
    .await?;
    let bytes = std::fs::read(&archive)
        .map_err(|error| Error::io(format!("无法读取 {}", archive.display()), error))?;
    let body = extract_mappings(&bytes)?;
    crate::fsutil::write_atomic(&tiny, &body, false)
        .map_err(|error| Error::io(format!("无法写入 {}", tiny.display()), error))?;
    let _ = std::fs::remove_file(&archive);

    Ok(Mappings {
        path: tiny,
        from: "official",
        to: Target::Intermediary.to(),
        label: format!("Fabric intermediary {version}"),
    })
}

/// Ornithe's Calamus intermediary for one release.
///
/// The artifact id is not templated evenly: generation 2 publishes
/// `calamus-intermediary-gen2`, generation 1 publishes the unsuffixed
/// `calamus-intermediary`. Both carry `mappings/mappings.tiny` with the same
/// `official`/`intermediary` header Fabric's jar has, so the remapper and the
/// loader need no special case — only the file differs.
async fn calamus(version: &str, dir: &Path, client: &reqwest::Client) -> Result<Mappings> {
    let generation = crate::ornithe::GENERATION;
    let tiny = dir.join(format!("{version}-calamus-gen{generation}.tiny"));
    let label = format!("Calamus gen{generation} {version}");
    if tiny.is_file() {
        // The source namespace differs per version (`official`, or
        // `clientOfficial` before the 1.3 split), so a cached file still has to
        // be read rather than assumed.
        let cached = std::fs::read(&tiny)
            .map_err(|error| Error::io(format!("无法读取 {}", tiny.display()), error))?;
        let source = source_namespace(&cached).ok_or_else(|| {
            Error::invalid(format!("Calamus 的 {version} 映射没有可用的来源命名空间"))
        })?;
        return Ok(Mappings {
            path: tiny,
            from: source,
            to: Target::Calamus.to(),
            label,
        });
    }

    // A repair in a fresh process has not seen the picker's fetch.
    crate::ornithe::ensure_supported(client).await?;
    if !crate::ornithe::supported(version) {
        return Err(Error::missing(format!(
            "Ornithe 没有 {version} 的映射（Calamus 覆盖不到这个版本）"
        )));
    }

    let artifact = if generation == 1 {
        "calamus-intermediary".to_string()
    } else {
        format!("calamus-intermediary-gen{generation}")
    };
    let dir_url = format!("{CALAMUS_REPO}/{artifact}/{version}");
    let jar_name = format!("{artifact}-{version}-v2.jar");
    let jar_url = format!("{dir_url}/{jar_name}");
    let sha1 = get_text(client, &format!("{jar_url}.sha1"), "Calamus 校验值")
        .await
        .ok()
        .map(|text| {
            text.split_whitespace()
                .next()
                .unwrap_or_default()
                .to_string()
        })
        .filter(|sha1| sha1.len() == 40);

    let archive = dir.join(format!(".{version}-calamus.jar"));
    download(
        client,
        &[jar_url],
        &archive,
        sha1.as_deref(),
        "Calamus 映射",
    )
    .await?;
    let bytes = std::fs::read(&archive)
        .map_err(|error| Error::io(format!("无法读取 {}", archive.display()), error))?;
    let body = extract_mappings(&bytes)?;
    // Before 1.3 the client and server jars were obfuscated separately, and
    // Calamus names those two sides `clientOfficial`/`serverOfficial` instead of
    // a single `official`. A client jar comes from the client side.
    let source = source_namespace(&body).ok_or_else(|| {
        Error::invalid(format!(
            "Calamus 的 {version} 映射没有可用的来源命名空间（需要 official 或 clientOfficial）"
        ))
    })?;
    crate::fsutil::write_atomic(&tiny, &body, false)
        .map_err(|error| Error::io(format!("无法写入 {}", tiny.display()), error))?;
    let _ = std::fs::remove_file(&archive);

    Ok(Mappings {
        path: tiny,
        from: source,
        to: Target::Calamus.to(),
        label,
    })
}

/// The namespace a client jar is in, from a Tiny v2 header.
///
/// `official` is the modern single obfuscation; the pre-1.3 split publishes
/// `clientOfficial`/`serverOfficial`. Both are returned as static strings so
/// they can be handed to the remapper without owning the name.
fn source_namespace(tiny: &[u8]) -> Option<&'static str> {
    let header = tiny.split(|byte| *byte == b'\n').next()?;
    let header = std::str::from_utf8(header).ok()?;
    let mut parts = header.split('\t');
    if parts.next()? != "tiny" {
        return None;
    }
    [
        ("official", "official"),
        ("clientOfficial", "clientOfficial"),
    ]
    .into_iter()
    .find(|(needle, _)| parts.clone().any(|name| name == *needle))
    .map(|(_, name)| name)
}

/// The newest Feather artifact for `version`, from its `maven-metadata.xml`.
///
/// Artifact ids carry the build number and, for the versions whose client and
/// server jars were split, a `-client`/`-server` suffix: `1.8.9+build.31`,
/// `a1.2.6-client+build.26`. Prefer the unsuffixed id, then the client one; the
/// server jar is not what this launcher installs.
pub fn feather_artifact(metadata: &str, version: &str) -> Option<String> {
    let mut best: Option<(u64, u64, String)> = None;
    for entry in metadata.split("<version>").skip(1) {
        let Some((id, _)) = entry.split_once("</version>") else {
            continue;
        };
        let Some(rest) = id.strip_prefix(version) else {
            continue;
        };
        // Suffix rank: the unsuffixed id is the merged jar; `-client` is the one
        // this launcher installs; `-server` is never a source of client names.
        let (rank, build) = if let Some(build) = rest.strip_prefix("+build.") {
            (2u64, build)
        } else if let Some(build) = rest.strip_prefix("-client+build.") {
            (1, build)
        } else if let Some(build) = rest.strip_prefix("-server+build.") {
            (0, build)
        } else {
            continue;
        };
        let Ok(build) = build.parse::<u64>() else {
            continue;
        };
        if best
            .as_ref()
            .is_none_or(|(top_build, top_rank, _)| (build, rank) > (*top_build, *top_rank))
        {
            best = Some((build, rank, id.to_string()));
        }
    }
    best.map(|(_, _, id)| id)
}

/// Convert Mojang's ProGuard mapping text into Tiny v2.
///
/// ProGuard writes `readable -> obfuscated`, while Tiny v2 names the column the
/// jar is in `official`; the two sides are therefore swapped when writing.
///
/// Descriptors are rebuilt in the **official** namespace, which is what Tiny v2
/// requires (they describe the input jar). ProGuard writes member types with
/// their readable names, so every class type goes through the readable → official
/// map built from the class lines first. Getting this wrong does not corrupt
/// anything: TinyRemapper simply fails to match those members (a field of type
/// `Identifier` has official descriptor `Lamo;`, not
/// `Lnet/minecraft/resources/Identifier;`) and leaves them obfuscated.
pub fn proguard_to_tiny(text: &str) -> Result<String> {
    let classes = class_names(text);
    let mut out = String::from("tiny\t2\t0\tofficial\tnamed\n");
    for (number, line) in text.lines().enumerate() {
        let number = number + 1;
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if !line.starts_with(char::is_whitespace) {
            // `com.example.Thing -> a:`
            let Some((named, official)) = line.rsplit_once(" -> ") else {
                continue;
            };
            let official = official.trim().trim_end_matches(':');
            out.push_str(&format!(
                "c\t{}\t{}\n",
                slash(official),
                slash(named.trim())
            ));
            continue;
        }
        let member = line.trim();
        let Some((left, official)) = member.rsplit_once(" -> ") else {
            continue;
        };
        let official = official.trim();
        if left.contains('(') {
            // `25:26:void method(int,java.lang.String)`
            let signature = strip_line_numbers(left);
            let (returns, rest) = signature.split_once(' ').ok_or_else(|| {
                Error::invalid(format!("ProGuard 第 {number} 行无法解析：{member}"))
            })?;
            let name = rest.split('(').next().unwrap_or(rest).trim();
            let params = &rest[name.len()..];
            let params = params.trim_start_matches('(').trim_end_matches(')');
            let mut descriptor = String::from("(");
            if !params.is_empty() {
                for param in params.split(',') {
                    descriptor.push_str(&descriptor_of(param.trim(), &classes));
                }
            }
            descriptor.push(')');
            descriptor.push_str(&descriptor_of(returns.trim(), &classes));
            out.push_str(&format!("\tm\t{descriptor}\t{official}\t{name}\n"));
        } else {
            // `int field` / `com.example.Type[] field`
            let (kind, name) = left.rsplit_once(' ').ok_or_else(|| {
                Error::invalid(format!("ProGuard 第 {number} 行无法解析：{member}"))
            })?;
            out.push_str(&format!(
                "\tf\t{}\t{official}\t{name}\n",
                descriptor_of(kind.trim(), &classes)
            ));
        }
    }
    Ok(out)
}

/// Every `readable -> obfuscated` class line, as a readable → official map.
///
/// Member descriptors name their types with the readable spelling; Tiny v2 wants
/// the official one, so this is what the descriptor builders look through.
fn class_names(text: &str) -> std::collections::BTreeMap<String, String> {
    let mut classes = std::collections::BTreeMap::new();
    for line in text.lines() {
        if line.trim().is_empty()
            || line.trim_start().starts_with('#')
            || line.starts_with(char::is_whitespace)
        {
            continue;
        }
        if let Some((named, official)) = line.rsplit_once(" -> ") {
            classes.insert(
                named.trim().to_string(),
                official.trim().trim_end_matches(':').to_string(),
            );
        }
    }
    classes
}

/// `25:26:` (or `1:2:3:4:`) in front of a ProGuard method signature.
fn strip_line_numbers(text: &str) -> &str {
    let mut rest = text;
    loop {
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits == 0 || !rest[digits..].starts_with(':') {
            return rest;
        }
        rest = &rest[digits + 1..];
    }
}

/// `java.lang.String[]` → `[Ljava/lang/String;`, `int` → `I`, and a Minecraft
/// type → the descriptor of the name the obfuscated jar actually uses.
fn descriptor_of(kind: &str, classes: &std::collections::BTreeMap<String, String>) -> String {
    if let Some(inner) = kind.strip_suffix("[]") {
        return format!("[{}", descriptor_of(inner, classes));
    }
    match kind {
        "void" => "V".to_string(),
        "boolean" => "Z".to_string(),
        "byte" => "B".to_string(),
        "char" => "C".to_string(),
        "short" => "S".to_string(),
        "int" => "I".to_string(),
        "long" => "J".to_string(),
        "float" => "F".to_string(),
        "double" => "D".to_string(),
        // A type the mapping does not mention (JDK, a library) already is its
        // own name in both namespaces.
        other => format!(
            "L{};",
            slash(classes.get(other).map_or(other, String::as_str))
        ),
    }
}

/// ProGuard separates packages with dots; Tiny v2 uses slashes.
fn slash(name: &str) -> String {
    name.replace('.', "/")
}

/// Pull `mappings/mappings.tiny` out of a `-mergedv2.jar`.
pub fn extract_mappings(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|error| Error::invalid(format!("映射压缩包无法打开：{error}")))?;
    let mut entry = archive
        .by_name("mappings/mappings.tiny")
        .map_err(|_| Error::missing("映射压缩包里没有 mappings/mappings.tiny"))?;
    let mut body = Vec::new();
    std::io::Read::read_to_end(&mut entry, &mut body)
        .map_err(|error| Error::io("无法读取映射", error))?;
    Ok(body)
}

/// URL-encode the `+` in a Maven version so it is not read as a space.
fn encode(value: &str) -> String {
    value.replace('+', "%2B")
}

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

/// Stream one small file to `dest` and check it against `sha1` when given.
async fn download(
    client: &reqwest::Client,
    urls: &[String],
    dest: &Path,
    sha1: Option<&str>,
    what: &str,
) -> Result<()> {
    let mut last = String::new();
    for url in urls {
        let response = match client.get(url).send().await {
            Ok(response) if response.status().is_success() => response,
            Ok(response) => {
                last = format!("{url} → HTTP {}", response.status());
                continue;
            }
            Err(error) => {
                last = format!("{url}：{error}");
                continue;
            }
        };
        let bytes = match response.bytes().await {
            Ok(bytes) => bytes,
            Err(error) => {
                last = format!("{url}：读取响应失败：{error}");
                continue;
            }
        };
        crate::fsutil::write_atomic(dest, &bytes, false)
            .map_err(|error| Error::io(format!("无法写入 {}", dest.display()), error))?;
        match sha1 {
            Some(expected)
                if !crate::fsutil::sha1_file(dest)
                    .is_ok_and(|actual| actual.eq_ignore_ascii_case(expected)) =>
            {
                let _ = std::fs::remove_file(dest);
                last = format!("{url}：SHA-1 不匹配");
                continue;
            }
            _ => return Ok(()),
        }
    }
    let _ = std::fs::remove_file(dest);
    Err(Error::network(format!("{what}下载失败：{last}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_source_namespace_follows_the_tiny_header() {
        assert_eq!(
            source_namespace(b"tiny\t2\t0\tofficial\tintermediary\nc\ta\tb\n"),
            Some("official")
        );
        // Before the 1.3 split the two sides were obfuscated separately, and a
        // client jar is on the client side.
        assert_eq!(
            source_namespace(b"tiny\t2\t0\tintermediary\tclientOfficial\tserverOfficial\n"),
            Some("clientOfficial")
        );
        assert_eq!(source_namespace(b"v1\tunofficial\n"), None);
    }

    #[test]
    fn official_mappings_start_at_1_14_4() {
        assert_eq!(source_for("1.14.4", true), Source::Json);
        assert_eq!(source_for("1.21.10", true), Source::Json);
        // No JSON mappings before 1.14.4: Feather owns the MCP era.
        assert_eq!(source_for("1.14.3", false), Source::Feather);
        assert_eq!(source_for("1.8.9", false), Source::Feather);
        assert_eq!(source_for("b1.7.3", false), Source::Feather);
        // No JSON mappings from 1.14.4 on means an unobfuscated build.
        assert_eq!(source_for("1.21.11", false), Source::AlreadyNamed);
        assert_eq!(source_for("26.1", false), Source::AlreadyNamed);
    }

    #[test]
    fn proguard_classes_become_the_official_named_pair() {
        let text = "\
# (c) Microsoft
com.mojang.blaze3d.Blaze3D -> cto:
    25:26:void youJustLostTheGame() -> a
    int source -> b
    com.mojang.blaze3d.audio.Library$Pool[] $VALUES -> c
";
        let tiny = proguard_to_tiny(text).unwrap();
        assert_eq!(
            tiny,
            "tiny\t2\t0\tofficial\tnamed\n\
             c\tcto\tcom/mojang/blaze3d/Blaze3D\n\
             \tm\t()V\ta\tyouJustLostTheGame\n\
             \tf\tI\tb\tsource\n\
             \tf\t[Lcom/mojang/blaze3d/audio/Library$Pool;\tc\t$VALUES\n"
        );
    }

    #[test]
    fn proguard_methods_keep_their_descriptors() {
        let text = "a -> b:\n    1:2:void <init>(int,java.lang.String[]) -> <init>\n    3:4:boolean any(long) -> a\n";
        let tiny = proguard_to_tiny(text).unwrap();
        assert!(
            tiny.contains("\tm\t(I[Ljava/lang/String;)V\t<init>\t<init>\n"),
            "{tiny}"
        );
        assert!(tiny.contains("\tm\t(J)Z\ta\tany\n"), "{tiny}");
    }

    #[test]
    fn member_descriptors_name_the_official_type() {
        // ProGuard writes the readable type; Tiny v2 descriptors describe the
        // input jar, which has the obfuscated one. A descriptor spelled with the
        // readable name makes TinyRemapper skip the member silently, which is
        // how a client jar ends up half renamed.
        let text = "\
com.example.Thing -> a:
com.example.Other -> d:
    com.example.Other field -> b
    com.example.Other[] fields -> c
    1:2:com.example.Thing make(com.example.Other,java.lang.String) -> e
    3:4:boolean any(java.util.List) -> f
";
        let tiny = proguard_to_tiny(text).unwrap();
        assert!(tiny.contains("\tf\tLd;\tb\tfield\n"), "{tiny}");
        assert!(tiny.contains("\tf\t[Ld;\tc\tfields\n"), "{tiny}");
        assert!(
            tiny.contains("\tm\t(Ld;Ljava/lang/String;)La;\te\tmake\n"),
            "{tiny}"
        );
        // A type the mapping does not mention keeps its own name.
        assert!(
            tiny.contains("\tm\t(Ljava/util/List;)Z\tf\tany\n"),
            "{tiny}"
        );
    }

    #[test]
    fn unmapped_class_targets_keep_their_package() {
        let text = "com.mojang.blaze3d.platform.GLX -> com.mojang.blaze3d.platform.GLX$1:\n";
        let tiny = proguard_to_tiny(text).unwrap();
        assert!(
            tiny.contains("c\tcom/mojang/blaze3d/platform/GLX$1\tcom/mojang/blaze3d/platform/GLX")
        );
    }

    #[test]
    fn the_newest_feather_build_of_the_exact_version_wins() {
        let metadata = "\
<version>1.8.9+build.30</version>\n\
<version>1.8.9+build.31</version>\n\
<version>1.8.9-pre1+build.9</version>\n\
<version>1.8.8+build.40</version>\n";
        assert_eq!(
            feather_artifact(metadata, "1.8.9").as_deref(),
            Some("1.8.9+build.31")
        );
    }

    #[test]
    fn split_client_builds_are_recognised() {
        let metadata = "\
<version>a1.2.6-client+build.25</version>\n\
<version>a1.2.6-client+build.26</version>\n\
<version>a1.2.6-server+build.26</version>\n";
        let artifact = feather_artifact(metadata, "a1.2.6").unwrap();
        assert_eq!(
            artifact, "a1.2.6-client+build.26",
            "the client jar is what is installed"
        );
    }

    #[test]
    fn the_target_namespace_is_the_loaders_or_named() {
        assert_eq!(Target::Named.to(), "named");
        assert_eq!(Target::Intermediary.to(), "intermediary");
    }

    #[test]
    fn intermediary_exists_only_before_26() {
        assert!(has_intermediary("1.14"));
        assert!(has_intermediary("1.21.11"));
        // Weekly snapshots are not parsed by `McVersion`; they fall back to the
        // loader's own remap, which is correct and cached.
        assert!(!has_intermediary("25w45a"));
        assert!(!has_intermediary("26.1"));
        assert!(!has_intermediary("26.3-snapshot-2"));
    }

    #[test]
    fn a_version_feather_does_not_cover_is_reported() {
        let metadata = "<version>1.8.9+build.31</version>\n";
        assert!(feather_artifact(metadata, "1.16.5").is_none());
    }

    #[test]
    fn the_merged_jar_yields_the_tiny_file() {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file(
            "mappings/mappings.tiny",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        std::io::Write::write_all(&mut zip, b"tiny\t2\t0\tofficial\tintermediary\tnamed\n")
            .unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        assert_eq!(
            extract_mappings(&bytes).unwrap(),
            b"tiny\t2\t0\tofficial\tintermediary\tnamed\n"
        );
    }
}
