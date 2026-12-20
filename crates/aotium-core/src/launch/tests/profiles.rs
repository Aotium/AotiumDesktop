use super::*;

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
        launch.args.iter().filter(|arg| *arg == "-cp").count(),
        1,
        "one classpath flag, not two: {:?}",
        launch.args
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
    assert_eq!(launch.cwd, root.join("versions/my-instance"));
    assert!(
        launch
            .args
            .windows(2)
            .any(|pair| pair == ["--username", "Steve"]),
        "game arguments are substituted from the profile: {:?}",
        launch.args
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
    let joined = launch.args.join(" ");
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
    let runtimes = tmp.path().join("dependencies").join("java");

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
    assert_eq!(
        super::java::find_java(&runtimes).unwrap(),
        crate::java::install_dir(&runtimes, "28.0.1+1")
            .join("bin")
            .join("java")
    );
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
    let joined = launch.args.join(" ");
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
    let args = &launch.args;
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

#[test]
fn a_renamed_instance_finds_the_natives_it_was_installed_under() {
    let tmp = tempfile::tempdir().unwrap();
    let versions = tmp.path().join("versions");
    // `原版1.12.2` was installed as 1.12.2 and renamed afterwards, so the
    // natives directory kept its download id.
    let dir = versions.join("原版1.12.2");
    std::fs::create_dir_all(dir.join("1.12.2-natives")).unwrap();
    std::fs::create_dir_all(dir.join("logs")).unwrap();

    assert_eq!(
        find_natives(&dir, "原版1.12.2", &[]),
        Some(dir.join("1.12.2-natives"))
    );
}

#[cfg(unix)]
#[test]
fn a_lwjgl_32_natives_path_is_mirrored_when_the_data_directory_is_not_ascii() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("中文数据");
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
    let natives = tmp.path().join("中文数据").join("1.16.5-natives");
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

#[test]
fn a_vanilla_launch_does_not_enable_native_access() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fixture(root);
    let runtimes = managed_runtime(root, 28);
    let options = Options {
        runtimes: Some(runtimes),
        ..Options::default()
    };
    let launch = prepare(root, "1.8.9", &Credentials::offline("Steve"), &options).unwrap();
    assert!(
        !launch
            .args
            .iter()
            .any(|arg| arg == "--enable-native-access=ALL-UNNAMED"),
        "{:?}",
        launch.args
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
