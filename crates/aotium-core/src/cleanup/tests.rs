use super::*;

/// A version JSON with the minimum `merge_chain` accepts.
fn profile(libraries: &str, asset_index: Option<&str>) -> String {
    let index = asset_index.map_or_else(String::new, |id| {
        format!(r#","assetIndex":{{"id":"{id}"}},"assets":"{id}""#)
    });
    format!(
        r#"{{"id":"x","mainClass":"net.minecraft.client.main.Main","javaVersion":{{"majorVersion":17}}{index},"libraries":[{libraries}]}}"#
    )
}

fn library(name: &str, path: Option<&str>, classifiers: &[(&str, &str)]) -> String {
    let mut members: Vec<String> = Vec::new();
    if let Some(path) = path {
        members.push(format!(r#""artifact":{{"path":"{path}"}}"#));
    }
    if !classifiers.is_empty() {
        let entries: Vec<String> = classifiers
            .iter()
            .map(|(key, path)| format!(r#""{key}":{{"path":"{path}"}}"#))
            .collect();
        members.push(format!(r#""classifiers":{{{}}}"#, entries.join(",")));
    }
    format!(
        r#"{{"name":"{name}","downloads":{{{}}}}}"#,
        members.join(",")
    )
}

/// Write `<root>/versions/<id>/<id>.json`.
fn install(root: &Path, id: &str, body: &str) {
    let dir = root.join("versions").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{id}.json")), body).unwrap();
}

/// Create a file (and its parents) with `size` bytes.
fn touch(path: &Path, size: usize) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, vec![b'x'; size]).unwrap();
}

const HASH: &str = "aa10000000000000000000000000000000000000";
const OTHER: &str = "bb20000000000000000000000000000000000000";

/// An index naming `hashes`, written to `<root>/assets/indexes/<id>.json`.
fn write_index(root: &Path, id: &str, hashes: &[&str]) -> PathBuf {
    let path = root.join("assets/indexes").join(format!("{id}.json"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let objects: Vec<String> = hashes
        .iter()
        .map(|hash| format!(r#""{hash}.txt":{{"hash":"{hash}","size":10}}"#))
        .collect();
    std::fs::write(&path, format!(r#"{{"objects":{{{}}}}}"#, objects.join(","))).unwrap();
    path
}

/// An asset object in the launcher-facing store.
fn object(root: &Path, hash: &str) -> PathBuf {
    root.join("assets/objects").join(&hash[..2]).join(hash)
}

#[test]
fn the_background_sweep_reports_the_work_it_did() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    install(root, "1.20.1", &profile("", None));
    let stale = root.join("libraries/com/example/own/1.0/own-1.0.jar");
    touch(&stale, 11);

    let receiver = spawn(root.to_path_buf(), None, vec!["1.20.1".to_string()]);
    let sweep = receiver
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the worker reports instead of hanging");
    assert!(!stale.exists(), "the worker deleted the stale jar");
    assert_eq!(sweep.files, 1);
    assert_eq!(sweep.bytes, 11);
}

#[test]
fn a_stale_snapshot_still_keeps_versions_that_landed_meanwhile() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let kept = "com/example/shared/1.0/shared-1.0.jar";
    install(
        root,
        "1.20.1",
        &profile(&library("com.example:shared:1.0", Some(kept), &[]), None),
    );
    touch(&root.join("libraries").join(kept), 10);

    // The caller's snapshot predates this version; the sweep must re-read
    // the directory under its exclusive lock instead of deleting its jar.
    let sweep = sweep(root, None, &[]);
    assert!(root.join("libraries").join(kept).is_file());
    assert_eq!(sweep.files, 0);
}

#[test]
fn keeps_what_a_remaining_version_references() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let kept = "com/example/shared/1.0/shared-1.0.jar";
    let shared = format!("libraries/{kept}");
    let orphan = "libraries/com/example/orphan/1.0/orphan-1.0.jar";

    install(
        root,
        "1.20.1",
        &profile(&library("com.example:shared:1.0", Some(kept), &[]), None),
    );
    install(
        root,
        "1.8.9",
        &profile(&library("com.example:shared:1.0", Some(kept), &[]), None),
    );
    touch(&root.join(&shared), 10);
    touch(&root.join(orphan), 10);

    // "1.8.9" is gone; only "1.20.1" remains.
    let sweep = sweep(root, None, &["1.20.1".to_string()]);

    assert!(root.join(&shared).is_file(), "a referenced jar was deleted");
    assert!(!root.join(orphan).exists(), "an orphan jar survived");
    assert_eq!(sweep.files, 1);
    assert_eq!(sweep.bytes, 10);
    assert!(sweep.skipped.is_none());
    assert!(
        sweep.note().contains("清理库/资源/缓存 1 个文件"),
        "{}",
        sweep.note()
    );
}

#[test]
fn keeps_classifier_jars_and_maven_derived_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let natives = "org/lwjgl/lwjgl/2.9.4/lwjgl-2.9.4-natives-linux.jar";
    let derived = "com/mojang/patchy/1.1/patchy-1.1.jar";

    install(
        root,
        "1.8.9",
        &profile(
            &format!(
                "{},{}",
                library("org.lwjgl:lwjgl:2.9.4", None, &[("natives-linux", natives)]),
                library("com.mojang:patchy:1.1", None, &[])
            ),
            None,
        ),
    );
    touch(&root.join("libraries").join(natives), 10);
    touch(&root.join("libraries").join(derived), 10);

    let sweep = sweep(root, None, &["1.8.9".to_string()]);

    assert!(
        root.join("libraries").join(natives).is_file(),
        "a natives classifier jar is a reference, not litter"
    );
    assert!(
        root.join("libraries").join(derived).is_file(),
        "a library with no downloads block resolves through its Maven name"
    );
    assert_eq!(sweep.files, 0, "nothing should have been deleted");
}

#[test]
fn drops_an_index_and_its_objects_once_no_version_names_it() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    install(root, "1.20.1", &profile("", Some("new")));
    write_index(root, "new", &[OTHER]);
    write_index(root, "old", &[HASH]);
    touch(&object(root, HASH), 10);
    touch(&object(root, OTHER), 10);

    let sweep = sweep(root, None, &["1.20.1".to_string()]);

    assert!(root.join("assets/indexes/new.json").is_file());
    assert!(
        !root.join("assets/indexes/old.json").exists(),
        "an unreferenced index survived"
    );
    assert!(object(root, OTHER).is_file());
    assert!(
        !object(root, HASH).exists(),
        "an unreferenced object survived"
    );
    assert_eq!(sweep.files, 2);
    // The objects subdirectory that is now empty is pruned too.
    assert!(!root.join("assets/objects").join(&HASH[..2]).exists());
}

#[test]
fn prunes_directories_but_keeps_the_trees() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    install(root, "1.20.1", &profile("", None));
    touch(&root.join("libraries/com/example/x/1.0/x-1.0.jar"), 10);

    sweep(root, None, &["1.20.1".to_string()]);

    assert!(
        !root.join("libraries/com").exists(),
        "empty library directories should not linger"
    );
    assert!(root.join("libraries").is_dir(), "the root stays");
}

#[test]
fn leaves_surviving_files_in_a_shared_directory_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    install(
        root,
        "1.20.1",
        &profile(
            &library(
                "com.example:x:1.0",
                Some("com/example/x/1.0/x-1.0.jar"),
                &[],
            ),
            None,
        ),
    );
    let dir = root.join("libraries/com/example/x/1.0");
    touch(&dir.join("x-1.0.jar"), 10);
    touch(&dir.join("x-1.0-sources.jar"), 10);

    sweep(root, None, &["1.20.1".to_string()]);

    assert!(
        dir.is_dir(),
        "a directory with a remaining file must not be pruned"
    );
    assert!(dir.join("x-1.0.jar").is_file());
    assert!(
        !dir.join("x-1.0-sources.jar").exists(),
        "a sibling nobody references is still litter"
    );
}

#[test]
fn a_temporary_download_is_litter() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    install(
        root,
        "1.20.1",
        &profile(
            &library(
                "com.example:x:1.0",
                Some("com/example/x/1.0/x-1.0.jar"),
                &[],
            ),
            None,
        ),
    );
    let jar = root.join("libraries/com/example/x/1.0/x-1.0.jar");
    touch(&jar, 10);
    touch(
        &root.join("libraries/com/example/x/1.0/x-1.0.jar.mdt-download"),
        99,
    );

    let sweep = sweep(root, None, &["1.20.1".to_string()]);

    assert!(jar.is_file(), "the real jar was deleted");
    assert!(
        !root
            .join("libraries/com/example/x/1.0/x-1.0.jar.mdt-download")
            .exists(),
        "an interrupted download should not survive a sweep"
    );
    assert_eq!(sweep.files, 1);
}

#[test]
fn stands_down_when_a_version_cannot_be_read() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    install(root, "1.20.1", &profile("", None));
    // An interrupted install: the directory is there, the JSON is not.
    std::fs::create_dir_all(root.join("versions/1.8.9")).unwrap();
    touch(&root.join("libraries/com/example/x/1.0/x-1.0.jar"), 10);

    let sweep = sweep(root, None, &["1.20.1".to_string(), "1.8.9".to_string()]);

    assert!(
        root.join("libraries/com/example/x/1.0/x-1.0.jar").is_file(),
        "a sweep must not guess when a version is unreadable"
    );
    let reason = sweep.skipped.expect("a skip reason");
    assert!(reason.contains("1.8.9"), "{reason}");
    assert_eq!(sweep.files, 0);
}

#[test]
fn stands_down_on_an_unparsable_index() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    install(root, "1.20.1", &profile("", Some("1.20")));
    std::fs::create_dir_all(root.join("assets/indexes")).unwrap();
    std::fs::write(root.join("assets/indexes/1.20.json"), b"{ not json").unwrap();
    touch(&root.join("libraries/com/example/x/1.0/x-1.0.jar"), 10);

    let sweep = sweep(root, None, &["1.20.1".to_string()]);

    assert!(sweep.skipped.is_some());
    assert!(root.join("libraries/com/example/x/1.0/x-1.0.jar").is_file());
}

#[test]
fn a_missing_index_protects_nothing_and_does_not_fail() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    install(root, "1.20.1", &profile("", Some("absent")));

    let sweep = sweep(root, None, &["1.20.1".to_string()]);

    assert!(sweep.skipped.is_none(), "{}", sweep.note());
}

#[test]
fn nothing_installed_clears_the_shared_trees() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    touch(&root.join("libraries/com/example/x/1.0/x-1.0.jar"), 10);
    touch(&object(root, HASH), 10);

    let sweep = sweep(root, None, &[]);

    assert_eq!(sweep.files, 2);
    assert_eq!(sweep.bytes, 20);
    assert!(files_under(&root.join("libraries")).is_empty());
}

// ---- hardlinks and the download registry ----

/// A registry `MDT_HOME` with one asset object under `<version>/main/<xx>/`.
fn registry_object(cache: &Path, version: &str, hash: &str) -> PathBuf {
    let path = registry_dir(cache)
        .join("src/mojang")
        .join(version)
        .join("main")
        .join(&hash[..2])
        .join(hash);
    touch(&path, 10);
    path
}

#[cfg(unix)]
#[test]
fn a_link_pair_is_counted_once_and_freed_when_both_names_go() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("game");
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&root).unwrap();
    install(&root, "1.20.1", &profile("", None));

    let registry = registry_object(&cache, "1.20.1", HASH);
    let object = object(&root, HASH);
    std::fs::create_dir_all(object.parent().unwrap()).unwrap();
    std::fs::hard_link(&registry, &object).unwrap();

    let sweep = sweep(&root, Some(&cache), &["1.20.1".to_string()]);

    assert!(!object.exists(), "the object link should be gone");
    assert!(!registry.exists(), "the registry name should be gone too");
    assert_eq!(sweep.files, 2, "two names removed");
    assert_eq!(sweep.bytes, 10, "one inode, counted once");
    assert_eq!(sweep.linked, 0, "nothing survives under another name");
}

#[cfg(unix)]
#[test]
fn a_single_name_of_a_live_inode_frees_nothing_and_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("game");
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&root).unwrap();
    install(&root, "1.20.1", &profile("", None));

    // A second name outside the sweep's reach: `assets/skins` is never touched.
    let keep = root.join("assets/skins/keep.bin");
    touch(&keep, 10);
    let doomed = root.join("libraries/com/example/doomed.jar");
    std::fs::create_dir_all(doomed.parent().unwrap()).unwrap();
    std::fs::hard_link(&keep, &doomed).unwrap();

    let sweep = sweep(&root, Some(&cache), &["1.20.1".to_string()]);

    assert!(keep.is_file());
    assert!(!doomed.exists());
    assert_eq!(sweep.bytes, 0, "the data keeps its other name");
    assert_eq!(sweep.linked, 1);
    assert!(sweep.detail().unwrap().contains("硬链接"), "{sweep:?}");
}

#[cfg(unix)]
#[test]
fn the_registry_keeps_objects_a_remaining_version_needs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("game");
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&root).unwrap();
    install(&root, "1.20.1", &profile("", Some("34")));
    write_index(&root, "34", &[HASH]);

    let registry = registry_object(&cache, "1.20.1", HASH);
    let object = object(&root, HASH);
    std::fs::create_dir_all(object.parent().unwrap()).unwrap();
    std::fs::hard_link(&registry, &object).unwrap();

    let sweep = sweep(&root, Some(&cache), &["1.20.1".to_string()]);

    assert!(object.is_file(), "a referenced object must stay");
    assert!(registry.is_file(), "and so must its registry name");
    assert_eq!(sweep.files, 0);
}

#[test]
fn the_registry_drops_a_modloader_directory_no_library_claims() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("game");
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&root).unwrap();
    install(root.as_path(), "1.20.1", &profile("", None));

    let registry = registry_dir(&cache);
    let kept = registry.join("Fabric/0.15.11/net/fabricmc/fabric-loader-0.15.11.jar");
    let gone = registry.join("Fabric/0.15.11/org/ow2/asm/asm-9.0.jar");
    touch(&kept, 10);
    touch(&gone, 10);
    // The matching name under `libraries/` is what keeps the first one.
    touch(
        &root.join("libraries/net/fabricmc/fabric-loader-0.15.11.jar"),
        10,
    );
    let body = profile(
        &library(
            "net.fabricmc:fabric-loader:0.15.11",
            Some("net/fabricmc/fabric-loader-0.15.11.jar"),
            &[],
        ),
        None,
    );
    install(root.as_path(), "1.20.1", &body);

    sweep(&root, Some(&cache), &["1.20.1".to_string()]);

    assert!(kept.is_file(), "a library the profile declares must stay");
    assert!(!gone.exists(), "an unreferenced registry copy should go");
}

#[test]
fn the_registry_index_cache_follows_the_index_json_hash() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("game");
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&root).unwrap();
    install(root.as_path(), "1.20.1", &profile("", Some("34")));
    let index = write_index(&root, "34", &[HASH]);
    let kept_name = sha1_hex(&std::fs::read(&index).unwrap());

    let registry = registry_dir(&cache);
    let kept = registry.join("index/mojang/.cache").join(&kept_name);
    let gone = registry.join("index/mojang/.cache/deadbeef");
    touch(&kept, 10);
    touch(&gone, 10);

    sweep(&root, Some(&cache), &["1.20.1".to_string()]);

    assert!(kept.is_file(), "the cache entry for a live index must stay");
    assert!(!gone.exists(), "a stale index cache entry should go");
}

#[test]
fn drops_the_legacy_resources_mirror_once_nothing_maps_into_it() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    install(root, "1.20.1", &profile("", Some("34")));
    write_index(root, "34", &[HASH]);
    touch(&object(root, HASH), 10);
    let mirror = root.join("resources/sound3/mob/pig.ogg");
    touch(&mirror, 10);

    let sweep = sweep(root, None, &["1.20.1".to_string()]);

    assert!(
        !mirror.exists(),
        "a modern-only install has no resources mirror"
    );
    assert!(object(root, HASH).is_file(), "the object itself stays");
    assert!(sweep.bytes > 0, "{sweep:?}");
}

#[test]
fn keeps_the_resources_mirror_while_a_pre_1_6_version_is_installed() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    install(root, "rd-132211", &profile("", Some("pre-1.6")));
    let index = root.join("assets/indexes/pre-1.6.json");
    std::fs::create_dir_all(index.parent().unwrap()).unwrap();
    std::fs::write(
            &index,
            format!(
                r#"{{"map_to_resources":true,"objects":{{"sound3/mob/pig.ogg":{{"hash":"{HASH}","size":10}}}}}}"#
            ),
        )
        .unwrap();
    touch(&object(root, HASH), 10);
    let mirror = root.join("resources/sound3/mob/pig.ogg");
    touch(&mirror, 10);

    sweep(root, None, &["rd-132211".to_string()]);

    assert!(mirror.is_file(), "the old version reads resources/");
    assert!(index.is_file());
}

#[test]
fn an_unknown_registry_layout_is_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("game");
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&root).unwrap();
    install(root.as_path(), "1.20.1", &profile("", None));

    let registry = registry_dir(&cache);
    // Not `<…>/main/<xx>/<sha1>` and not `<Loader>/<ver>/<maven path>`.
    let odd = registry.join("src/mojang/1.20.1/whatever/notes.txt");
    touch(&odd, 10);

    sweep(&root, Some(&cache), &["1.20.1".to_string()]);

    assert!(odd.is_file(), "an unrecognised layout must survive");
}

#[test]
fn skipping_the_cache_leaves_the_registry_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("game");
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&root).unwrap();
    install(root.as_path(), "1.20.1", &profile("", None));
    let registry = registry_object(&cache, "1.20.1", HASH);

    sweep(&root, None, &["1.20.1".to_string()]);

    assert!(registry.is_file(), "no cache means no registry pruning");
}
/// An index with named objects, for language tests.
fn write_named_index(root: &Path, id: &str, objects: &[(&str, &str)]) -> PathBuf {
    let path = root.join("assets/indexes").join(format!("{id}.json"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let entries: Vec<String> = objects
        .iter()
        .map(|(name, hash)| format!(r#""{name}":{{"hash":"{hash}","size":10}}"#))
        .collect();
    std::fs::write(&path, format!(r#"{{"objects":{{{}}}}}"#, entries.join(","))).unwrap();
    path
}

#[test]
fn language_sweep_keeps_the_selected_locale_and_non_language_objects() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    install(root, "1.20.1", &profile("", Some("lang")));
    std::fs::write(
        root.join("versions/1.20.1/options.txt"),
        "lang:zh_cn\nfov:0.5\n",
    )
    .unwrap();
    let index = write_named_index(
        root,
        "lang",
        &[
            ("minecraft/lang/zh_cn.json", HASH),
            ("minecraft/lang/en_us.json", OTHER),
            (
                "minecraft/sounds/click.ogg",
                "cc30000000000000000000000000000000000000",
            ),
        ],
    );
    touch(&object(root, HASH), 10);
    touch(&object(root, OTHER), 20);
    touch(
        &object(root, "cc30000000000000000000000000000000000000"),
        30,
    );

    let sweep = language_sweep(root, &["1.20.1".to_string()]);

    assert_eq!(sweep.files, 1);
    assert_eq!(sweep.bytes, 20);
    assert!(object(root, HASH).is_file(), "selected locale must stay");
    assert!(!object(root, OTHER).exists(), "unselected locale must go");
    assert!(
        object(root, "cc30000000000000000000000000000000000000").is_file(),
        "non-language assets must never be touched"
    );
    assert!(index.is_file(), "the asset index is not a language file");
    assert!(sweep.skipped.is_none());
}

#[test]
fn language_sweep_keeps_everything_when_the_instance_language_is_unknown() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    install(root, "1.20.1", &profile("", Some("lang")));
    write_named_index(root, "lang", &[("minecraft/lang/en_us.json", OTHER)]);
    touch(&object(root, OTHER), 20);

    let sweep = language_sweep(root, &["1.20.1".to_string()]);

    assert_eq!(sweep.files, 0);
    assert!(object(root, OTHER).is_file());
}

#[test]
fn language_sweep_handles_legacy_case_insensitive_codes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    install(root, "1.8.9", &profile("", Some("1.8")));
    std::fs::write(root.join("versions/1.8.9/options.txt"), "lang:zh_CN\n").unwrap();
    write_named_index(root, "1.8", &[("minecraft/lang/zh_CN.lang", HASH)]);
    touch(&object(root, HASH), 10);

    let sweep = language_sweep(root, &["1.8.9".to_string()]);

    assert_eq!(sweep.files, 0, "zh_CN must match zh_cn");
    assert!(object(root, HASH).is_file());
}

#[test]
fn clear_cache_removes_contents_but_keeps_the_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(cache.join("plans")).unwrap();
    touch(&cache.join("plans/one.txt"), 11);
    touch(&cache.join("two.txt"), 5);
    touch(&cache.join("nested/three.txt"), 7);

    let sweep = clear_cache(&cache);

    assert_eq!(sweep.files, 3);
    assert_eq!(sweep.bytes, 23);
    assert!(cache.is_dir(), "the cache directory itself stays");
    assert!(std::fs::read_dir(&cache).unwrap().next().is_none());
}
#[test]
fn log_sweep_clears_logs_and_crash_reports_but_not_other_data() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let logs = root.join("game/versions/1.20.1/logs");
    let crash = root.join("game/versions/1.20.1/crash-reports");
    let data_logs = root.join("logs");
    touch(&logs.join("latest.log"), 11);
    touch(&logs.join("2020-01-01.log.gz"), 7);
    touch(&crash.join("crash-2020.txt"), 13);
    touch(&root.join("game/versions/1.20.1/hs_err_pid42.log"), 17);
    touch(&root.join("game/notes.txt"), 19);
    touch(&data_logs.join("aotium.log"), 23);

    let sweep = log_sweep(root);

    assert!(!logs.join("latest.log").exists());
    assert!(!logs.join("2020-01-01.log.gz").exists());
    assert!(!crash.join("crash-2020.txt").exists());
    assert!(!root.join("game/versions/1.20.1/hs_err_pid42.log").exists());
    assert!(root.join("game/notes.txt").is_file(), "non-log data stays");
    assert!(
        data_logs.join("aotium.log").is_file(),
        "the launcher's active log is protected"
    );
    assert_eq!(sweep.files, 4);
    assert_eq!(sweep.bytes, 48);
    assert_eq!(sweep.skipped, 1);
    assert_eq!(sweep.failed, 0);
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn log_sweep_skips_a_log_still_open_by_a_process() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let path = root.join("game/versions/1.20.1/logs/live.log");
    touch(&path, 10);
    let held = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();

    let sweep = log_sweep(root);

    assert!(path.is_file(), "an open log must not be unlinked");
    assert_eq!(sweep.files, 0);
    assert_eq!(sweep.skipped, 1);
    drop(held);
}
