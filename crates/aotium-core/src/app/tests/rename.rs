//! Renaming an installed version by renaming its directory.

use super::*;

fn read(dir: &Path, name: &str) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join(name)).unwrap()).unwrap()
}

#[test]
fn rename_moves_the_directory_and_the_files_named_after_it() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write_version(root, "1.20.1", r#"{"id":"1.20.1","type":"release"}"#);
    std::fs::write(root.join("versions/1.20.1/1.20.1.jar"), b"jar").unwrap();
    std::fs::write(root.join("versions/1.20.1/1.20.1.aot"), b"cache").unwrap();
    std::fs::write(
        root.join("versions/1.20.1/1.20.1.aot.json"),
        r#"{"java_major":28,"unsigned_jar":"1.20.1.jar","agent":"1.20.1.aot-agent.jar"}"#,
    )
    .unwrap();
    std::fs::write(root.join("versions/1.20.1/1.20.1.aot-agent.jar"), b"agent").unwrap();
    let mut app = App::new(root, "/acc", discover::scan(root), Vec::new());
    select(&mut app, "1.20.1");

    assert!(app.rename_version("1.20.1", "生存服"));

    let dir = root.join("versions/生存服");
    assert!(dir.is_dir());
    assert!(!root.join("versions/1.20.1").exists());
    assert!(dir.join("生存服.json").is_file());
    assert!(dir.join("生存服.jar").is_file());
    assert!(dir.join("生存服.aot").is_file());
    assert!(dir.join("生存服.aot-agent.jar").is_file());
    assert!(
        !dir.join("1.20.1.json").exists(),
        "old profile file must go"
    );

    let profile = read(&dir, "生存服.json");
    assert_eq!(profile["id"], "生存服");
    let meta = read(&dir, "生存服.aot.json");
    assert_eq!(meta["unsigned_jar"], "生存服.jar");
    assert_eq!(meta["agent"], "生存服.aot-agent.jar");

    // The list follows the new name, and so does the selection.
    assert_eq!(app.library.all_versions.len(), 1);
    assert_eq!(app.library.all_versions[0].dir, "生存服");
    assert_eq!(
        app.selected_version().map(|version| version.dir.as_str()),
        Some("生存服")
    );
    assert!(app.feed.status.contains("生存服"), "{}", app.feed.status);
}

#[test]
fn renaming_a_base_points_inheriting_profiles_at_the_new_name() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write_version(root, "1.20.1", r#"{"id":"1.20.1","type":"release"}"#);
    write_version(
        root,
        "1.20.1+Fabric0.15.11",
        r#"{"id":"1.20.1+Fabric0.15.11","inheritsFrom":"1.20.1"}"#,
    );
    let mut app = App::new(root, "/acc", discover::scan(root), Vec::new());
    select(&mut app, "1.20.1");

    assert!(app.rename_version("1.20.1", "基础版本"));

    let child = read(
        &root.join("versions/1.20.1+Fabric0.15.11"),
        "1.20.1+Fabric0.15.11.json",
    );
    assert_eq!(child["inheritsFrom"], "基础版本");
    let child = app
        .library
        .all_versions
        .iter()
        .find(|version| version.dir == "1.20.1+Fabric0.15.11")
        .unwrap();
    assert_eq!(child.base_version(), "基础版本");
}

#[test]
fn a_profile_whose_id_disagrees_with_its_folder_keeps_that_id() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write_version(root, "my-instance", r#"{"id":"1.20.1"}"#);
    let mut app = App::new(root, "/acc", discover::scan(root), Vec::new());
    app.library.selected = 0;

    assert!(app.rename_version("my-instance", "renamed"));

    let dir = root.join("versions/renamed");
    assert!(dir.join("renamed.json").is_file());
    // The folder is the name shown in the list; the hand-written profile id is
    // what `inheritsFrom` may still refer to, so it is left alone.
    assert_eq!(read(&dir, "renamed.json")["id"], "1.20.1");
    assert_eq!(app.library.all_versions[0].dir, "renamed");
    assert_eq!(app.library.all_versions[0].id, "1.20.1");
}

#[test]
fn a_name_already_on_disk_is_refused_and_nothing_moves() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write_version(root, "one", r#"{"id":"one"}"#);
    write_version(root, "two", r#"{"id":"two"}"#);
    let mut app = App::new(root, "/acc", discover::scan(root), Vec::new());
    select(&mut app, "one");

    assert!(!app.rename_version("one", "two"));

    assert!(root.join("versions/one/one.json").is_file());
    assert!(root.join("versions/two/two.json").is_file());
    assert!(app.feed.status.contains("已存在"), "{}", app.feed.status);
}

#[test]
fn a_name_that_escapes_the_versions_folder_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write_version(root, "one", r#"{"id":"one"}"#);
    let mut app = App::new(root, "/acc", discover::scan(root), Vec::new());
    select(&mut app, "one");

    assert!(!app.rename_version("one", "../outside"));

    assert!(root.join("versions/one/one.json").is_file());
    assert!(!root.join("outside").exists());
    assert!(app.feed.status.contains("重命名"), "{}", app.feed.status);
}

#[test]
fn an_empty_name_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write_version(root, "one", r#"{"id":"one"}"#);
    let mut app = App::new(root, "/acc", discover::scan(root), Vec::new());
    select(&mut app, "one");

    assert!(!app.rename_version("one", "   "));

    assert!(root.join("versions/one").is_dir());
    assert!(app.feed.status.contains("不能为空"), "{}", app.feed.status);
}
