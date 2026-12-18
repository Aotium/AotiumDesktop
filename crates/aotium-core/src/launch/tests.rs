//! Tests for launch assembly: version chains, arguments, Java choice, natives
//! and AOT cache selection. Only the real-game `live_*` tests are ignored.

use std::collections::HashMap;

use super::aot_cache::aot_cache;
use super::build::is_1_8;
use super::java::parse_java_major;
use super::manifest::{
    client_jar, features, load_chain, maven_path, rules_allow, substitute, OsRule, Rule,
    MAX_CHAIN_DEPTH,
};
#[cfg(unix)]
use super::natives::ascii_natives_mirror;
use super::natives::{find_natives, lwjgl_needs_ascii_natives};
use super::*;

/// An empty ZIP. Fixtures only need the client/library jars to exist and to be
/// readable, and launch now normalizes every class path entry.
const EMPTY_JAR: &[u8] =
    b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00";

/// A class-path jar that is both signed and sealed, the shape an install made
/// before jars were normalized still has.
fn write_signed_jar(path: &Path) {
    use std::io::Write;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("META-INF/MANIFEST.MF", options).unwrap();
    zip.write_all(b"Manifest-Version: 1.0\nSealed: true\n")
        .unwrap();
    zip.start_file("META-INF/MOJANGCS.SF", options).unwrap();
    zip.write_all(b"Signature-Version: 1.0\n").unwrap();
    zip.start_file("com/example/Thing.class", options).unwrap();
    zip.write_all(b"CAFEBABE").unwrap();
    zip.finish().unwrap();
}

fn entry_names(path: &Path) -> Vec<String> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    (0..archive.len())
        .map(|index| archive.by_index(index).unwrap().name().unwrap().to_string())
        .collect()
}

/// The class-path entries the assembled command actually passes.
fn classpath_entries(launch: &Command) -> usize {
    launch
        .args
        .iter()
        .position(|arg| arg == "-cp" || arg == "-classpath")
        .map(|index| launch.args[index + 1].split([':', ';']).count())
        .unwrap_or(0)
}

/// The `-Djava.library.path=` the assembled command carries, if any.
fn library_path(launch: &Command) -> Option<&str> {
    launch
        .args
        .iter()
        .find_map(|arg| arg.strip_prefix("-Djava.library.path="))
}

fn manifest_of(path: &Path) -> String {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut text = String::new();
    use std::io::Read;
    archive
        .by_name("META-INF/MANIFEST.MF")
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    text
}

#[test]
fn every_class_path_jar_is_normalized() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fixture(root);
    // A library that is still signed and sealed from the raw download.
    let library = root.join("libraries/com/mojang/patchy/1.1/patchy-1.1.jar");
    write_signed_jar(&library);

    let options = Options {
        runtimes: Some(managed_runtime(root, 28)),
        ..Options::default()
    };
    prepare(root, "1.8.9", &Credentials::offline("Steve"), &options).unwrap();

    let names = entry_names(&library);
    assert!(
        !names.iter().any(|name| name.ends_with(".SF")),
        "signature blocks are gone: {names:?}"
    );
    assert!(names.iter().any(|name| name == "com/example/Thing.class"));
    assert!(!manifest_of(&library)
        .to_ascii_lowercase()
        .contains("sealed:"));
}

#[test]
fn an_offline_uuid_is_the_one_the_game_computes() {
    // Java: UUID.nameUUIDFromBytes("OfflinePlayer:Steve") — MD5, version 3.
    // Deriving it from SHA-1 gives 1cc1131d-d8e4-3ae5-964c-4afd4f9ba6c1, which
    // no server agrees with.
    assert_eq!(
        offline_uuid("Steve"),
        "5627dd98-e6be-3c21-b8a8-e92344183641"
    );
    assert_eq!(offline_uuid("Alex"), offline_uuid("Alex"));
    assert_ne!(offline_uuid("Alex"), offline_uuid("Steve"));
}

#[test]
fn offline_credentials_are_stable_and_legacy() {
    let a = Credentials::offline("Steve");
    let b = Credentials::offline("Steve");
    assert_eq!(a, b);
    assert_eq!(a.user_type, "legacy");
    assert_eq!(a.access_token, "0");
    assert_eq!(a.uuid.len(), 36);
    assert_ne!(a.uuid, Credentials::offline("Alex").uuid);
}

/// A managed runtime at `<root>/dependencies/java/<version>/bin/java`, as the picker
/// leaves it. A JDK is recognised by `javac`, so the fixture writes one beside
/// `java`. Returns the runtimes directory.
fn managed_runtime(root: &Path, major: u32) -> PathBuf {
    let version = format!("{major}.0.1+1");
    let bin =
        crate::java::install_dir(&root.join("dependencies").join("java"), &version).join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_java(&bin, major);
    std::fs::write(bin.join("javac"), b"#!/bin/sh\n").unwrap();
    root.join("dependencies").join("java")
}

#[test]
fn aot_status_explains_why_a_trained_cache_would_be_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    let runtimes = managed_runtime(tmp.path(), 28);
    let version_dir = tmp.path().join("versions/1.8.9");
    let cache = version_dir.join("1.8.9.aot");
    let unsigned = version_dir.join("1.8.9.unsigned.jar");
    let agent = version_dir.join("1.8.9.aot-agent.jar");

    // Untrained: nothing to say at all.
    assert!(aot_status(&version_dir, "1.8.9", &runtimes).is_none());

    std::fs::write(&cache, b"cache").unwrap();
    std::fs::write(&unsigned, EMPTY_JAR).unwrap();
    std::fs::write(&agent, b"agent").unwrap();
    std::fs::write(
        version_dir.join("1.8.9.aot.json"),
        r#"{"java_major":28,"java_version":"28.0.1+1","unsigned_jar":"1.8.9.unsigned.jar","agent":"1.8.9.aot-agent.jar","unsigned_jar_size":22}"#,
    )
    .unwrap();
    let ready = aot_status(&version_dir, "1.8.9", &runtimes)
        .unwrap()
        .unwrap();
    assert!(ready.contains("Java 28"), "{ready}");

    std::fs::remove_file(&unsigned).unwrap();
    let broken = aot_status(&version_dir, "1.8.9", &runtimes)
        .unwrap()
        .unwrap_err();
    assert!(
        broken.to_string().contains("1.8.9.unsigned.jar"),
        "{broken}"
    );

    // A cache trained by a runtime that has since been removed is equally
    // unusable, and the log names that runtime.
    std::fs::write(&unsigned, EMPTY_JAR).unwrap();
    std::fs::write(
        version_dir.join("1.8.9.aot.json"),
        r#"{"java_major":25,"java_version":"25.0.5+8","unsigned_jar":"1.8.9.unsigned.jar","agent":"1.8.9.aot-agent.jar","unsigned_jar_size":22}"#,
    )
    .unwrap();
    let missing = aot_status(&version_dir, "1.8.9", &runtimes)
        .unwrap()
        .unwrap_err();
    assert!(missing.to_string().contains("25.0.5+8"), "{missing}");
}

#[test]
fn a_cache_whose_jar_was_rewritten_since_training_is_stale() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    let runtimes = managed_runtime(tmp.path(), 28);
    let version_dir = tmp.path().join("versions/1.8.9");
    std::fs::write(version_dir.join("1.8.9.aot"), b"cache").unwrap();
    std::fs::write(version_dir.join("1.8.9.unsigned.jar"), EMPTY_JAR).unwrap();
    std::fs::write(version_dir.join("1.8.9.aot-agent.jar"), b"agent").unwrap();
    // Trained on a 100-byte jar; the file on disk is EMPTY_JAR (22 bytes).
    std::fs::write(
        version_dir.join("1.8.9.aot.json"),
        r#"{"java_major":28,"java_version":"28.0.1+1","unsigned_jar":"1.8.9.unsigned.jar","agent":"1.8.9.aot-agent.jar","unsigned_jar_size":100}"#,
    )
    .unwrap();

    let stale = aot_status(&version_dir, "1.8.9", &runtimes)
        .unwrap()
        .unwrap_err();
    assert!(stale.to_string().contains("重新训练"), "{stale}");
    assert!(aot_cache(&version_dir, "1.8.9", &runtimes).is_none());
}

#[test]
fn prepare_uses_a_downloaded_runtime_when_it_has_one() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    let runtimes = managed_runtime(tmp.path(), 28);
    let java = crate::java::install_dir(&runtimes, "28.0.1+1").join("bin/java");

    let options = Options {
        runtimes: Some(runtimes),
        ..Options::default()
    };
    let launch = prepare(
        tmp.path(),
        "1.8.9",
        &Credentials::offline("Steve"),
        &options,
    )
    .unwrap();
    assert_eq!(launch.exe, java, "the managed runtime is used");
    // A plain install is named, not intermediary, so nothing claims a loader
    // namespace.
    assert!(!launch
        .args
        .iter()
        .any(|arg| arg.starts_with("-Dfabric.gameMappingNamespace=")));
}

#[test]
fn a_finished_training_run_pins_the_launch_to_its_own_jvm_and_cache() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    let runtimes = managed_runtime(tmp.path(), 28);
    let version_dir = tmp.path().join("versions/1.8.9");
    let cache = version_dir.join("1.8.9.aot");
    let unsigned = version_dir.join("1.8.9.unsigned.jar");
    let agent = version_dir.join("1.8.9.aot-agent.jar");
    std::fs::write(&cache, b"cache").unwrap();
    std::fs::write(&unsigned, EMPTY_JAR).unwrap();
    std::fs::write(&agent, b"agent").unwrap();
    std::fs::write(
        version_dir.join("1.8.9.aot.json"),
        r#"{"java_major":28,"java_version":"28.0.1+1","unsigned_jar":"1.8.9.unsigned.jar","agent":"1.8.9.aot-agent.jar","unsigned_jar_size":22}"#,
    )
    .unwrap();

    let found = aot_cache(&version_dir, "1.8.9", &runtimes).expect("cache + metadata");
    assert_eq!(found.cache, cache);
    assert_eq!(found.java_major, 28);
    assert_eq!(found.unsigned_jar, unsigned);

    let options = Options {
        runtimes: Some(runtimes),
        ..Options::default()
    };
    let launch = prepare(
        tmp.path(),
        "1.8.9",
        &Credentials::offline("Steve"),
        &options,
    )
    .unwrap();
    assert!(
        launch
            .args
            .iter()
            .any(|arg| arg == "-XX:AOTCache=1.8.9.aot"),
        "{:?}",
        launch.args
    );
    // A replay without the pair the cache was trained and assembled with makes
    // the JVM drop the cache without failing, so the flags have to be on the
    // replay line and the unlock has to come first.
    let unlock = launch
        .args
        .iter()
        .position(|arg| arg == "-XX:+UnlockDiagnosticVMOptions")
        .expect("diagnostic unlock on the replay line");
    let streamable = launch
        .args
        .iter()
        .position(|arg| arg == "-XX:+AOTStreamableObjects")
        .expect("streamable heap on the replay line");
    assert!(unlock < streamable, "{:?}", launch.args);
    assert_eq!(
        launch
            .args
            .iter()
            .filter(|arg| *arg == "-XX:+AOTStreamableObjects")
            .count(),
        1,
        "{:?}",
        launch.args
    );
    assert!(
        launch
            .args
            .iter()
            .any(|arg| arg == &format!("-javaagent:{}", agent.display())),
        "{:?}",
        launch.args
    );
}

#[test]
fn a_legacy_launch_goes_through_the_agent() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    let runtimes = managed_runtime(tmp.path(), 28);
    let version_dir = tmp.path().join("versions/1.5.2");
    std::fs::create_dir_all(&version_dir).unwrap();
    std::fs::write(
        version_dir.join("1.5.2.json"),
        r#"{"id":"1.5.2","mainClass":"net.minecraft.launchwrapper.Launch","minecraftArguments":"${auth_player_name} --gameDir ${game_directory}","libraries":[]}"#,
    )
    .unwrap();
    std::fs::write(version_dir.join("1.5.2.jar"), EMPTY_JAR).unwrap();

    let launch = prepare(
        tmp.path(),
        "1.5.2",
        &Credentials::offline("Tester"),
        &Options {
            runtimes: Some(runtimes),
            ..Default::default()
        },
    )
    .unwrap();
    let args = &launch.args;
    let agent = version_dir.join("1.5.2.legacy-agent.jar");
    assert!(agent.is_file(), "the agent is written next to the version");
    // The wrapper's own main class cannot start on Java 9+, so the agent
    // supplies the entry point and the class files' applet references.
    assert!(args
        .iter()
        .any(|arg| arg == &format!("-javaagent:{}", agent.display())));
    assert!(
        args.last().is_some_and(|arg| arg == LEGACY_MAIN)
            || args.iter().any(|arg| arg == LEGACY_MAIN)
    );
    // The agent is on the class path too, so training and launch share the
    // same class path (the AOT cache is keyed by it).
    assert!(
        args.iter().any(|arg| arg
            .split(':')
            .any(|entry| entry == agent.display().to_string())),
        "{args:?}"
    );
    // No module patching and no system class loader: both would keep the
    // game's classes out of an AOT cache.
    assert!(!args.iter().any(|arg| arg == "--patch-module"));
    assert!(!args
        .iter()
        .any(|arg| arg.starts_with("-Djava.system.class.loader")));
}

#[test]
fn only_1_8_counts_as_the_netty_4_line() {
    assert!(is_1_8("1.8"));
    assert!(is_1_8("1.8.9"));
    assert!(is_1_8("1.8.9-pre1"));
    assert!(!is_1_8("1.80"));
    assert!(!is_1_8("1.7.10"));
    assert!(!is_1_8("1.9"));
    assert!(!is_1_8("1.12.2"));
}

#[test]
fn a_vanilla_1_8_launch_disables_the_broken_netty_epoll_transport() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    let runtimes = managed_runtime(tmp.path(), 28);
    let options = Options {
        runtimes: Some(runtimes),
        ..Default::default()
    };

    let launch = prepare(
        tmp.path(),
        "1.8.9",
        &Credentials::offline("Tester"),
        &options,
    )
    .unwrap();
    let arg = launch
        .args
        .iter()
        .find(|arg| arg.starts_with("-Dio.netty.native.workdir="))
        .expect("1.8.x has to keep netty 4.0's epoll native library out of the JVM");
    // The value has to name something that exists and is *not* a directory:
    // netty's extraction then fails, `Epoll.isAvailable()` answers false and
    // the game falls back to NIO.
    let anchor = Path::new(arg.trim_start_matches("-Dio.netty.native.workdir="));
    assert!(anchor.is_file(), "{anchor:?}");

    // A loader profile runs on 28 as well now, so it hits the same broken
    // netty and gets the same workaround.
    let fabric = prepare(
        tmp.path(),
        "1.8.9+Fabric0.15.11",
        &Credentials::offline("Tester"),
        &options,
    )
    .unwrap();
    assert!(
        fabric
            .args
            .iter()
            .any(|arg| arg.starts_with("-Dio.netty.native.workdir=")),
        "{:?}",
        fabric.args
    );
}

#[test]
fn a_vanilla_launch_does_not_carry_the_legacy_agent() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    let runtimes = managed_runtime(tmp.path(), 28);
    let launch = prepare(
        tmp.path(),
        "1.8.9",
        &Credentials::offline("Tester"),
        &Options {
            runtimes: Some(runtimes),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        !launch
            .args
            .iter()
            .any(|arg| arg.starts_with("-javaagent:") || arg == LEGACY_MAIN),
        "{:?}",
        launch.args
    );
}

#[test]
fn java_majors_are_accepted_the_way_the_game_needs_them() {
    assert_eq!(
        parse_java_major("openjdk version \"25.0.1\" 2026-01-20"),
        Some(25)
    );
    assert_eq!(
        parse_java_major("java version \"1.8.0_412\"\nJava(TM) SE"),
        Some(8)
    );
    assert_eq!(
        parse_java_major("openjdk version \"17\" 2021-09-14"),
        Some(17)
    );
    assert_eq!(parse_java_major("no version here"), None);
}

#[test]
fn maven_paths_are_derived_for_libraries_without_an_artifact() {
    assert_eq!(
        maven_path("org.ow2.asm:asm:4.1").as_deref(),
        Some("org/ow2/asm/asm/4.1/asm-4.1.jar")
    );
    assert_eq!(
        maven_path("org.lwjgl:lwjgl:2.9.4:natives-linux").as_deref(),
        Some("org/lwjgl/lwjgl/2.9.4/lwjgl-2.9.4-natives-linux.jar")
    );
    assert_eq!(maven_path("broken"), None);
}

#[test]
fn placeholders_are_replaced_and_unknown_ones_survive() {
    let vars = HashMap::from([("a", "1".to_string()), ("b", "two".to_string())]);
    assert_eq!(substitute("${a}-${b}", &vars), "1-two");
    assert_eq!(substitute("${a}", &vars), "1");
    assert_eq!(substitute("${missing}", &vars), "${missing}");
    assert_eq!(substitute("plain", &vars), "plain");
    assert_eq!(substitute("${unterminated", &vars), "${unterminated");
}

#[test]
fn rules_follow_os_and_last_match_wins() {
    // A rule for another OS never matches.
    let other = if cfg!(windows) { "linux" } else { "windows" };
    let rules = Some(vec![Rule {
        action: "allow".into(),
        os: Some(OsRule {
            name: Some(other.into()),
            arch: None,
        }),
        features: None,
    }]);
    assert!(!rules_allow(&rules, &features(false)));

    // No rules: allowed.
    assert!(rules_allow(&None, &features(false)));

    // allow then disallow -> disallow wins (last match).
    let rules = Some(vec![
        Rule {
            action: "allow".into(),
            os: None,
            features: None,
        },
        Rule {
            action: "disallow".into(),
            os: None,
            features: None,
        },
    ]);
    assert!(!rules_allow(&rules, &features(false)));
}

fn write_version(root: &Path, id: &str, json: serde_json::Value) {
    let dir = root.join("versions").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{id}.json")),
        serde_json::to_string_pretty(&json).unwrap(),
    )
    .unwrap();
}

fn fixture(root: &Path) {
    write_version(
        root,
        "1.8.9",
        serde_json::json!({
            "id": "1.8.9",
            "type": "release",
            "mainClass": "net.minecraft.client.main.Main",
            "minecraftArguments": "--username ${auth_player_name} --uuid ${auth_uuid} --accessToken ${auth_access_token} --assetsDir ${assets_root} --assetIndex ${assets_index_name} --userType ${user_type}",
            "assetIndex": { "id": "1.8" },
            "javaVersion": { "majorVersion": 8 },
            "libraries": [
                { "name": "com.mojang:patchy:1.1", "downloads": { "artifact": { "path": "com/mojang/patchy/1.1/patchy-1.1.jar" } } },
                { "name": "org.lwjgl:lwjgl:2.9.4", "downloads": { "artifact": { "path": "org/lwjgl/lwjgl/2.9.4/lwjgl-2.9.4.jar" } } }
            ]
        }),
    );
    write_version(
        root,
        "1.8.9+Fabric0.15.11",
        serde_json::json!({
            "id": "1.8.9+Fabric0.15.11",
            "inheritsFrom": "1.8.9",
            "mainClass": "net.fabricmc.loader.impl.launch.knot.KnotClient",
            "arguments": { "jvm": ["-DFabricMcEmu= net.minecraft.client.main.Main"], "game": [] },
            "libraries": [
                { "name": "net.fabricmc:fabric-loader:0.15.11", "downloads": { "artifact": { "path": "net/fabricmc/fabric-loader/0.15.11/fabric-loader-0.15.11.jar" } } }
            ]
        }),
    );

    // Pretend everything is installed.
    for relative in [
        "com/mojang/patchy/1.1/patchy-1.1.jar",
        "org/lwjgl/lwjgl/2.9.4/lwjgl-2.9.4.jar",
        "net/fabricmc/fabric-loader/0.15.11/fabric-loader-0.15.11.jar",
    ] {
        let path = root.join("libraries").join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, EMPTY_JAR).unwrap();
    }
    let jar = root.join("versions/1.8.9/1.8.9.jar");
    std::fs::write(&jar, EMPTY_JAR).unwrap();
    std::fs::create_dir_all(root.join("versions/1.8.9/1.8.9-natives")).unwrap();

    // A loader install is a copy of the vanilla directory, so the jar inside it
    // still carries the parent's name — which is what the launcher must find.
    let loader_dir = root.join("versions/1.8.9+Fabric0.15.11");
    std::fs::create_dir_all(&loader_dir).unwrap();
    std::fs::copy(&jar, loader_dir.join("1.8.9.jar")).unwrap();
    std::fs::create_dir_all(loader_dir.join("1.8.9-natives")).unwrap();
}

/// A fake Java that answers `-version` with the given major.
fn fake_java(dir: &Path, major: u32) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("java");
    std::fs::write(
        &path,
        format!("#!/bin/sh\necho 'openjdk version \"{major}.0.1\" 2026-01-01' >&2\nexit 0\n"),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
    }
    path
}

#[path = "tests/native_paths.rs"]
mod native_paths;

#[path = "tests/profiles.rs"]
mod profiles;

#[cfg(target_os = "linux")]
#[test]
fn gamescope_enabled_without_the_appimage_fails_before_spawning() {
    let options = Options {
        gamescope: Some(PathBuf::from("/nonexistent/gamescope.AppImage")),
        sandbox_helper: Some(PathBuf::from("/proc/self/exe")),
        ..Options::default()
    };
    let error = process_command(
        Path::new("/game"),
        "1.21.1",
        Path::new("/jdk/bin/java"),
        &[],
        Path::new("/game/versions/1.21.1"),
        &options,
        false,
        false,
    )
    .expect_err("a missing gamescope must be reported");
    assert!(error.to_string().contains("Gamescope"), "{error}");
}
