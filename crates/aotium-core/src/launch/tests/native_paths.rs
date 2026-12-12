use super::*;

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
    let args = &launch.args;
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
        .args
        .iter()
        .position(|arg| arg == "-cp")
        .map(|index| launch.args[index + 1].clone())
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
            .args
            .iter()
            .any(|arg| arg == &format!("-javaagent:{}", shim.display())),
        "the applet rename agent is attached: {:?}",
        launch.args
    );
    assert!(
        launch
            .args
            .iter()
            .any(|arg| arg == &format!("-Dfabric.systemLibraries={}", shim.display())),
        "Knot is told the shim classes are its system libraries"
    );
    // A loader profile keeps its entry point: only the LaunchWrapper route
    // replaces it.
    assert!(launch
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
        !launch.args.iter().any(|arg| arg.starts_with("-javaagent:")),
        "nothing to rename, nothing to attach"
    );
    assert!(!launch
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
        .args
        .iter()
        .any(|arg| arg == "net.fabricmc.loader.impl.launch.knot.KnotClient"));
    assert_eq!(classpath_entries(&launch), 4, "3 libraries + client jar");

    let classpath = launch
        .args
        .iter()
        .position(|arg| arg == "-cp")
        .map(|index| launch.args[index + 1].clone())
        .expect("classpath");
    let entries: Vec<&str> = classpath.split(&[':', ';'][..]).collect();
    assert!(
        entries[0].contains("fabric-loader"),
        "child profile first: {classpath}"
    );
    assert!(entries.last().unwrap().ends_with("1.8.9.jar"));

    // The parent's legacy arguments are used because the child has no game args.
    assert!(launch.args.iter().any(|arg| arg == "--username"));
    assert!(launch.args.iter().any(|arg| arg == "Steve"));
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
        .args
        .iter()
        .any(|arg| arg.starts_with("-Djava.library.path=")));
    assert!(launch.args.iter().any(|arg| arg == "-Xmx2048M"));
    // The install rewrote the loader's jar to `intermediary`; declaring that as
    // the game namespace is what makes Fabric skip its own remap pass.
    assert!(
        launch
            .args
            .iter()
            .any(|arg| arg == "-Dfabric.gameMappingNamespace=intermediary"),
        "{:?}",
        launch.args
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
            .args
            .iter()
            .any(|arg| arg.starts_with("-Dfabric.gameMappingNamespace=")),
        "{:?}",
        launch.args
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
    let args = &launch.args;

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

    assert!(launch.args.iter().any(|arg| arg == "-XX:+UseZGC"));
    assert!(launch
        .args
        .iter()
        .any(|arg| arg == "-XX:+ZAdaptiveHeapSizing"));
    assert!(launch.args.iter().any(|arg| arg == "-Xmx2048M"));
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
        launch.exe.ends_with("28.0.1+1/bin/java"),
        "every profile runs on 28: {:?}",
        launch.exe
    );
    assert!(launch
        .args
        .iter()
        .any(|arg| arg == "net.fabricmc.loader.impl.launch.knot.KnotClient"));
    assert_eq!(classpath_entries(&launch), 3, "2 libraries + client jar");

    let args = &launch.args;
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
