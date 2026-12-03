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
fn classpath_entries(launch: &Launch) -> usize {
    launch
        .command
        .args
        .iter()
        .position(|arg| arg == "-cp" || arg == "-classpath")
        .map(|index| launch.command.args[index + 1].split([':', ';']).count())
        .unwrap_or(0)
}

/// The `-Djava.library.path=` the assembled command carries, if any.
fn library_path(launch: &Launch) -> Option<&str> {
    launch
        .command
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
fn every_class_path_jar_is_normalized_not_only_the_lwjgl3_client() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fixture(root);
    // A plain (non-LWJGL3) install whose library is still signed and sealed.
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

/// A managed runtime at `<root>/依赖/java/<version>/bin/java`, as the picker
/// leaves it. A JDK is recognised by `javac`, so the fixture writes one beside
/// `java`. Returns the runtimes directory.
fn managed_runtime(root: &Path, major: u32) -> PathBuf {
    let version = format!("{major}.0.1+1");
    let bin = crate::java::install_dir(&root.join("依赖").join("java"), &version).join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_java(&bin, major);
    std::fs::write(bin.join("javac"), b"#!/bin/sh\n").unwrap();
    root.join("依赖").join("java")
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
    assert_eq!(launch.command.exe, java, "the managed runtime is used");
    // A plain install is named, not intermediary, so nothing claims a loader
    // namespace.
    assert!(!launch
        .command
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
            .command
            .args
            .iter()
            .any(|arg| arg == "-XX:AOTCache=1.8.9.aot"),
        "{:?}",
        launch.command.args
    );
    // A replay without the pair the cache was trained and assembled with makes
    // the JVM drop the cache without failing, so the flags have to be on the
    // replay line and the unlock has to come first.
    let unlock = launch
        .command
        .args
        .iter()
        .position(|arg| arg == "-XX:+UnlockDiagnosticVMOptions")
        .expect("diagnostic unlock on the replay line");
    let streamable = launch
        .command
        .args
        .iter()
        .position(|arg| arg == "-XX:+AOTStreamableObjects")
        .expect("streamable heap on the replay line");
    assert!(unlock < streamable, "{:?}", launch.command.args);
    assert_eq!(
        launch
            .command
            .args
            .iter()
            .filter(|arg| *arg == "-XX:+AOTStreamableObjects")
            .count(),
        1,
        "{:?}",
        launch.command.args
    );
    assert!(
        launch
            .command
            .args
            .iter()
            .any(|arg| arg == &format!("-javaagent:{}", agent.display())),
        "{:?}",
        launch.command.args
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
    let args = &launch.command.args;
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
        .command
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
            .command
            .args
            .iter()
            .any(|arg| arg.starts_with("-Dio.netty.native.workdir=")),
        "{:?}",
        fabric.command.args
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
            .command
            .args
            .iter()
            .any(|arg| arg.starts_with("-javaagent:") || arg == LEGACY_MAIN),
        "{:?}",
        launch.command.args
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

#[test]
fn natives_placeholders_are_substituted_with_an_absolute_path() {
    // Modern profiles pass four `-D…=${natives_directory}` flags. Leaving them
    // literal makes JNA/LWJGL/Netty create a directory *named*
    // `${natives_directory}` relative to the game directory.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write_version(
        root,
        "26.3",
        serde_json::json!({
            "id": "26.3",
            "type": "release",
            "mainClass": "net.minecraft.client.main.Main",
            "assetIndex": { "id": "34" },
            "javaVersion": { "majorVersion": 21 },
            "arguments": {
                "jvm": [
                    "-Djava.library.path=${natives_directory}/java",
                    "-Djna.tmpdir=${natives_directory}/jna",
                    "-Dorg.lwjgl.system.SharedLibraryExtractPath=${natives_directory}/lwjgl",
                    "-Dio.netty.native.workdir=${natives_directory}/netty"
                ],
                "game": []
            },
            "libraries": []
        }),
    );
    std::fs::write(root.join("versions/26.3/26.3.jar"), EMPTY_JAR).unwrap();
    std::fs::create_dir_all(root.join("versions/26.3/26.3-natives")).unwrap();

    let options = Options {
        runtimes: Some(managed_runtime(root, 28)),
        ..Options::default()
    };
    let launch = prepare(root, "26.3", &Credentials::offline("Steve"), &options).unwrap();
    let args = &launch.command.args;
    let natives = root.join("versions/26.3/26.3-natives");

    assert!(
        args.iter()
            .any(|arg| arg == &format!("-Djava.library.path={}/java", natives.display())),
        "the profile's own flag must point at the real directory: {args:?}"
    );
    assert!(
        !args.iter().any(|arg| arg.contains("${")),
        "unsubstituted placeholder: {args:?}"
    );
    assert_eq!(
        args.iter()
            .filter(|arg| arg.starts_with("-Djava.library.path="))
            .count(),
        1,
        "the profile already set it, so the launcher must not add a second: {args:?}"
    );
}

#[test]
fn a_library_the_profile_already_carries_is_not_put_on_the_class_path_twice() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    // 1.5.2 ships ASM 7.0 in its own library list; an Ornithe profile prepends
    // ASM 9.10.1. Fabric Loader refuses to start when both are on the class
    // path ("duplicate ASM classes found on classpath"), so the profile's copy
    // has to be the only one there.
    write_version(
        root,
        "1.5.2",
        serde_json::json!({
            "id": "1.5.2",
            "mainClass": "net.minecraft.client.main.Main",
            "minecraftArguments": "--username ${auth_player_name}",
            "libraries": [
                { "name": "org.ow2.asm:asm:7.0", "downloads": { "artifact": { "path": "org/ow2/asm/asm/7.0/asm-7.0.jar" } } },
                { "name": "org.ow2.asm:asm-tree:7.0", "downloads": { "artifact": { "path": "org/ow2/asm/asm-tree/7.0/asm-tree-7.0.jar" } } }
            ]
        }),
    );
    write_version(
        root,
        "1.5.2-ornithe-0.20.1",
        serde_json::json!({
            "id": "1.5.2-ornithe-0.20.1",
            "mainClass": "net.fabricmc.loader.impl.launch.knot.KnotClient",
            "mdtLoader": { "id": "ornithe", "version": "0.20.1" },
            "libraries": [
                { "name": "org.ow2.asm:asm:9.10.1", "downloads": { "artifact": { "path": "org/ow2/asm/asm/9.10.1/asm-9.10.1.jar" } } },
                { "name": "org.ow2.asm:asm-tree:9.10.1", "downloads": { "artifact": { "path": "org/ow2/asm/asm-tree/9.10.1/asm-tree-9.10.1.jar" } } },
                { "name": "net.fabricmc:fabric-loader:0.20.1", "downloads": { "artifact": { "path": "net/fabricmc/fabric-loader/0.20.1/fabric-loader-0.20.1.jar" } } },
                // The merged profile: the vanilla half follows the loader's, as
                // the installer writes it on disk.
                { "name": "org.ow2.asm:asm:7.0", "downloads": { "artifact": { "path": "org/ow2/asm/asm/7.0/asm-7.0.jar" } } },
                { "name": "org.ow2.asm:asm-tree:7.0", "downloads": { "artifact": { "path": "org/ow2/asm/asm-tree/7.0/asm-tree-7.0.jar" } } }
            ]
        }),
    );
    for relative in [
        "org/ow2/asm/asm/7.0/asm-7.0.jar",
        "org/ow2/asm/asm-tree/7.0/asm-tree-7.0.jar",
        "org/ow2/asm/asm/9.10.1/asm-9.10.1.jar",
        "org/ow2/asm/asm-tree/9.10.1/asm-tree-9.10.1.jar",
        "net/fabricmc/fabric-loader/0.20.1/fabric-loader-0.20.1.jar",
    ] {
        let path = root.join("libraries").join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, EMPTY_JAR).unwrap();
    }
    let dir = root.join("versions/1.5.2-ornithe-0.20.1");
    std::fs::write(dir.join("1.5.2-ornithe-0.20.1.jar"), EMPTY_JAR).unwrap();

    let options = Options {
        runtimes: Some(managed_runtime(root, 28)),
        ..Options::default()
    };
    let launch = prepare(
        root,
        "1.5.2-ornithe-0.20.1",
        &Credentials::offline("Steve"),
        &options,
    )
    .unwrap();
    let classpath = launch
        .command
        .args
        .iter()
        .position(|arg| arg == "-cp")
        .map(|index| launch.command.args[index + 1].clone())
        .expect("classpath");
    let asm: Vec<&str> = classpath
        .split(&[':', ';'][..])
        .filter(|entry| entry.contains("/asm/") || entry.contains("/asm-tree/"))
        .collect();
    assert_eq!(asm.len(), 2, "one jar per coordinate: {classpath}");
    assert!(
        asm.iter().all(|entry| entry.contains("9.10.1")),
        "the profile's version wins: {asm:?}"
    );
}

/// A jar with one class entry, so the applet detection has something to find.
fn write_class_jar(path: &Path, class: &str) {
    use std::io::Write;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    zip.start_file(class, zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"CAFEBABE").unwrap();
    zip.finish().unwrap();
}

#[test]
fn a_loader_profile_on_an_applet_client_gets_the_applet_shim() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    // 1.5.2's client starts as an applet; Fabric Loader boots those through its
    // own `AppletMain`, which implements java.applet, and JDK 28 has no such
    // package. The rename agent supplies it, and `fabric.systemLibraries` is
    // what lets Knot resolve the shims instead of defining a second copy.
    for id in ["1.5.2", "1.5.2-ornithe-0.20.1"] {
        write_version(
            root,
            id,
            serde_json::json!({
                "id": id,
                "mainClass": "net.fabricmc.loader.impl.launch.knot.KnotClient",
                "mdtLoader": { "id": "ornithe", "version": "0.20.1" },
                "libraries": []
            }),
        );
        write_class_jar(
            &root.join("versions").join(id).join(format!("{id}.jar")),
            "net/minecraft/client/MinecraftApplet.class",
        );
    }
    let options = Options {
        runtimes: Some(managed_runtime(root, 28)),
        ..Options::default()
    };
    let launch = prepare(
        root,
        "1.5.2-ornithe-0.20.1",
        &Credentials::offline("Steve"),
        &options,
    )
    .unwrap();
    let shim = root.join("versions/1.5.2-ornithe-0.20.1/1.5.2-ornithe-0.20.1.legacy-agent.jar");
    assert!(shim.is_file(), "the agent is written next to the version");
    assert!(
        launch
            .command
            .args
            .iter()
            .any(|arg| arg == &format!("-javaagent:{}", shim.display())),
        "the applet rename agent is attached: {:?}",
        launch.command.args
    );
    assert!(
        launch
            .command
            .args
            .iter()
            .any(|arg| arg == &format!("-Dfabric.systemLibraries={}", shim.display())),
        "Knot is told the shim classes are its system libraries"
    );
    // A loader profile keeps its entry point: only the LaunchWrapper route
    // replaces it.
    assert!(launch
        .command
        .args
        .iter()
        .any(|arg| arg == "net.fabricmc.loader.impl.launch.knot.KnotClient"));
}

#[test]
fn a_loader_profile_without_an_applet_entry_gets_no_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write_version(
        root,
        "1.8.9-ornithe-0.20.1",
        serde_json::json!({
            "id": "1.8.9-ornithe-0.20.1",
            "mainClass": "net.fabricmc.loader.impl.launch.knot.KnotClient",
            "mdtLoader": { "id": "ornithe", "version": "0.20.1" },
            "libraries": []
        }),
    );
    let dir = root.join("versions/1.8.9-ornithe-0.20.1");
    write_class_jar(
        &dir.join("1.8.9-ornithe-0.20.1.jar"),
        "net/minecraft/client/main/Main.class",
    );
    let options = Options {
        runtimes: Some(managed_runtime(root, 28)),
        ..Options::default()
    };
    let launch = prepare(
        root,
        "1.8.9-ornithe-0.20.1",
        &Credentials::offline("Steve"),
        &options,
    )
    .unwrap();
    assert!(
        !launch
            .command
            .args
            .iter()
            .any(|arg| arg.starts_with("-javaagent:")),
        "nothing to rename, nothing to attach"
    );
    assert!(!launch
        .command
        .args
        .iter()
        .any(|arg| arg.starts_with("-Dfabric.systemLibraries=")));
}

#[test]
fn a_loader_profile_merges_its_parent_and_wins_the_classpath_order() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());

    let creds = Credentials::offline("Steve");
    let options = Options {
        runtimes: Some(managed_runtime(tmp.path(), 28)),
        ..Options::default()
    };
    // The install rewrote this jar into Fabric's namespace before recording it.
    crate::jar::stamp_mapping_namespace(
        &tmp.path().join("versions/1.8.9+Fabric0.15.11/1.8.9.jar"),
        "intermediary",
    )
    .unwrap();
    let launch = prepare(tmp.path(), "1.8.9+Fabric0.15.11", &creds, &options).unwrap();

    assert!(launch
        .command
        .args
        .iter()
        .any(|arg| arg == "net.fabricmc.loader.impl.launch.knot.KnotClient"));
    assert_eq!(classpath_entries(&launch), 4, "3 libraries + client jar");

    let classpath = launch
        .command
        .args
        .iter()
        .position(|arg| arg == "-cp")
        .map(|index| launch.command.args[index + 1].clone())
        .expect("classpath");
    let entries: Vec<&str> = classpath.split(&[':', ';'][..]).collect();
    assert!(
        entries[0].contains("fabric-loader"),
        "child profile first: {classpath}"
    );
    assert!(entries.last().unwrap().ends_with("1.8.9.jar"));

    // The parent's legacy arguments are used because the child has no game args.
    assert!(launch.command.args.iter().any(|arg| arg == "--username"));
    assert!(launch.command.args.iter().any(|arg| arg == "Steve"));
    // The parent's natives folder is what a thin loader profile points at.
    assert_eq!(
        library_path(&launch),
        Some(
            tmp.path()
                .join("versions/1.8.9+Fabric0.15.11/1.8.9-natives")
                .to_str()
                .unwrap()
        )
    );
    assert!(launch
        .command
        .args
        .iter()
        .any(|arg| arg.starts_with("-Djava.library.path=")));
    assert!(launch.command.args.iter().any(|arg| arg == "-Xmx2048M"));
    // The install rewrote the loader's jar to `intermediary`; declaring that as
    // the game namespace is what makes Fabric skip its own remap pass.
    assert!(
        launch
            .command
            .args
            .iter()
            .any(|arg| arg == "-Dfabric.gameMappingNamespace=intermediary"),
        "{:?}",
        launch.command.args
    );
}

#[test]
fn an_unstamped_loader_jar_keeps_the_loaders_own_remap() {
    // A profile installed before the remap step (or repaired from a raw
    // download) still carries `official` names; claiming `intermediary` there
    // would make the loader skip the remap and hand the game a jar it cannot
    // resolve. The stamp in the jar is what decides, not the profile marker.
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    let creds = Credentials::offline("Steve");
    let options = Options {
        runtimes: Some(managed_runtime(tmp.path(), 28)),
        ..Options::default()
    };
    let launch = prepare(tmp.path(), "1.8.9+Fabric0.15.11", &creds, &options).unwrap();
    assert!(
        !launch
            .command
            .args
            .iter()
            .any(|arg| arg.starts_with("-Dfabric.gameMappingNamespace=")),
        "{:?}",
        launch.command.args
    );
}

#[test]
fn the_forced_gc_policy_replaces_a_profiles_own_collector_flags() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write_version(
        root,
        "26.3",
        serde_json::json!({
            "id": "26.3",
            "type": "release",
            "mainClass": "net.minecraft.client.main.Main",
            "assetIndex": { "id": "34" },
            "javaVersion": { "majorVersion": 21 },
            "arguments": {
                "jvm": [
                    "-Xms2G",
                    "-XX:+UseG1GC",
                    "-XX:G1NewSizePercent=20",
                    "-XX:+UnlockExperimentalVMOptions",
                    "-XX:+AlwaysPreTouch",
                    "-XX:-UseCompactObjectHeaders",
                    "-Djava.library.path=${natives_directory}",
                    "-cp",
                    "${classpath}"
                ],
                "game": ["--username", "${auth_player_name}"]
            },
            "libraries": []
        }),
    );
    std::fs::write(root.join("versions/26.3/26.3.jar"), EMPTY_JAR).unwrap();
    let options = Options {
        runtimes: Some(managed_runtime(root, 28)),
        ..Options::default()
    };
    let launch = prepare(root, "26.3", &Credentials::offline("Steve"), &options).unwrap();
    let args = &launch.command.args;

    assert_eq!(
        args.iter().filter(|arg| *arg == "-XX:+UseZGC").count(),
        1,
        "{args:?}"
    );
    assert!(
        args.iter().any(|arg| arg == "-XX:+ZAdaptiveHeapSizing"),
        "{args:?}"
    );
    for dropped in [
        "-Xms2G",
        "-XX:+UseG1GC",
        "-XX:G1NewSizePercent=20",
        "-XX:+AlwaysPreTouch",
        "-XX:-UseCompactObjectHeaders",
    ] {
        assert!(
            !args.iter().any(|arg| arg == dropped),
            "{dropped} must not survive the forced policy: {args:?}"
        );
    }
    // Everything that is not about the collector is still the profile's business.
    assert!(args
        .iter()
        .any(|arg| arg == "-XX:+UnlockExperimentalVMOptions"));
    assert!(args
        .iter()
        .any(|arg| arg.starts_with("-Djava.library.path=")));

    let main = args
        .iter()
        .position(|arg| arg == "net.minecraft.client.main.Main")
        .expect("main class");
    let zgc = args
        .iter()
        .position(|arg| arg == "-XX:+UseZGC")
        .expect("zgc");
    assert!(zgc < main, "a `-X` after the main class is a game argument");
}

#[test]
fn the_forced_gc_policy_applies_to_versions_that_ask_for_nothing() {
    // 1.8.9 carries no `arguments.jvm` at all; it still has to get the policy,
    // because every version runs on the same runtime now.
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    let options = Options {
        runtimes: Some(managed_runtime(tmp.path(), 28)),
        ..Options::default()
    };
    let launch = prepare(
        tmp.path(),
        "1.8.9",
        &Credentials::offline("Steve"),
        &options,
    )
    .unwrap();

    assert!(launch.command.args.iter().any(|arg| arg == "-XX:+UseZGC"));
    assert!(launch
        .command
        .args
        .iter()
        .any(|arg| arg == "-XX:+ZAdaptiveHeapSizing"));
    assert!(launch.command.args.iter().any(|arg| arg == "-Xmx2048M"));
}

#[test]
fn a_self_contained_loader_profile_needs_no_vanilla_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let id = "1.20.1-fabric-0.15.11";
    // One directory, exactly what the self-contained install writes: the merged
    // profile, the client jar and the natives. No `versions/1.20.1` at all.
    write_version(
        root,
        id,
        serde_json::json!({
            "id": id,
            "type": "release",
            "mainClass": "net.fabricmc.loader.impl.launch.knot.KnotClient",
            "javaVersion": { "majorVersion": 21 },
            "assetIndex": { "id": "17" },
            "mdtLoader": { "id": "fabric", "version": "0.15.11" },
            "arguments": {
                "jvm": [
                    "-Djava.library.path=${natives_directory}",
                    "-cp",
                    "${classpath}"
                ],
                "game": ["--username", "${auth_player_name}"]
            },
            "libraries": [
                { "name": "net.fabricmc:fabric-loader:0.15.11",
                  "downloads": { "artifact": { "path": "net/fabricmc/fabric-loader/0.15.11/fabric-loader-0.15.11.jar" } } },
                { "name": "com.mojang:patchy:1.1",
                  "downloads": { "artifact": { "path": "com/mojang/patchy/1.1/patchy-1.1.jar" } } }
            ]
        }),
    );
    let version_dir = root.join("versions").join(id);
    for library in [
        "net/fabricmc/fabric-loader/0.15.11/fabric-loader-0.15.11.jar",
        "com/mojang/patchy/1.1/patchy-1.1.jar",
    ] {
        let path = root.join("libraries").join(library);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, EMPTY_JAR).unwrap();
    }
    std::fs::write(version_dir.join(format!("{id}.jar")), EMPTY_JAR).unwrap();
    std::fs::create_dir_all(version_dir.join(format!("{id}-natives"))).unwrap();

    let options = Options {
        runtimes: Some(managed_runtime(root, 28)),
        ..Options::default()
    };
    let launch = prepare(root, id, &Credentials::offline("Steve"), &options).unwrap();

    assert!(
        !root.join("versions/1.20.1").exists(),
        "nothing must have to exist beside the loader directory"
    );
    assert!(
        launch.command.exe.ends_with("28.0.1+1/bin/java"),
        "every profile runs on 28: {:?}",
        launch.command.exe
    );
    assert!(launch
        .command
        .args
        .iter()
        .any(|arg| arg == "net.fabricmc.loader.impl.launch.knot.KnotClient"));
    assert_eq!(classpath_entries(&launch), 3, "2 libraries + client jar");

    let args = &launch.command.args;
    let classpath = args
        .iter()
        .position(|arg| arg == "-cp")
        .map(|index| args[index + 1].clone())
        .expect("classpath");
    let entries: Vec<&str> = classpath.split(&[':', ';'][..]).collect();
    assert!(entries[0].contains("fabric-loader"), "{classpath}");
    assert!(entries.last().unwrap().ends_with(&format!("{id}.jar")));
    // The profile's own natives folder, not a parent's.
    assert_eq!(
        library_path(&launch),
        Some(version_dir.join(format!("{id}-natives")).to_str().unwrap())
    );
    // A loader profile never gets the LaunchWrapper shim.
    assert!(!args.iter().any(|arg| arg.starts_with("-javaagent:")));
    assert!(args.iter().any(|arg| arg == "--username"));
}

#[test]
fn a_modern_profile_gets_the_classpath_from_its_own_jvm_arguments() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    // Every 1.13+ profile ends its jvm arguments with `-cp ${classpath}`. The
    // launcher must not append a second one.
    write_version(
        root,
        "1.20.1",
        serde_json::json!({
            "id": "1.20.1",
            "type": "release",
            "mainClass": "net.minecraft.client.main.Main",
            "javaVersion": { "majorVersion": 17 },
            "arguments": {
                "jvm": [
                    "-Djava.library.path=${natives_directory}",
                    "-cp",
                    "${classpath}"
                ],
                "game": ["--username", "${auth_player_name}"]
            },
            "libraries": [
                { "name": "com.example:x:1.0", "downloads": { "artifact": { "path": "com/example/x/1.0/x-1.0.jar" } } }
            ]
        }),
    );
    let library = root.join("libraries/com/example/x/1.0/x-1.0.jar");
    std::fs::create_dir_all(library.parent().unwrap()).unwrap();
    std::fs::write(&library, EMPTY_JAR).unwrap();
    std::fs::write(root.join("versions/1.20.1/1.20.1.jar"), EMPTY_JAR).unwrap();

    let options = Options {
        runtimes: Some(managed_runtime(root, 28)),
        ..Options::default()
    };
    let launch = prepare(root, "1.20.1", &Credentials::offline("Steve"), &options).unwrap();
    assert_eq!(
        launch
            .command
            .args
            .iter()
            .filter(|arg| *arg == "-cp")
            .count(),
        1,
        "one classpath flag, not two: {:?}",
        launch.command.args
    );
}

#[test]
fn a_profile_whose_id_disagrees_with_its_directory_still_uses_the_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    // A hand-written instance: the folder is `my-instance`, the profile calls
    // itself `1.20.1` and still inherits from nothing.
    write_version(
        root,
        "my-instance",
        serde_json::json!({
            "id": "1.20.1",
            "type": "release",
            "mainClass": "net.minecraft.client.main.Main",
            "arguments": { "game": ["--username", "${auth_player_name}"] },
            "libraries": []
        }),
    );
    std::fs::write(root.join("versions/my-instance/my-instance.jar"), EMPTY_JAR).unwrap();

    let options = Options {
        runtimes: Some(managed_runtime(root, 28)),
        ..Options::default()
    };
    let launch = prepare(
        root,
        "my-instance",
        &Credentials::offline("Steve"),
        &options,
    )
    .unwrap();
    assert_eq!(launch.command.cwd, root.join("versions/my-instance"));
    assert!(
        launch
            .command
            .args
            .windows(2)
            .any(|pair| pair == ["--username", "Steve"]),
        "game arguments are substituted from the profile: {:?}",
        launch.command.args
    );
}

#[test]
fn placeholders_receive_the_session_values() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    let mut creds = Credentials::offline("Steve");
    creds.access_token = "tok".into();
    creds.uuid = "uuid-1".into();
    let options = Options {
        runtimes: Some(managed_runtime(tmp.path(), 28)),
        ..Options::default()
    };
    let launch = prepare(tmp.path(), "1.8.9", &creds, &options).unwrap();
    let joined = launch.command.args.join(" ");
    assert!(joined.contains("--accessToken tok"), "{joined}");
    assert!(joined.contains("--uuid uuid-1"), "{joined}");
    assert!(joined.contains("--assetIndex 1.8"), "{joined}");
    assert!(
        !joined.contains("${"),
        "unsubstituted placeholder: {joined}"
    );
}

#[test]
fn a_missing_library_is_reported_instead_of_launching_half_a_classpath() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    std::fs::remove_file(
        tmp.path()
            .join("libraries/com/mojang/patchy/1.1/patchy-1.1.jar"),
    )
    .unwrap();

    let options = Options {
        runtimes: Some(managed_runtime(tmp.path(), 28)),
        ..Options::default()
    };
    let error = prepare(
        tmp.path(),
        "1.8.9",
        &Credentials::offline("Steve"),
        &options,
    )
    .expect_err("must refuse");
    assert!(error.to_string().contains("依赖文件缺失"), "{error}");
}

#[test]
fn a_missing_client_jar_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    std::fs::remove_file(tmp.path().join("versions/1.8.9/1.8.9.jar")).unwrap();
    let options = Options {
        runtimes: Some(managed_runtime(tmp.path(), 28)),
        ..Options::default()
    };
    let error = prepare(
        tmp.path(),
        "1.8.9",
        &Credentials::offline("Steve"),
        &options,
    )
    .expect_err("must refuse");
    assert!(error.to_string().contains("客户端 jar"), "{error}");
}

#[test]
fn find_java_only_considers_the_managed_java_28() {
    let tmp = tempfile::tempdir().unwrap();
    let runtimes = tmp.path().join("依赖").join("java");

    // Nothing installed: the error says what to do, not "install Java on PATH".
    let error = super::java::find_java(&runtimes).unwrap_err();
    assert!(error.to_string().contains("依赖页"), "{error}");
    assert!(error.to_string().contains("Java 28"), "{error}");
    assert!(!error.to_string().contains("JAVA_HOME"), "{error}");

    // Other majors on disk are not a substitute.
    managed_runtime(tmp.path(), 8);
    managed_runtime(tmp.path(), 21);
    let error = super::java::find_java(&runtimes).unwrap_err();
    assert!(error.to_string().contains("Java 28"), "{error}");

    managed_runtime(tmp.path(), 28);
    assert_eq!(super::java::find_java(&runtimes).unwrap().1, 28);
}

#[test]
fn a_vanilla_profile_below_28_still_asks_for_28() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    let options = Options {
        runtimes: Some(managed_runtime(tmp.path(), 21)),
        ..Options::default()
    };
    // A 21 runtime is not Java 28, so it is not used.
    let error = prepare(
        tmp.path(),
        "1.8.9",
        &Credentials::offline("Steve"),
        &options,
    )
    .expect_err("a 21 runtime is not Java 28");
    assert!(error.to_string().contains("Java 28"), "{error}");
    assert!(error.to_string().contains("依赖页"), "{error}");
}

#[test]
fn account_files_give_up_a_session_or_an_explanation() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("Steve.json");
    std::fs::write(
        &path,
        serde_json::json!({
            "format": 1,
            "application": "Minecraft Launcher",
            "app_id": "id",
            "player": { "name": "Steve", "uuid": "11111111-1111-1111-1111-111111111111" },
            "session": { "minecraft_token": { "access_token": "tok", "xuid": "42" } }
        })
        .to_string(),
    )
    .unwrap();
    let creds = Credentials::from_account_file(&path).unwrap();
    assert_eq!(creds.user_type, "msa");
    assert_eq!(creds.access_token, "tok");
    assert_eq!(creds.xuid.as_deref(), Some("42"));
    assert_eq!(creds.username, "Steve");

    // A file without a Minecraft token must say so, not fall back silently.
    std::fs::write(&path, r#"{"player":{"name":"Steve"}}"#).unwrap();
    let error = Credentials::from_account_file(&path).unwrap_err();
    assert!(error.to_string().contains("重新登录"), "{error}");
}

#[test]
fn an_expired_saved_token_is_not_offered_as_a_launch_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("Steve.json");
    let write = |minecraft_token: serde_json::Value| {
        std::fs::write(
            &path,
            serde_json::json!({
                "player": { "name": "Steve", "uuid": "uuid" },
                "session": { "minecraft_token": minecraft_token }
            })
            .to_string(),
        )
        .unwrap();
    };

    write(serde_json::json!({ "access_token": "fresh", "expire_time_ms": i64::MAX }));
    let creds = Credentials::from_account_file_if_fresh(&path).unwrap();
    assert_eq!(creds.access_token, "fresh");

    write(serde_json::json!({ "access_token": "expired", "expire_time_ms": 0 }));
    let error = Credentials::from_account_file_if_fresh(&path).unwrap_err();
    assert!(error.to_string().contains("已过期"), "{error}");

    // A file from before the field existed cannot prove it is still fresh.
    write(serde_json::json!({ "access_token": "unproven" }));
    let error = Credentials::from_account_file_if_fresh(&path).unwrap_err();
    assert!(error.to_string().contains("已过期"), "{error}");
}

#[test]
fn a_chain_that_loops_is_an_error_not_a_stack_of_duplicates() {
    let tmp = tempfile::tempdir().unwrap();
    write_version(
        tmp.path(),
        "a",
        serde_json::json!({"id": "a", "inheritsFrom": "b", "mainClass": "A"}),
    );
    write_version(
        tmp.path(),
        "b",
        serde_json::json!({"id": "b", "inheritsFrom": "a", "mainClass": "B"}),
    );
    let error = load_chain(tmp.path(), "a").unwrap_err();
    assert!(error.to_string().contains("有环"), "{error}");
}

#[test]
fn a_chain_deeper_than_the_limit_says_so_instead_of_launching_half_of_it() {
    let tmp = tempfile::tempdir().unwrap();
    for index in 0..=MAX_CHAIN_DEPTH {
        let id = format!("v{index}");
        let parent = (index < MAX_CHAIN_DEPTH).then(|| format!("v{}", index + 1));
        let mut body = serde_json::json!({"id": id, "mainClass": "Main"});
        if let Some(parent) = parent {
            body["inheritsFrom"] = serde_json::Value::String(parent);
        }
        write_version(tmp.path(), &id, body);
    }
    let error = load_chain(tmp.path(), "v0").unwrap_err();
    assert!(error.to_string().contains("超过"), "{error}");
}

#[test]
fn custom_resolution_is_announced_to_the_game() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    let options = Options {
        runtimes: Some(managed_runtime(tmp.path(), 28)),
        width: 1280,
        height: 720,
        ..Options::default()
    };
    let launch = prepare(
        tmp.path(),
        "1.8.9",
        &Credentials::offline("Steve"),
        &options,
    )
    .unwrap();
    let joined = launch.command.args.join(" ");
    assert!(joined.contains("1280"), "{joined}");
    assert!(joined.contains("720"), "{joined}");
}

#[test]
fn a_grouped_argument_value_is_flattened_into_separate_argv_entries() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    // 26.x writes the resolution as one grouped entry. Each element is still a
    // separate argv entry; joining them makes the game ignore the whole group.
    write_version(
        tmp.path(),
        "26.3",
        serde_json::json!({
            "id": "26.3",
            "inheritsFrom": "1.8.9",
            "mainClass": "net.minecraft.client.main.Main",
            "arguments": {
                "game": [{
                    "value": ["--width", "${resolution_width}", "--height", "${resolution_height}"]
                }]
            }
        }),
    );
    let options = Options {
        runtimes: Some(managed_runtime(tmp.path(), 28)),
        width: 1280,
        height: 720,
        ..Options::default()
    };
    let launch = prepare(tmp.path(), "26.3", &Credentials::offline("Steve"), &options).unwrap();
    let args = &launch.command.args;
    assert!(
        !args.iter().any(|arg| arg.contains("--width 1280")),
        "no joined entry: {args:?}"
    );
    assert_eq!(
        args.iter().filter(|arg| *arg == "--width").count(),
        1,
        "the profile's own resolution is used: {args:?}"
    );
    let index = args.iter().position(|arg| arg == "--width").unwrap();
    assert_eq!(args[index + 1], "1280");
    assert_eq!(args[index + 2], "--height");
    assert_eq!(args[index + 3], "720");
}

#[test]
fn a_loader_profile_can_borrow_the_parents_jar_and_natives() {
    let tmp = tempfile::tempdir().unwrap();
    let versions = tmp.path().join("versions");
    let parent = versions.join("1.12.2");
    std::fs::create_dir_all(parent.join("1.12.2-natives")).unwrap();
    std::fs::write(parent.join("1.12.2.jar"), EMPTY_JAR).unwrap();
    // A legacy Forge install keeps its own directory and inherits 1.12.2.
    let child = versions.join("1.12.2+Forge14.23.0.2486");
    std::fs::create_dir_all(&child).unwrap();
    let parents = ["1.12.2".to_string()];

    assert_eq!(
        client_jar(&child, "1.12.2+Forge14.23.0.2486", &parents),
        Some(parent.join("1.12.2.jar"))
    );
    assert_eq!(
        find_natives(&child, "1.12.2+Forge14.23.0.2486", &parents),
        Some(parent.join("1.12.2-natives"))
    );
}

#[cfg(unix)]
#[test]
fn a_lwjgl_32_natives_path_is_mirrored_when_the_data_directory_is_not_ascii() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("游戏");
    write_version(
        &root,
        "1.16.5",
        serde_json::json!({
            "id": "1.16.5",
            "type": "release",
            "mainClass": "net.minecraft.client.main.Main",
            "assetIndex": { "id": "1.16" },
            "javaVersion": { "majorVersion": 8 },
            "arguments": { "jvm": ["-Djava.library.path=${natives_directory}"], "game": [] },
            "libraries": [
                { "name": "org.lwjgl:lwjgl:3.2.2", "downloads": { "artifact": { "path": "org/lwjgl/lwjgl/3.2.2/lwjgl-3.2.2.jar" } } }
            ]
        }),
    );
    std::fs::write(root.join("versions/1.16.5/1.16.5.jar"), EMPTY_JAR).unwrap();
    let natives = root.join("versions/1.16.5/1.16.5-natives");
    std::fs::create_dir_all(&natives).unwrap();
    let library = root.join("libraries/org/lwjgl/lwjgl/3.2.2/lwjgl-3.2.2.jar");
    std::fs::create_dir_all(library.parent().unwrap()).unwrap();
    std::fs::write(&library, EMPTY_JAR).unwrap();

    let options = Options {
        runtimes: Some(managed_runtime(&root, 28)),
        ..Options::default()
    };
    let launch = prepare(&root, "1.16.5", &Credentials::offline("Steve"), &options).unwrap();
    let flag = launch
        .command
        .args
        .iter()
        .find(|arg| arg.starts_with("-Djava.library.path="))
        .expect("a library path");
    let path = Path::new(flag.trim_start_matches("-Djava.library.path="));
    assert!(path.as_os_str().is_ascii(), "mirror is not ASCII: {path:?}");
    assert_eq!(
        std::fs::canonicalize(path).unwrap(),
        std::fs::canonicalize(&natives).unwrap()
    );
}

#[test]
fn only_lwjgl_31_and_32_need_the_ascii_natives_mirror() {
    let path = |version: &str| {
        vec![PathBuf::from(format!(
            "libraries/org/lwjgl/lwjgl/{version}/lwjgl-{version}.jar"
        ))]
    };
    assert!(lwjgl_needs_ascii_natives(&path("3.1.6")));
    assert!(lwjgl_needs_ascii_natives(&path("3.2.2")));
    assert!(!lwjgl_needs_ascii_natives(&path("2.9.4")));
    assert!(!lwjgl_needs_ascii_natives(&path("3.3.3")));
    assert!(!lwjgl_needs_ascii_natives(&path("3.4.3")));
}

#[cfg(unix)]
#[test]
fn a_non_ascii_natives_path_gets_an_ascii_symlink() {
    let tmp = tempfile::tempdir().unwrap();
    let natives = tmp.path().join("游戏").join("1.16.5-natives");
    std::fs::create_dir_all(&natives).unwrap();
    std::fs::write(natives.join("libglfw.so"), b"x").unwrap();

    let mirror = ascii_natives_mirror(&natives).expect("a mirror");
    assert!(mirror.as_os_str().is_ascii(), "{mirror:?}");
    assert_eq!(std::fs::read_link(&mirror).unwrap(), natives);
    assert_eq!(
        std::fs::read(mirror.join("libglfw.so")).unwrap(),
        b"x".to_vec()
    );
    // An ASCII natives path is left alone.
    assert!(ascii_natives_mirror(tmp.path()).is_none());
}

/// Add the marker Celeritas writes into a patched client jar. Kept in the test
/// instead of the fixture so unpatched-order tests still exercise the old path.
fn mark_patched_client(path: &Path) {
    use std::io::{Read, Write};
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let tmp = path.with_extension("patched");
    let mut out = zip::ZipWriter::new(std::fs::File::create(&tmp).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).unwrap();
        let name = entry.name().unwrap().to_string();
        out.start_file(&name, options).unwrap();
        if name.eq_ignore_ascii_case("META-INF/MANIFEST.MF") {
            let mut manifest = String::new();
            entry.read_to_string(&mut manifest).unwrap();
            out.write_all(manifest.as_bytes()).unwrap();
            out.write_all(b"Aotium-Client-Patch: celeritas-lwjgl3\n")
                .unwrap();
        } else {
            std::io::copy(&mut entry, &mut out).unwrap();
        }
    }
    out.finish().unwrap();
    drop(archive);
    std::fs::rename(tmp, path).unwrap();
}

/// A profile carrying the generic `mdtLwjgl3` marker: the LWJGL 3 jars in
/// `libraries/`, no LWJGL 2 group at all, and a real client zip.
fn lwjgl3_install(root: &Path) {
    write_version(
        root,
        "1.8.9",
        serde_json::json!({
            "id": "1.8.9",
            "type": "release",
            "mainClass": "net.minecraft.client.main.Main",
            "minecraftArguments": "--username ${auth_player_name} --gameDir ${game_directory}",
            "mdtLwjgl3": "3.4.3",
            "libraries": [
                { "name": "org.lwjgl:lwjgl:3.4.3",
                  "downloads": { "artifact": { "path": "org/lwjgl/lwjgl/3.4.3/lwjgl-3.4.3.jar" } } },
                { "name": "com.mojang:patchy:1.1",
                  "downloads": { "artifact": { "path": "com/mojang/patchy/1.1/patchy-1.1.jar" } } }
            ]
        }),
    );
    // The client jar has to be a real zip: prepare normalizes it.
    {
        use std::io::Write;
        let file = std::fs::File::create(root.join("versions/1.8.9/1.8.9.jar")).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file(
            "META-INF/MANIFEST.MF",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"Manifest-Version: 1.0\nSealed: true\n")
            .unwrap();
        zip.start_file(
            "META-INF/MOJANGCS.SF",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"Signature-Version: 1.0\n").unwrap();
        zip.finish().unwrap();
    }
    for path in [
        "org/lwjgl/lwjgl/3.4.3/lwjgl-3.4.3.jar",
        "com/mojang/patchy/1.1/patchy-1.1.jar",
    ] {
        let jar = root.join("libraries").join(path);
        std::fs::create_dir_all(jar.parent().unwrap()).unwrap();
        std::fs::write(jar, EMPTY_JAR).unwrap();
    }
    managed_runtime(root, 28);
}

#[test]
fn a_patched_client_jar_goes_before_the_libraries() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    lwjgl3_install(root);
    mark_patched_client(&root.join("versions/1.8.9/1.8.9.jar"));

    let options = Options {
        runtimes: Some(root.join("依赖").join("java")),
        ..Options::default()
    };
    let launch = prepare(root, "1.8.9", &Credentials::offline("Steve"), &options).unwrap();
    let classpath = launch
        .command
        .args
        .iter()
        .position(|arg| arg == "-cp")
        .map(|index| launch.command.args[index + 1].clone())
        .expect("classpath");
    let entries: Vec<&str> = classpath.split(&[':', ';'][..]).collect();
    assert!(
        entries[0].ends_with("1.8.9.jar"),
        "the patched client must win over rewritten library classes: {classpath}"
    );
    assert!(
        entries[1..]
            .iter()
            .all(|entry| !entry.ends_with("1.8.9.jar")),
        "{classpath}"
    );
}

#[test]
fn a_version_installed_on_lwjgl3_launches_without_an_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    lwjgl3_install(root);

    let options = Options {
        runtimes: Some(root.join("依赖").join("java")),
        ..Options::default()
    };
    let launch = prepare(root, "1.8.9", &Credentials::offline("Steve"), &options).unwrap();
    let args = &launch.command.args;
    assert_eq!(launch.lwjgl3.as_deref(), Some("3.4.3"));

    // The shim and the call-site rewrites live in the patched client jar, so
    // this launch path must not create or pass an agent.
    assert!(!root.join("versions/1.8.9/1.8.9.lwjgl3-agent.jar").exists());
    assert!(
        !args.iter().any(|arg| arg.starts_with("-javaagent:")),
        "{args:?}"
    );
    assert!(args
        .iter()
        .any(|arg| arg == "--enable-native-access=ALL-UNNAMED"));
    // LWJGL 3 extracts its own natives, so no library path is set.
    assert!(
        !args
            .iter()
            .any(|arg| arg.starts_with("-Djava.library.path=")),
        "{args:?}"
    );
    // The install normalizes the client jar, so no derived copy is needed.
    assert!(
        args.iter().any(|arg| arg.ends_with("1.8.9.jar")),
        "{args:?}"
    );
    // A signed jar would make the JVM refuse rewritten classes, so prepare
    // strips the signature blocks and the Sealed attribute.
    let mut client =
        zip::ZipArchive::new(std::fs::File::open(root.join("versions/1.8.9/1.8.9.jar")).unwrap())
            .unwrap();
    let names: Vec<String> = (0..client.len())
        .map(|index| client.by_index(index).unwrap().name().unwrap().to_string())
        .collect();
    assert!(
        !names.iter().any(|name| name.ends_with(".SF")),
        "signature blocks are gone: {names:?}"
    );
    let mut manifest = String::new();
    use std::io::Read;
    client
        .by_name("META-INF/MANIFEST.MF")
        .unwrap()
        .read_to_string(&mut manifest)
        .unwrap();
    assert!(!manifest.to_ascii_lowercase().contains("sealed:"));
}

#[test]
fn a_trained_lwjgl3_version_replays_its_cache_from_the_unsigned_jar() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    lwjgl3_install(root);
    let version_dir = root.join("versions/1.8.9");
    std::fs::write(version_dir.join("1.8.9.aot"), b"cache").unwrap();
    std::fs::copy(
        version_dir.join("1.8.9.jar"),
        version_dir.join("1.8.9.unsigned.jar"),
    )
    .unwrap();
    std::fs::write(version_dir.join("1.8.9.aot-agent.jar"), b"agent").unwrap();
    let jar_size = std::fs::metadata(version_dir.join("1.8.9.unsigned.jar"))
        .unwrap()
        .len();
    std::fs::write(
        version_dir.join("1.8.9.aot.json"),
        format!(r#"{{"java_major":28,"java_version":"28.0.1+1","unsigned_jar":"1.8.9.unsigned.jar","agent":"1.8.9.aot-agent.jar","unsigned_jar_size":{jar_size}}}"#),
    )
    .unwrap();

    let options = Options {
        runtimes: Some(root.join("依赖").join("java")),
        ..Options::default()
    };
    let launch = prepare(root, "1.8.9", &Credentials::offline("Steve"), &options).unwrap();
    let args = &launch.command.args;
    assert_eq!(launch.lwjgl3.as_deref(), Some("3.4.3"));
    assert!(
        args.iter().any(|arg| arg == "-XX:AOTCache=1.8.9.aot"),
        "{args:?}"
    );
    assert!(
        args.iter().any(|arg| arg.ends_with("1.8.9.aot-agent.jar")),
        "{args:?}"
    );
    // The cache names this jar, so the class path has to use it instead of the
    // launcher's own `<id>.lwjgl3.jar` copy.
    assert!(
        args.iter().any(|arg| arg.ends_with("1.8.9.unsigned.jar")),
        "{args:?}"
    );
    assert!(
        !args.iter().any(|arg| arg.ends_with("1.8.9.lwjgl3.jar")),
        "{args:?}"
    );
    // LWJGL 3 still needs native access even with a cache, but it must not
    // inject the old launcher agent: the patched client jar has the shim.
    assert!(
        !args
            .iter()
            .any(|arg| arg.ends_with("1.8.9.lwjgl3-agent.jar")),
        "{args:?}"
    );
    assert!(args
        .iter()
        .any(|arg| arg == "--enable-native-access=ALL-UNNAMED"));
}

#[test]
fn a_version_without_the_marker_keeps_lwjgl2() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fixture(root);
    let runtimes = managed_runtime(root, 28);
    let options = Options {
        runtimes: Some(runtimes),
        ..Options::default()
    };
    let launch = prepare(root, "1.8.9", &Credentials::offline("Steve"), &options).unwrap();
    assert!(launch.lwjgl3.is_none());
    assert!(
        !launch
            .command
            .args
            .iter()
            .any(|arg| arg == "--enable-native-access=ALL-UNNAMED"),
        "{:?}",
        launch.command.args
    );
}

/// Closing the launcher must leave a running game alone, not just "survive by
/// luck because nobody signalled the group". The JVM is its own session.
#[cfg(unix)]
#[test]
fn a_spawned_game_is_detached_from_the_launchers_session() {
    let mut command = std::process::Command::new("sleep");
    command.arg("30");
    detach(&mut command);
    let mut child = command.spawn().unwrap();

    let sid = unsafe { libc::getsid(child.id() as i32) };
    assert_eq!(
        sid,
        child.id() as i32,
        "child session {sid} must be its own, not the launcher's"
    );
    assert_ne!(
        unsafe { libc::getpgrp() },
        child.id() as i32,
        "child must not share the launcher's process group"
    );

    let _ = child.kill();
    let _ = child.wait();
}

/// Every jar this launcher owns is normalized, and `mods/` is not an exception.
///
/// The loader reads mods itself rather than off the class path, so a signed mod
/// jar is not rewritten by any transformer — but "unsigned and unsealed" is a
/// rule about what the launcher leaves on disk, not about what happens to break
/// first. It also repairs an instance installed before the rule covered mods.
#[test]
fn jars_in_the_instance_mods_directory_are_normalized_too() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fixture(root);
    let mods = root.join("versions/1.8.9/mods");
    std::fs::create_dir_all(&mods).unwrap();
    let signed = mods.join("some-mod-1.0.jar");
    write_signed_jar(&signed);
    let untouched = mods.join("readme.txt");
    std::fs::write(&untouched, b"not a jar").unwrap();

    let options = Options {
        runtimes: Some(managed_runtime(root, 28)),
        ..Options::default()
    };
    prepare(root, "1.8.9", &Credentials::offline("Steve"), &options).unwrap();

    let names = entry_names(&signed);
    assert!(
        !names
            .iter()
            .any(|name| name.starts_with("META-INF/MOJANGCS")),
        "signature entries survived: {names:?}"
    );
    assert!(!manifest_of(&signed).contains("Sealed"), "still sealed");
    assert_eq!(std::fs::read(&untouched).unwrap(), b"not a jar");
}
