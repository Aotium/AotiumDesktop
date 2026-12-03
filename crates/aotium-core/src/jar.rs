//! Normalize downloaded jars: drop signatures, sealed-package attributes,
//! stale jar indexes and the per-entry manifest sections that signing left
//! behind. A manifest that would extend the class path is refused instead of
//! being silently accepted.
//!
//! MDT used to rewrite every jar while it still moved the bytes itself. Since
//! downloads moved to aria2, the raw Mojang jar is what lands on disk — signed,
//! and with some libraries sealed. Both break the launcher:
//!
//! - a transformer rewrites game classes, and the JVM refuses a rewritten class
//!   from a signed jar: `SecurityException: class "ave"'s signer information
//!   does not match signer information of other classes in the same package`;
//! - a sealed package (jinput declares one) rejects the shim classes added next
//!   to it.
//!
//! So [`normalize`] runs on **every** `.jar` this launcher puts on disk: each
//! downloaded file at install time (mods included — `mods/` is a directory, not
//! an exemption), and at launch time the whole class path plus the instance's
//! `mods/` directory, which also repairs a version installed before the rule
//! existed. It rewrites the jar **in place**: the original is replaced, never
//! backed up. A jar that is neither signed nor sealed is left untouched, which
//! keeps the second run from rewriting hundreds of megabytes for nothing.

use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::Path;

use crate::error::{Error, Result};

/// Strip JAR signatures, `Sealed:` attributes, `INDEX.LIST`, generic `SIG-*`
/// blocks and per-entry manifest sections from `path`, in place.
///
/// Returns `true` when the file was rewritten. Signature entries (`META-INF/*.SF`,
/// `*.RSA`, `*.DSA`, `*.EC`, `SIG-*`) are dropped. The manifest keeps only its
/// main section, without `Sealed:` lines: the `Name:` sections that carry
/// per-entry digests are signing residue, and a training run on a jar that still
/// has them stalls in the JVM's AOT recorder. An `INDEX.LIST` describes the old
/// entry set and would be stale after a rewrite, so it is dropped too. A
/// manifest `Class-Path` would put entries on the class path that the launcher
/// does not control, so it is refused. Duplicate entry names are refused for the
/// same reason. Entry order and compression are preserved. The original jar is
/// replaced, not copied aside. A second run is a no-op.
#[cfg(test)]
pub(crate) fn normalize(path: &Path) -> Result<bool> {
    normalize_with(path, false)
}

/// Normalize a jar at a path that may belong to a mod directory.
///
/// A Fabric mod jar is not a class path entry: the loader reads it itself.
/// Some mods carry a stale manifest `Class-Path` (LambDynamicLights names the
/// TOML/core jars it already shades in), which is meaningless to Fabric and
/// must not make an otherwise valid pack fail to install. For paths under
/// `mods/`, remove that attribute; every other jar still refuses it.
pub(crate) fn normalize_at(path: &Path) -> Result<bool> {
    let strip_class_path = path
        .components()
        .any(|component| component.as_os_str() == "mods");
    normalize_with(path, strip_class_path)
}

fn normalize_with(path: &Path, strip_class_path: bool) -> Result<bool> {
    let archive = zip::ZipArchive::new(BufReader::new(open(path)?))
        .map_err(|error| Error::invalid(format!("无法解析 {}: {error}", path.display())))?;
    if !needs_normalizing(archive, strip_class_path)? {
        return Ok(false);
    }
    rewrite(path, strip_class_path)
}

/// Why the launcher cannot use this jar as downloaded.
fn needs_normalizing(
    mut archive: zip::ZipArchive<BufReader<File>>,
    strip_class_path: bool,
) -> Result<bool> {
    let mut names = std::collections::HashSet::new();
    let mut rewrite = false;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| Error::invalid(format!("无法读取 jar 条目: {error}")))?;
        let name = entry
            .name()
            .map_err(|error| Error::invalid(format!("无法读取 jar 条目名: {error}")))?
            .into_owned();
        if !names.insert(name.clone()) {
            return Err(Error::invalid(format!("jar 含重复条目：{name}")));
        }
        if is_signature_entry(&name) || is_index_list(&name) {
            rewrite = true;
        }
        if name.eq_ignore_ascii_case("META-INF/MANIFEST.MF") {
            let mut text = String::new();
            entry
                .read_to_string(&mut text)
                .map_err(|error| Error::invalid(format!("无法读取 {name}: {error}")))?;
            check_manifest(&text, strip_class_path)?;
            if needs_cleaning(&text, strip_class_path) {
                rewrite = true;
            }
        }
    }
    Ok(rewrite)
}

/// Whether this client jar carries a launcher patch (currently the Celeritas /
/// LWJGL3 shim and call-site rewrites).
///
/// This is legacy-compat only: no install path writes `Aotium-Client-Patch`
/// any more (the Celeritas/LWJGL3 pipeline was removed), so the answer is
/// `false` for every new install. It remains so jars installed before that
/// removal still put their rewritten classes in front of the libraries. Delete
/// it together with the `mdtLwjgl3` launch branches once those installs are
/// migrated or no longer supported.
///
/// A patched jar has to come before the ordinary libraries on the class path:
/// it contains rewritten copies of a few library classes, and Java resolves the
/// first matching class. The marker is a manifest attribute so a patched jar
/// stays self-describing even when it is copied between installs.
pub(crate) fn is_patched_client(path: &Path) -> Result<bool> {
    let mut archive = zip::ZipArchive::new(BufReader::new(open(path)?))
        .map_err(|error| Error::invalid(format!("无法解析 {}: {error}", path.display())))?;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| Error::invalid(format!("无法读取 jar 条目: {error}")))?;
        let name = entry
            .name()
            .map_err(|error| Error::invalid(format!("无法读取 jar 条目名: {error}")))?
            .into_owned();
        if !name.eq_ignore_ascii_case("META-INF/MANIFEST.MF") {
            continue;
        }
        let mut text = String::new();
        entry
            .read_to_string(&mut text)
            .map_err(|error| Error::invalid(format!("无法读取 {name}: {error}")))?;
        return Ok(text.lines().any(|line| {
            line.trim_start()
                .to_ascii_lowercase()
                .starts_with("aotium-client-patch:")
        }));
    }
    Ok(false)
}

fn rewrite(path: &Path, strip_class_path: bool) -> Result<bool> {
    let tmp = path.with_extension("normalizing");
    let _ = fs::remove_file(&tmp);
    // Keep the original until the replacement is complete; a failed rewrite
    // must leave the installed jar untouched and no temporary behind.
    let result =
        write_normalized(path, &tmp, strip_class_path, None).and_then(|()| publish(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map(|()| true)
}

fn write_normalized(
    source: &Path,
    tmp: &Path,
    strip_class_path: bool,
    namespace: Option<&str>,
) -> Result<()> {
    let mut archive = zip::ZipArchive::new(BufReader::new(open(source)?))
        .map_err(|error| Error::invalid(format!("无法解析 {}: {error}", source.display())))?;
    let output = File::create(tmp)
        .map_err(|error| Error::io(format!("无法写入 {}", tmp.display()), error))?;
    let mut writer = zip::ZipWriter::new(output);
    let mut names = std::collections::HashSet::new();
    let mut saw_manifest = false;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| Error::invalid(format!("无法读取 jar 条目: {error}")))?;
        let name = entry
            .name()
            .map_err(|error| Error::invalid(format!("无法读取 jar 条目名: {error}")))?
            .into_owned();
        if !names.insert(name.clone()) {
            return Err(Error::invalid(format!("jar 含重复条目：{name}")));
        }
        if is_signature_entry(&name) || is_index_list(&name) {
            continue;
        }
        let options =
            zip::write::SimpleFileOptions::default().compression_method(entry.compression());
        if name.eq_ignore_ascii_case("META-INF/MANIFEST.MF") {
            saw_manifest = true;
            let mut text = String::new();
            entry
                .read_to_string(&mut text)
                .map_err(|error| Error::invalid(format!("无法读取 {name}: {error}")))?;
            check_manifest(&text, strip_class_path)?;
            let mut manifest = cleaned_manifest(&text, strip_class_path);
            if let Some(namespace) = namespace {
                manifest = stamped_manifest(&manifest, namespace);
            }
            writer
                .start_file(&name, options)
                .map_err(|error| Error::invalid(format!("无法写入 jar 条目 {name}: {error}")))?;
            writer
                .write_all(manifest.as_bytes())
                .map_err(|error| Error::invalid(format!("无法写入 jar 条目 {name}: {error}")))?;
            continue;
        }
        if entry.is_dir() {
            writer
                .add_directory(&name, options)
                .map_err(|error| Error::invalid(format!("无法写入 jar 目录 {name}: {error}")))?;
        } else {
            writer
                .start_file(&name, options)
                .map_err(|error| Error::invalid(format!("无法写入 jar 条目 {name}: {error}")))?;
            io::copy(&mut entry, &mut writer)
                .map_err(|error| Error::invalid(format!("无法复制 jar 条目 {name}: {error}")))?;
        }
    }
    // A jar without a manifest (the test fixtures, and some hand-built mods)
    // still has to carry the stamp.
    if let Some(namespace) = namespace {
        if !saw_manifest {
            writer
                .start_file(
                    "META-INF/MANIFEST.MF",
                    zip::write::SimpleFileOptions::default(),
                )
                .map_err(|error| Error::invalid(format!("无法写入 manifest: {error}")))?;
            writer
                .write_all(stamped_manifest("Manifest-Version: 1.0\n", namespace).as_bytes())
                .map_err(|error| Error::invalid(format!("无法写入 manifest: {error}")))?;
        }
    }
    writer
        .finish()
        .map_err(|error| Error::invalid(format!("无法完成 {}: {error}", tmp.display())))?;
    Ok(())
}

/// Put the rewritten jar at the original name. No copy of the original is kept:
/// Unix replaces the name atomically, Windows refuses an existing destination
/// and gets one remove-then-rename.
fn publish(tmp: &Path, path: &Path) -> Result<()> {
    if fs::rename(tmp, path).is_err() {
        fs::remove_file(path)
            .map_err(|error| Error::io(format!("无法替换 {}", path.display()), error))?;
        fs::rename(tmp, path)
            .map_err(|error| Error::io(format!("无法重命名 {}", path.display()), error))?;
    }
    Ok(())
}

/// The namespace the launcher rewrote this jar into, from its manifest.
///
/// The launch reads it to decide what the jar already is: a loader profile
/// rewritten into `intermediary` must tell the loader so, or the loader will
/// remap it again from `official` and find nothing. A jar without the stamp is
/// the raw download (or one installed before the remap step existed), and the
/// loader keeps doing its own remap for it.
/// Whether the client jar carries an applet entry point (`…Applet.class`).
///
/// The client up to 1.5.2 starts as an applet. Fabric Loader picks that path by
/// scanning the game jar for its entry class — `Main-Class` says
/// `…client.Minecraft` even there — so the class list is the only answer.
pub(crate) fn has_applet_entry(jar: &Path) -> bool {
    let Some(mut archive) = File::open(jar)
        .ok()
        .map(BufReader::new)
        .and_then(|reader| zip::ZipArchive::new(reader).ok())
    else {
        return false;
    };
    (0..archive.len()).any(|index| {
        archive.by_index(index).is_ok_and(|entry| {
            entry
                .name()
                .is_ok_and(|name| name.ends_with("Applet.class"))
        })
    })
}

pub(crate) fn mapping_namespace(jar: &Path) -> Option<String> {
    let mut archive = zip::ZipArchive::new(BufReader::new(File::open(jar).ok()?)).ok()?;
    let mut manifest = String::new();
    archive
        .by_name("META-INF/MANIFEST.MF")
        .ok()?
        .read_to_string(&mut manifest)
        .ok()?;
    manifest.lines().find_map(|line| {
        let (name, value) = line.trim_end_matches('\r').split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case(MAPPING_NAMESPACE_ATTRIBUTE)
            .then(|| value.trim().to_string())
    })
}

/// Record the namespace the jar was rewritten into, in its main manifest section.
///
/// Idempotent: an existing attribute is replaced, so a second remap or a repair
/// cannot accumulate copies. The rest of the jar is copied entry by entry and the
/// original is replaced only once the rewrite is complete.
pub(crate) fn stamp_mapping_namespace(jar: &Path, namespace: &str) -> Result<()> {
    let tmp = jar.with_extension("namespace");
    let _ = fs::remove_file(&tmp);
    let result =
        write_normalized(jar, &tmp, false, Some(namespace)).and_then(|()| publish(&tmp, jar));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

const MAPPING_NAMESPACE_ATTRIBUTE: &str = "Aotium-Mapping-Namespace";

/// `manifest` with the mapping attribute set to `namespace`.
fn stamped_manifest(manifest: &str, namespace: &str) -> String {
    let mut out = String::with_capacity(manifest.len() + 64);
    let mut replaced = false;
    for line in manifest.split_inclusive('\n') {
        let is_attribute = line.split_once(':').is_some_and(|(name, _)| {
            name.trim()
                .eq_ignore_ascii_case(MAPPING_NAMESPACE_ATTRIBUTE)
        });
        if is_attribute {
            if !replaced {
                out.push_str(&format!("{MAPPING_NAMESPACE_ATTRIBUTE}: {namespace}\n"));
                replaced = true;
            }
            continue;
        }
        out.push_str(line);
    }
    if !replaced {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("{MAPPING_NAMESPACE_ATTRIBUTE}: {namespace}\n"));
    }
    out
}

/// Unpack a natives archive into `into`.
///
/// Entry names are third-party input, so every one goes through
/// `enclosed_name` (no absolute names, no `..`), a
/// destination that is already a symlink is refused instead of written through,
/// and `META-INF/` is skipped, exactly like the downloader MDT used to run.
/// The first hostile entry aborts the whole extraction.
pub(crate) fn extract_natives(jar: &Path, into: &Path) -> Result<usize> {
    let mut archive = zip::ZipArchive::new(BufReader::new(open(jar)?))
        .map_err(|error| Error::invalid(format!("无法解析 {}: {error}", jar.display())))?;
    fs::create_dir_all(into)
        .map_err(|error| Error::io(format!("无法创建 {}", into.display()), error))?;
    let mut written = 0usize;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| Error::invalid(format!("无法读取 jar 条目: {error}")))?;
        let name = entry
            .name()
            .map_err(|error| Error::invalid(format!("无法读取 jar 条目名: {error}")))?
            .into_owned();
        if entry.is_dir() || name.starts_with("META-INF/") {
            continue;
        }
        let Some(relative) = entry.enclosed_name() else {
            return Err(Error::invalid(format!(
                "解压 {} 时发现越界路径：{name}",
                jar.display()
            )));
        };
        let target = into.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| Error::io(format!("无法创建 {}", parent.display()), error))?;
        }
        if fs::symlink_metadata(&target).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Err(Error::invalid(format!(
                "{} 是符号链接，拒绝写入",
                target.display()
            )));
        }
        let mut output = File::create(&target)
            .map_err(|error| Error::io(format!("无法写入 {}", target.display()), error))?;
        io::copy(&mut entry, &mut output)
            .map_err(|error| Error::io(format!("无法写入 {}", target.display()), error))?;
        written += 1;
    }
    Ok(written)
}

fn open(path: &Path) -> Result<File> {
    File::open(path).map_err(|error| Error::io(format!("无法读取 {}", path.display()), error))
}

/// Entries a signed jar uses to carry its signature blocks.
fn is_signature_entry(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.starts_with("META-INF/")
        && (upper.ends_with(".SF")
            || upper.ends_with(".RSA")
            || upper.ends_with(".DSA")
            || upper.ends_with(".EC")
            || upper.starts_with("META-INF/SIG-"))
}

/// A jar index lists the entries of the archive it was built from. After a
/// rewrite it points at names that no longer exist, so it has to go.
fn is_index_list(name: &str) -> bool {
    name.eq_ignore_ascii_case("META-INF/INDEX.LIST")
}

/// A manifest `Class-Path` adds entries the launcher did not put there. A
/// locked install cannot allow that: the AOT cache is keyed by the class path,
/// and a jar that quietly extends it defeats both the key and the baseline.
fn is_class_path(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed
        .split_once(':')
        .is_some_and(|(name, _)| name.eq_ignore_ascii_case("Class-Path"))
}

fn manifest_class_path(manifest: &str) -> Option<&str> {
    manifest.lines().find_map(|line| {
        if !is_class_path(line) {
            return None;
        }
        let trimmed = line.trim_start();
        let (_, value) = trimmed.split_once(':')?;
        Some(value.trim())
    })
}

fn check_manifest(manifest: &str, strip_class_path: bool) -> Result<()> {
    if let Some(value) = manifest_class_path(manifest) {
        if !strip_class_path {
            return Err(Error::invalid(format!(
                "manifest 声明了 Class-Path，拒绝归一化：{value}"
            )));
        }
    }
    Ok(())
}

fn is_sealed(line: &str) -> bool {
    line.trim().to_ascii_lowercase().starts_with("sealed:")
}

/// A `Name:` header starts a per-entry section; it never begins a continuation
/// line, which is always indented.
fn is_section_header(line: &str) -> bool {
    line.as_bytes()
        .get(..5)
        .is_some_and(|head| head.eq_ignore_ascii_case(b"name:"))
}

/// Whether the manifest has anything [`cleaned_manifest`] would remove.
fn needs_cleaning(manifest: &str, strip_class_path: bool) -> bool {
    manifest.lines().any(|line| {
        is_sealed(line) || is_section_header(line) || (strip_class_path && is_class_path(line))
    })
}

/// The manifest's main section without `Sealed:` lines, newline endings kept.
///
/// The main section ends at the first blank line; everything after it is a
/// per-entry section and is dropped. Nothing is added to the main section, so
/// `Main-Class` and this launcher's own attributes survive unchanged.
fn cleaned_manifest(manifest: &str, strip_class_path: bool) -> String {
    let mut out = String::with_capacity(manifest.len());
    let mut class_path_continuation = false;
    for line in manifest.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']).is_empty() {
            break;
        }
        let continuation = line.starts_with(' ') || line.starts_with('\t');
        if continuation {
            if class_path_continuation {
                continue;
            }
        } else {
            class_path_continuation = strip_class_path && is_class_path(line);
            if class_path_continuation {
                continue;
            }
        }
        if is_sealed(line) {
            continue;
        }
        out.push_str(line);
    }
    if out.is_empty() {
        return "Manifest-Version: 1.0\n".to_string();
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn jar(path: &Path, entries: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for (name, body) in entries {
            zip.start_file(*name, options).unwrap();
            zip.write_all(body).unwrap();
        }
        zip.finish().unwrap();
    }

    fn names(path: &Path) -> Vec<String> {
        let mut archive = zip::ZipArchive::new(BufReader::new(File::open(path).unwrap())).unwrap();
        (0..archive.len())
            .map(|index| archive.by_index(index).unwrap().name().unwrap().to_string())
            .collect()
    }

    fn manifest(path: &Path) -> String {
        let mut archive = zip::ZipArchive::new(BufReader::new(File::open(path).unwrap())).unwrap();
        let mut entry = archive.by_name("META-INF/MANIFEST.MF").unwrap();
        let mut text = String::new();
        entry.read_to_string(&mut text).unwrap();
        text
    }

    #[test]
    fn the_mapping_namespace_round_trips_and_survives_normalizing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("client.jar");
        jar(
            &path,
            &[
                ("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n"),
                ("ave.class", b"class"),
            ],
        );
        assert!(mapping_namespace(&path).is_none(), "a raw jar has no stamp");

        stamp_mapping_namespace(&path, "intermediary").unwrap();
        assert_eq!(mapping_namespace(&path).as_deref(), Some("intermediary"));
        assert!(names(&path).contains(&"ave.class".to_string()));

        // Stamping again replaces the attribute instead of duplicating it.
        stamp_mapping_namespace(&path, "named").unwrap();
        assert_eq!(mapping_namespace(&path).as_deref(), Some("named"));
        assert_eq!(
            manifest(&path).matches("Aotium-Mapping-Namespace:").count(),
            1
        );

        // The launch normalizes the class path; the attribute is in the main
        // section, so it must survive.
        normalize(&path).unwrap();
        assert_eq!(mapping_namespace(&path).as_deref(), Some("named"));
    }

    #[test]
    fn a_jar_without_a_manifest_has_no_namespace() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.jar");
        jar(&path, &[("a.class", b"class")]);
        assert!(mapping_namespace(&path).is_none());
    }

    #[test]
    fn a_signed_jar_loses_its_signature_and_sealing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("client.jar");
        jar(
            &path,
            &[
                (
                    "META-INF/MANIFEST.MF",
                    b"Manifest-Version: 1.0\nSealed: true\n\nName: ave.class\nSHA-256-Digest: x\n",
                ),
                ("META-INF/MOJANGCS.SF", b"Signature-Version: 1.0\n"),
                ("META-INF/MOJANGCS.RSA", b"\x30\x82"),
                ("ave.class", b"CAFEBABE"),
            ],
        );

        assert!(normalize(&path).unwrap());

        let left = names(&path);
        assert!(!left.iter().any(|name| name.ends_with(".SF")));
        assert!(!left.iter().any(|name| name.ends_with(".RSA")));
        assert!(left.iter().any(|name| name == "ave.class"));
        let text = manifest(&path);
        assert!(!text.to_ascii_lowercase().contains("sealed:"));
        assert!(
            !text.contains("Name:"),
            "per-entry sections are gone: {text}"
        );
        assert!(!text.contains("SHA-256-Digest"), "{text}");
        assert!(text.contains("Manifest-Version: 1.0"), "{text}");
    }

    #[test]
    fn per_entry_digest_sections_are_removed_from_an_unsigned_jar() {
        // The Mojang client jar has per-entry digests and no signature files.
        // Those sections alone stall the JVM's AOT recorder, so they go too.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("client.jar");
        jar(
            &path,
            &[
                (
                    "META-INF/MANIFEST.MF",
                    b"Manifest-Version: 1.0\r\nMain-Class: net.minecraft.client.Main\r\n\r\nName: a/B.class\r\nSHA-384-Digest: x\r\n\r\n",
                ),
                ("a/B.class", b"CAFEBABE"),
            ],
        );

        assert!(normalize(&path).unwrap());

        let text = manifest(&path);
        assert_eq!(
            text,
            "Manifest-Version: 1.0\r\nMain-Class: net.minecraft.client.Main\r\n"
        );
        assert!(names(&path).contains(&"a/B.class".to_string()));
    }

    #[test]
    fn a_manifest_class_path_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("mod.jar");
        jar(
            &path,
            &[
                (
                    "META-INF/MANIFEST.MF",
                    b"Manifest-Version: 1.0\r\nClass-Path: lib/hidden.jar\r\n\r\n",
                ),
                ("a/Thing.class", b"CAFEBABE"),
            ],
        );
        let before = fs::read(&path).unwrap();

        let error = normalize(&path).unwrap_err();
        assert!(error.to_string().contains("Class-Path"), "{error}");
        assert_eq!(
            fs::read(&path).unwrap(),
            before,
            "refused before any rewrite"
        );
    }

    #[test]
    fn a_mod_class_path_is_removed_instead_of_refusing_the_pack() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("mods").join("mod.jar");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        jar(
            &path,
            &[
                (
                    "META-INF/MANIFEST.MF",
                    b"Manifest-Version: 1.0\r\nClass-Path: toml-3.8.1.jar core-3.8.1.jar\r\n\r\n",
                ),
                ("a/Thing.class", b"CAFEBABE"),
            ],
        );

        assert!(normalize_at(&path).unwrap());

        let text = manifest(&path);
        assert!(!text.to_ascii_lowercase().contains("class-path"), "{text}");
        assert!(names(&path).contains(&"a/Thing.class".to_string()));
    }

    #[test]
    fn stale_indexes_and_generic_signature_blocks_are_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("mod.jar");
        jar(
            &path,
            &[
                ("META-INF/INDEX.LIST", b"JarIndex-Version: 1.0\n"),
                ("META-INF/SIG-EXAMPLE", b"\x30\x82"),
                ("a/Thing.class", b"CAFEBABE"),
            ],
        );

        assert!(normalize(&path).unwrap());
        assert_eq!(names(&path), vec!["a/Thing.class".to_string()]);
    }

    #[test]
    fn normalizing_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("client.jar");
        jar(
            &path,
            &[
                (
                    "META-INF/MANIFEST.MF",
                    b"Manifest-Version: 1.0\nSealed: true\n\nName: a.class\nSHA-256-Digest: x\n",
                ),
                ("META-INF/MOJANGCS.RSA", b"\x30\x82"),
                ("a.class", b"CAFEBABE"),
            ],
        );

        assert!(normalize(&path).unwrap());
        let once = fs::read(&path).unwrap();
        assert!(!normalize(&path).unwrap(), "already clean: no rewrite");
        assert_eq!(fs::read(&path).unwrap(), once);
    }

    #[test]
    fn the_rewrite_keeps_no_backup_and_no_temporary() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("client.jar");
        jar(
            &path,
            &[
                ("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n"),
                ("META-INF/MOJANGCS.SF", b"Signature-Version: 1.0\n"),
                ("ave.class", b"CAFEBABE"),
            ],
        );

        assert!(normalize(&path).unwrap());

        let left: Vec<String> = fs::read_dir(tmp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, vec!["client.jar".to_string()], "in place, no copy");
    }

    #[test]
    fn natives_are_unpacked_without_meta_inf() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("natives.jar");
        jar(
            &path,
            &[
                ("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n"),
                ("liblwjgl.so", b"elf"),
                ("sub/lwjgl.dll", b"pe"),
            ],
        );
        let into = tmp.path().join("1.8.9-natives");

        assert_eq!(extract_natives(&path, &into).unwrap(), 2);

        assert_eq!(fs::read(into.join("liblwjgl.so")).unwrap(), b"elf");
        assert_eq!(fs::read(into.join("sub/lwjgl.dll")).unwrap(), b"pe");
        assert!(!into.join("META-INF/MANIFEST.MF").exists());
    }

    #[test]
    fn a_natives_entry_that_escapes_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("natives.jar");
        jar(&path, &[("../escape.so", b"elf")]);
        let into = tmp.path().join("natives");

        let error = extract_natives(&path, &into).unwrap_err();

        assert!(error.to_string().contains("越界"), "{error}");
        assert!(!tmp.path().join("escape.so").exists());
    }

    #[test]
    fn an_unsigned_unsealed_jar_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("library.jar");
        jar(
            &path,
            &[
                ("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n"),
                ("a/Thing.class", b"CAFEBABE"),
            ],
        );
        let before = fs::read(&path).unwrap();

        assert!(!normalize(&path).unwrap());
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    #[test]
    fn a_patched_client_is_recognised_by_its_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("client.jar");
        jar(
            &path,
            &[(
                "META-INF/MANIFEST.MF",
                b"Manifest-Version: 1.0\nAotium-Client-Patch: celeritas-lwjgl3\n",
            )],
        );
        assert!(is_patched_client(&path).unwrap());
    }

    #[test]
    fn an_ordinary_client_is_not_patched() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("client.jar");
        jar(
            &path,
            &[("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n")],
        );
        assert!(!is_patched_client(&path).unwrap());
    }
}
