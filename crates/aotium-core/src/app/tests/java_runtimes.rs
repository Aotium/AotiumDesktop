//! Java runtime picker: listing, downloading, updating and error states.
//!
//! One feature version, one build: the picker never shows a second row, and the
//! only "update" there is moves a 28 build forward or replaces a leftover JRE
//! with the JDK.

use super::*;

#[test]
fn opening_the_java_picker_asks_for_the_list() {
    let mut app = app();
    app.open_java();
    assert_eq!(app.nav.screen, Screen::Java);
    assert_eq!(app.pages.java.stage, JavaStage::Loading);
    assert!(
        has_fetch_java_list(&app),
        "the loop fetches Adoptium's list"
    );
    assert!(app.pages.java.runtimes.is_empty());
    assert!(
        app.config.settings.github_proxy.is_empty(),
        "直连 GitHub，直到用户填代理"
    );
    assert!(
        app.pages.java.installed.is_empty(),
        "nothing downloaded yet"
    );
}

#[test]
fn launching_looks_in_the_runtime_directory_first() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path(), "/acc", vec![], vec![]);
    // The default derivation puts it next to the credentials; `main` overrides
    // it with `data/dependencies/java`, and either way launching has to see it.
    app.set_runtimes(tmp.path().join("dependencies").join("java"));
    assert_eq!(
        app.config.launch_options.runtimes.as_deref(),
        Some(tmp.path().join("dependencies").join("java").as_path())
    );
    assert_eq!(
        app.env.runtimes,
        tmp.path().join("dependencies").join("java")
    );
}

#[test]
fn the_java_list_fills_the_row_and_enter_starts_a_download() {
    let mut app = app();
    app.open_java();
    app.handle_java_event(crate::java::Event::Listed(vec![java_runtime()]));
    assert_eq!(app.pages.java.stage, JavaStage::Picking);
    assert_eq!(app.pages.java.runtimes.len(), 1);
    assert_eq!(app.pages.java.selected_runtime().unwrap().major, 28);

    app.start_java_download();
    let (runtime, urls) = java_effect(&app).expect("a download started");
    assert_eq!(runtime.major, 28);
    assert_eq!(urls[0], runtime.link, "官方源默认，直接取 GitHub 资产");
    assert_eq!(app.pages.java.stage, JavaStage::Downloading);
    assert_eq!(app.pages.java.current, Some(28));
}

#[test]
fn an_older_build_is_replaced_by_the_offered_one() {
    let tmp = tempfile::tempdir().unwrap();
    let runtimes = tmp.path().join("dependencies").join("java");
    write_runtime(&runtimes, "28+22-ea-beta", true);

    let mut app = App::new(tmp.path(), "/acc", vec![], vec![]);
    app.set_runtimes(runtimes.clone());
    app.open_java();
    app.handle_java_event(crate::java::Event::Listed(vec![java_runtime()]));
    assert_eq!(app.pages.java.update_count(), 1);
    assert!(
        app.feed.status.contains("1 个可更新"),
        "{}",
        app.feed.status
    );

    app.start_java_updates();
    let (runtime, _) = java_effect(&app).expect("the update started");
    assert_eq!(runtime.major, 28);
    assert_eq!(runtime.version(), "28+23-ea-beta");

    // Pretend the install landed; the batch ends after the only item.
    write_runtime(&runtimes, "28+23-ea-beta", true);
    app.handle_java_event(crate::java::Event::Installed {
        major: 28,
        version: "28+23-ea-beta".to_string(),
        java: runtimes.join("28+23-ea-beta").join("bin/java"),
    });

    assert_eq!(app.pages.java.stage, JavaStage::Done);
    assert_eq!(app.pages.java.update_done, 1);
    assert!(
        app.pages
            .java
            .message
            .as_deref()
            .unwrap()
            .contains("已更新 1"),
        "{:?}",
        app.pages.java.message
    );
}

#[test]
fn a_leftover_jre_is_offered_as_an_update() {
    // The old launcher installed a JRE under the same directory name. Its
    // `bin/java` exists, but the tools the launcher now needs do not, so the
    // same version still has something to install.
    let tmp = tempfile::tempdir().unwrap();
    let runtimes = tmp.path().join("dependencies").join("java");
    write_runtime(&runtimes, "28+23-ea-beta", false);

    let mut app = App::new(tmp.path(), "/acc", vec![], vec![]);
    app.set_runtimes(runtimes);
    app.open_java();
    app.handle_java_event(crate::java::Event::Listed(vec![java_runtime()]));

    assert!(app.pages.java.is_installed(28));
    assert_eq!(app.pages.java.update_count(), 1, "a JRE is not a JDK");
    assert!(app.pages.java.update_for(&java_runtime()).is_some());

    app.start_java_updates();
    let (runtime, _) = java_effect(&app).expect("the replacement started");
    assert_eq!(runtime.version(), "28+23-ea-beta");
}

#[test]
fn a_managed_current_build_has_nothing_to_update() {
    let tmp = tempfile::tempdir().unwrap();
    let runtimes = tmp.path().join("dependencies").join("java");
    write_runtime(&runtimes, "28+23-ea-beta", true);

    let mut app = App::new(tmp.path(), "/acc", vec![], vec![]);
    app.set_runtimes(runtimes);
    app.open_java();
    app.handle_java_event(crate::java::Event::Listed(vec![java_runtime()]));

    assert_eq!(app.pages.java.update_count(), 0);
    assert!(app.pages.java.update_for(&java_runtime()).is_none());
    app.start_java_updates();
    assert!(!app.pages.java.updating);
}

#[test]
fn the_proxy_decides_the_urls() {
    let mut app = app();
    app.open_java();
    app.handle_java_event(crate::java::Event::Listed(vec![java_runtime()]));

    // The proxy is a global setting, read when the download starts.
    app.config.settings.github_proxy = "gh-proxy.com".to_string();

    app.start_java_download();
    let (_, urls) = java_effect(&app).expect("a download started");
    assert!(
        urls[0].starts_with("https://gh-proxy.com/github.com/adoptium/"),
        "the proxy is simply put in front: {urls:?}"
    );
    assert!(urls[1].starts_with("https://gh-proxy.com/https://github.com/"));
    assert!(urls.last().unwrap().starts_with("https://github.com/"));
}

#[test]
fn a_finished_java_download_is_recorded_and_shown() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let runtimes = root.join("dependencies").join("java");
    let dir = crate::java::install_dir(&runtimes, "28+23-ea-beta");
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(dir.join("bin/java"), b"#!/bin/sh\n").unwrap();
    std::fs::write(dir.join("bin/javac"), b"#!/bin/sh\n").unwrap();

    let mut app = App::new(&root, "/acc", vec![], vec![]);
    app.set_runtimes(runtimes);
    app.open_java();
    app.handle_java_event(crate::java::Event::Listed(vec![java_runtime()]));
    app.start_java_download();

    app.handle_java_event(crate::java::Event::Progress {
        done: 10 * 1024 * 1024,
        total: 50 * 1024 * 1024,
        speed: 3.0 * 1024.0 * 1024.0,
    });
    assert!(app.feed.status.contains("Java 28"), "{}", app.feed.status);
    assert!(
        app.pages.java.progress_text().contains("MiB/s"),
        "{}",
        app.pages.java.progress_text()
    );

    app.handle_java_event(crate::java::Event::Installed {
        major: 28,
        version: "28+23-ea-beta".to_string(),
        java: dir.join("bin/java"),
    });
    assert_eq!(app.pages.java.stage, JavaStage::Done);
    assert!(app.pages.java.is_installed(28));
    assert!(app
        .pages
        .java
        .message
        .as_ref()
        .unwrap()
        .contains("28+23-ea-beta"));
    assert_eq!(app.pages.java.progress, (0, 0, 0.0));
}

#[test]
fn a_failed_java_download_keeps_the_reason_on_screen() {
    let mut app = app();
    app.open_java();
    app.handle_java_event(crate::java::Event::Listed(vec![java_runtime()]));
    app.start_java_download();
    app.handle_java_event(crate::java::Event::Failed("哈希不匹配".to_string()));

    assert_eq!(app.pages.java.stage, JavaStage::Failed);
    assert_eq!(app.pages.java.message.as_deref(), Some("哈希不匹配"));
    assert!(app.feed.log.iter().any(|line| line.contains("哈希不匹配")));
    // A second click retries.
    app.start_java_download();
    assert!(java_effect(&app).is_some(), "retrying is one click away");
}
