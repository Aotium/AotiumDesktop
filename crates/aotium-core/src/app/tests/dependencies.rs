//! The aria2, TinyRemapper and Arthas cards on the 依赖 page: probing,
//! downloading, reporting.

use super::*;

#[test]
fn opening_the_page_reports_the_pinned_build_and_no_install() {
    let mut app = app();
    app.open_java();
    assert_eq!(app.nav.screen, Screen::Java);
    // This machine has a pinned build, and nothing has been downloaded yet.
    assert_eq!(app.pages.aria2.build, crate::aria2::build());
    assert!(app.pages.aria2.dep.installed.is_none());
    assert!(!app.pages.aria2.dep.downloading);
    assert!(aria2_effect(&app).is_none());
}

#[test]
fn the_card_downloads_the_pinned_build_with_the_configured_proxy() {
    let mut app = app();
    app.open_java();
    app.config.settings.github_proxy = "gh-proxy.com".to_string();

    app.start_aria2_install();
    let (build, proxy) = aria2_effect(&app).expect("a download started");
    assert_eq!(
        build,
        crate::aria2::build().expect("a build for this platform")
    );
    assert_eq!(proxy, "gh-proxy.com");
    assert!(app.pages.aria2.dep.downloading);
    assert!(app.feed.status.contains("aria2"), "{}", app.feed.status);

    // A second press while it runs must not queue a second download.
    app.start_aria2_install();
    let queued = app
        .effects()
        .iter()
        .filter(|effect| matches!(effect, Effect::InstallAria2 { .. }))
        .count();
    assert_eq!(queued, 1);
}

#[test]
fn the_aria2_button_starts_the_same_download() {
    let mut app = app();
    app.open_java();
    app.handle_java_event(crate::java::Event::Listed(vec![java_runtime()]));
    app.start_aria2_install();
    assert!(aria2_effect(&app).is_some());
}

#[test]
fn progress_then_installed_records_the_version() {
    let mut app = app();
    app.open_java();
    app.start_aria2_install();

    app.handle_aria2_event(crate::aria2::Event::Progress {
        done: 2 * 1024 * 1024,
        total: 5 * 1024 * 1024,
        speed: 1024.0 * 1024.0,
    });
    assert!(app.pages.aria2.dep.progress_text().contains("MiB/s"));
    assert!(app.feed.status.contains("aria2"), "{}", app.feed.status);

    app.handle_aria2_event(crate::aria2::Event::Installed {
        version: crate::aria2::VERSION.to_string(),
        path: std::path::PathBuf::from("/data/dependencies/aria2/aria2c"),
    });
    assert!(!app.pages.aria2.dep.downloading);
    assert_eq!(
        app.pages.aria2.dep.installed.as_deref(),
        Some(crate::aria2::VERSION)
    );
    assert_eq!(
        app.pages.aria2.dep.path.as_deref(),
        Some(std::path::Path::new("/data/dependencies/aria2/aria2c"))
    );
    assert!(app.feed.status.contains("已安装"), "{}", app.feed.status);
}

#[test]
fn the_update_button_lights_up_only_for_an_older_binary() {
    let mut app = app();
    app.open_java();

    // Nothing installed: a download, not an update.
    assert!(!app.pages.aria2.update_available());

    app.handle_aria2_event(crate::aria2::Event::Installed {
        version: crate::aria2::VERSION.to_string(),
        path: std::path::PathBuf::from("/data/dependencies/aria2/aria2c"),
    });
    assert!(
        !app.pages.aria2.update_available(),
        "the pinned build is current"
    );

    app.handle_aria2_event(crate::aria2::Event::Installed {
        version: "1.36.0".to_string(),
        path: std::path::PathBuf::from("/data/dependencies/aria2/aria2c"),
    });
    assert!(
        app.pages.aria2.update_available(),
        "an older binary can be updated"
    );
}

#[test]
fn a_failed_download_re_enables_the_button_and_says_why() {
    let mut app = app();
    app.open_java();
    app.start_aria2_install();
    app.handle_aria2_event(crate::aria2::Event::Failed("哈希不匹配".to_string()));
    assert!(
        !app.pages.aria2.dep.downloading,
        "the card must offer a retry"
    );
    assert_eq!(app.pages.aria2.dep.message.as_deref(), Some("哈希不匹配"));
    assert_eq!(app.feed.status, "aria2 下载失败");
    assert!(app.feed.log.iter().any(|line| line.contains("哈希不匹配")));
}

#[test]
fn a_dead_worker_does_not_leave_the_card_disabled() {
    let mut app = app();
    app.open_java();
    app.start_aria2_install();
    app.handle_task_gone(TaskKind::Aria2Install);
    assert!(!app.pages.aria2.dep.downloading);
}

#[test]
fn the_tiny_remapper_card_starts_with_nothing_installed() {
    let mut app = app();
    app.open_java();
    assert!(app.pages.tiny_remapper.dep.installed.is_none());
    assert!(app.pages.tiny_remapper.dep.path.is_none());
    assert!(!app.pages.tiny_remapper.dep.downloading);
    assert!(!app.tiny_remapper_ready());
    assert!(!tiny_remapper_effect(&app));
}

#[test]
fn the_tiny_remapper_card_downloads_the_pinned_jar_once() {
    let mut app = app();
    app.open_java();
    app.start_tiny_remapper_install();
    assert!(tiny_remapper_effect(&app));
    assert!(app.pages.tiny_remapper.dep.downloading);
    assert!(
        app.feed.status.contains("TinyRemapper"),
        "{}",
        app.feed.status
    );

    // A second press while it runs must not queue a second download.
    app.start_tiny_remapper_install();
    let queued = app
        .effects()
        .iter()
        .filter(|effect| matches!(effect, Effect::InstallTinyRemapper))
        .count();
    assert_eq!(queued, 1);
}

#[test]
fn tiny_remapper_progress_then_installed_records_the_version() {
    let mut app = app();
    app.open_java();
    app.start_tiny_remapper_install();

    app.handle_tiny_remapper_event(crate::tinyremapper::Event::Progress {
        done: 200 * 1024,
        total: 823 * 1024,
        speed: 100.0 * 1024.0,
    });
    assert!(app
        .pages
        .tiny_remapper
        .dep
        .progress_text()
        .contains("KiB/s"));
    assert!(
        app.feed.status.contains("TinyRemapper"),
        "{}",
        app.feed.status
    );

    app.handle_tiny_remapper_event(crate::tinyremapper::Event::Installed {
        version: crate::tinyremapper::VERSION.to_string(),
        path: std::path::PathBuf::from("/data/dependencies/tiny-remapper/tiny-remapper.jar"),
    });
    assert!(!app.pages.tiny_remapper.dep.downloading);
    assert_eq!(
        app.pages.tiny_remapper.dep.installed.as_deref(),
        Some(crate::tinyremapper::VERSION)
    );
    assert!(app.tiny_remapper_ready());
    assert!(app.feed.status.contains("已安装"), "{}", app.feed.status);
}

#[test]
fn the_tiny_remapper_update_lights_up_only_for_an_older_jar() {
    let mut app = app();
    app.open_java();
    assert!(!app.pages.tiny_remapper.update_available());

    app.handle_tiny_remapper_event(crate::tinyremapper::Event::Installed {
        version: crate::tinyremapper::VERSION.to_string(),
        path: std::path::PathBuf::from("/data/dependencies/tiny-remapper/tiny-remapper.jar"),
    });
    assert!(
        !app.pages.tiny_remapper.update_available(),
        "the pinned jar is current"
    );

    app.handle_tiny_remapper_event(crate::tinyremapper::Event::Installed {
        version: "0.14.1".to_string(),
        path: std::path::PathBuf::from("/data/dependencies/tiny-remapper/tiny-remapper.jar"),
    });
    assert!(app.pages.tiny_remapper.update_available());
}

#[test]
fn a_failed_tiny_remapper_download_re_enables_the_button_and_says_why() {
    let mut app = app();
    app.open_java();
    app.start_tiny_remapper_install();
    app.handle_tiny_remapper_event(crate::tinyremapper::Event::Failed("哈希不匹配".to_string()));
    assert!(
        !app.pages.tiny_remapper.dep.downloading,
        "the card must offer a retry"
    );
    assert_eq!(
        app.pages.tiny_remapper.dep.message.as_deref(),
        Some("哈希不匹配")
    );
    assert_eq!(app.feed.status, "TinyRemapper 下载失败");
    assert!(app.feed.log.iter().any(|line| line.contains("哈希不匹配")));
}

#[test]
fn a_dead_tiny_remapper_worker_does_not_leave_the_card_disabled() {
    let mut app = app();
    app.open_java();
    app.start_tiny_remapper_install();
    app.handle_task_gone(TaskKind::TinyRemapperInstall);
    assert!(!app.pages.tiny_remapper.dep.downloading);
}

/// A release the update tests can hand to the card without a network request.
fn arthas_release(version: &str) -> crate::arthas::Release {
    crate::arthas::Release {
        version: version.to_string(),
        tag: format!("v{version}"),
        size: 17 * 1024 * 1024,
        sha256: "bd275fd83e3fa981b94b6016142aaddb6119d35248e5afdc285f27c770c0400b".to_string(),
        url: format!("https://github.com/Aotium/Arthas/releases/download/v{version}/arthas.zip"),
    }
}

#[test]
fn the_arthas_card_starts_with_nothing_installed_and_asks_for_the_manifest() {
    let mut app = app();
    app.open_java();
    assert!(app.pages.arthas.dep.installed.is_none());
    assert!(app.pages.arthas.dep.path.is_none());
    assert!(!app.pages.arthas.dep.downloading);
    assert!(!app.pages.arthas.update_available());
    assert!(app.pages.arthas.fetching);
    assert!(has_fetch_arthas_latest(&app));
    assert_eq!(arthas_effect(&app), None);
}

#[test]
fn arthas_downloads_the_latest_release_through_the_configured_proxy() {
    let mut app = app();
    app.open_java();
    let release = arthas_release("4.3.6-aotium.2");
    app.handle_arthas_latest_event(crate::arthas::LatestEvent::Latest(release.clone()));
    app.config.settings.github_proxy = "gh-proxy.com".to_string();
    app.take_effects();

    app.start_arthas_install();
    assert_eq!(
        arthas_effect(&app),
        Some((release.version.clone(), "gh-proxy.com".to_string()))
    );
    assert!(app.pages.arthas.dep.downloading);
    assert!(
        app.feed.status.contains(&release.version),
        "{}",
        app.feed.status
    );

    // A second press while it runs must not queue a second download.
    app.start_arthas_install();
    let queued = app
        .effects()
        .iter()
        .filter(|effect| matches!(effect, Effect::InstallArthas { .. }))
        .count();
    assert_eq!(queued, 1);
}

#[test]
fn arthas_progress_then_installed_records_the_manifest_version() {
    let mut app = app();
    app.open_java();
    let release = arthas_release("4.3.6-aotium.2");
    app.handle_arthas_latest_event(crate::arthas::LatestEvent::Latest(release.clone()));
    app.start_arthas_install();

    app.handle_arthas_install_event(crate::arthas::InstallEvent::Progress {
        done: 2 * 1024 * 1024,
        total: 17 * 1024 * 1024,
        speed: 1024.0 * 1024.0,
    });
    assert!(app.pages.arthas.dep.progress_text().contains("MiB/s"));
    assert!(app.feed.status.contains("Arthas"), "{}", app.feed.status);

    app.handle_arthas_install_event(crate::arthas::InstallEvent::Installed {
        version: release.version.clone(),
        path: std::path::PathBuf::from("/data/dependencies/arthas"),
    });
    assert!(!app.pages.arthas.dep.downloading);
    assert_eq!(
        app.pages.arthas.dep.installed.as_deref(),
        Some(release.version.as_str())
    );
    assert!(!app.pages.arthas.update_available());
    assert!(app.feed.status.contains("已安装"), "{}", app.feed.status);
}

#[test]
fn the_arthas_update_lights_up_for_an_older_revision() {
    let mut app = app();
    app.open_java();
    let release = arthas_release("4.3.6-aotium.2");
    app.handle_arthas_latest_event(crate::arthas::LatestEvent::Latest(release.clone()));
    app.handle_arthas_install_event(crate::arthas::InstallEvent::Installed {
        version: "4.3.6-aotium.1".to_string(),
        path: std::path::PathBuf::from("/data/dependencies/arthas"),
    });
    assert!(app.pages.arthas.update_available());

    app.handle_arthas_install_event(crate::arthas::InstallEvent::Installed {
        version: release.version,
        path: std::path::PathBuf::from("/data/dependencies/arthas"),
    });
    assert!(
        !app.pages.arthas.update_available(),
        "the newest release is current"
    );
}

#[test]
fn an_arthas_manifest_failure_leaves_the_card_retryable_and_says_why() {
    let mut app = app();
    app.open_java();
    app.handle_arthas_latest_event(crate::arthas::LatestEvent::Failed(
        "release.json 无法访问".to_string(),
    ));
    assert!(!app.pages.arthas.fetching);
    assert_eq!(
        app.pages.arthas.latest_error.as_deref(),
        Some("release.json 无法访问")
    );
    assert!(app.pages.arthas.latest.is_none());
    assert!(app
        .feed
        .log
        .iter()
        .any(|line| line.contains("更新检测失败")));

    // Pressing the card's check button asks again; it must not pretend the
    // manifest names a downloadable archive.
    app.take_effects();
    app.start_arthas_install();
    assert!(has_fetch_arthas_latest(&app));
    assert_eq!(arthas_effect(&app), None);
}

#[test]
fn a_failed_arthas_download_re_enables_the_button_and_says_why() {
    let mut app = app();
    app.open_java();
    app.handle_arthas_latest_event(crate::arthas::LatestEvent::Latest(arthas_release(
        "4.3.6-aotium.2",
    )));
    app.start_arthas_install();
    app.handle_arthas_install_event(crate::arthas::InstallEvent::Failed(
        "哈希不匹配".to_string(),
    ));
    assert!(
        !app.pages.arthas.dep.downloading,
        "the card must offer a retry"
    );
    assert_eq!(app.pages.arthas.dep.message.as_deref(), Some("哈希不匹配"));
    assert_eq!(app.feed.status, "Arthas 下载失败");
    assert!(app.feed.log.iter().any(|line| line.contains("哈希不匹配")));
}

#[test]
fn a_dead_arthas_worker_does_not_leave_the_card_disabled() {
    let mut app = app();
    app.open_java();
    app.handle_arthas_latest_event(crate::arthas::LatestEvent::Latest(arthas_release(
        "4.3.6-aotium.2",
    )));
    app.start_arthas_install();
    app.handle_task_gone(TaskKind::ArthasInstall);
    assert!(!app.pages.arthas.dep.downloading);
}

#[test]
fn a_dead_arthas_check_does_not_leave_the_card_checking_forever() {
    let mut app = app();
    app.open_java();
    app.handle_task_gone(TaskKind::ArthasLatest);
    assert!(!app.pages.arthas.fetching);
    assert!(app.pages.arthas.latest_error.is_some());
}

#[test]
fn returning_to_dependencies_checks_the_manifest_again() {
    let mut app = app();
    app.open_java();
    app.handle_arthas_latest_event(crate::arthas::LatestEvent::Latest(arthas_release(
        "4.3.6-aotium.2",
    )));
    app.take_effects();

    app.show_main();
    app.open_java();

    assert!(
        has_fetch_arthas_latest(&app),
        "a release published later must still become an update"
    );
    assert!(
        app.pages.arthas.latest.is_some(),
        "the known release stays visible while the new check runs"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn the_gamescope_card_starts_with_the_pinned_build_and_nothing_installed() {
    let mut app = app();
    app.open_java();
    assert_eq!(app.pages.gamescope.build, crate::gamescope::build());
    assert!(app.pages.gamescope.dep.installed.is_none());
    assert!(app.pages.gamescope.dep.path.is_none());
    assert!(!app.pages.gamescope.dep.downloading);
    assert!(!app.pages.gamescope.update_available());
    assert!(gamescope_effect(&app).is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn the_gamescope_card_downloads_the_pinned_appimage_once_with_the_proxy() {
    let mut app = app();
    app.open_java();
    app.config.settings.github_proxy = "gh-proxy.com".to_string();

    app.start_gamescope_install();
    let (build, proxy) = gamescope_effect(&app).expect("a gamescope download started");
    assert_eq!(build, crate::gamescope::build().unwrap());
    assert_eq!(proxy, "gh-proxy.com");
    assert!(app.pages.gamescope.dep.downloading);
    assert!(app.feed.status.contains("Gamescope"), "{}", app.feed.status);

    // A second press while it runs must not queue a second download.
    app.start_gamescope_install();
    let queued = app
        .effects()
        .iter()
        .filter(|effect| matches!(effect, Effect::InstallGamescope { .. }))
        .count();
    assert_eq!(queued, 1);
}

#[cfg(target_os = "linux")]
#[test]
fn gamescope_progress_then_installed_records_the_version() {
    let mut app = app();
    app.open_java();
    app.start_gamescope_install();

    app.handle_gamescope_event(crate::gamescope::Event::Progress {
        done: 2 * 1024 * 1024,
        total: 43 * 1024 * 1024,
        speed: 1024.0 * 1024.0,
    });
    assert!(app.pages.gamescope.dep.progress_text().contains("MiB/s"));
    assert!(app.feed.status.contains("Gamescope"), "{}", app.feed.status);

    app.handle_gamescope_event(crate::gamescope::Event::Installed {
        version: crate::gamescope::VERSION.to_string(),
        path: std::path::PathBuf::from("/data/dependencies/gamescope/gamescope.AppImage"),
    });
    assert!(!app.pages.gamescope.dep.downloading);
    assert_eq!(
        app.pages.gamescope.dep.installed.as_deref(),
        Some(crate::gamescope::VERSION)
    );
    assert_eq!(
        app.pages.gamescope.dep.path.as_deref(),
        Some(std::path::Path::new(
            "/data/dependencies/gamescope/gamescope.AppImage"
        ))
    );
    assert!(!app.pages.gamescope.update_available());
    assert!(app.feed.status.contains("已安装"), "{}", app.feed.status);
}

#[cfg(target_os = "linux")]
#[test]
fn the_gamescope_update_lights_up_only_for_an_older_appimage() {
    let mut app = app();
    app.open_java();
    assert!(!app.pages.gamescope.update_available());

    app.handle_gamescope_event(crate::gamescope::Event::Installed {
        version: crate::gamescope::VERSION.to_string(),
        path: std::path::PathBuf::from("/data/dependencies/gamescope/gamescope.AppImage"),
    });
    assert!(!app.pages.gamescope.update_available());

    app.handle_gamescope_event(crate::gamescope::Event::Installed {
        version: "3.16.0".to_string(),
        path: std::path::PathBuf::from("/data/dependencies/gamescope/gamescope.AppImage"),
    });
    assert!(app.pages.gamescope.update_available());
}

#[cfg(target_os = "linux")]
#[test]
fn a_failed_gamescope_download_re_enables_the_button_and_says_why() {
    let mut app = app();
    app.open_java();
    app.start_gamescope_install();
    app.handle_gamescope_event(crate::gamescope::Event::Failed("哈希不匹配".to_string()));
    assert!(
        !app.pages.gamescope.dep.downloading,
        "the card must offer a retry"
    );
    assert_eq!(
        app.pages.gamescope.dep.message.as_deref(),
        Some("哈希不匹配")
    );
    assert_eq!(app.feed.status, "Gamescope 下载失败");
    assert!(app.feed.log.iter().any(|line| line.contains("哈希不匹配")));
}

#[cfg(target_os = "linux")]
#[test]
fn a_dead_gamescope_worker_does_not_leave_the_card_disabled() {
    let mut app = app();
    app.open_java();
    app.start_gamescope_install();
    app.handle_task_gone(TaskKind::GamescopeInstall);
    assert!(!app.pages.gamescope.dep.downloading);
}

#[cfg(target_os = "linux")]
#[test]
fn refresh_gamescope_reads_the_installed_marker() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = crate::gamescope::install_dir(tmp.path());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(crate::gamescope::binary(tmp.path()), b"\x7fELF").unwrap();
    let mut app = app();
    app.set_dependencies(tmp.path().to_path_buf());
    assert!(app.pages.gamescope.dep.installed.is_none());
    assert!(app.pages.gamescope.dep.path.is_some());

    std::fs::write(dir.join("aotium-revision.txt"), crate::gamescope::VERSION).unwrap();
    app.refresh_gamescope();
    assert_eq!(
        app.pages.gamescope.dep.installed.as_deref(),
        Some(crate::gamescope::VERSION)
    );
    assert!(!app.pages.gamescope.update_available());
}

fn assert_launch_redirected(app: &mut App, expected: &str) {
    app.show_main();
    app.take_effects();
    app.start_game(crate::launch::Credentials::offline("Steve"));
    assert_eq!(app.nav.screen, Screen::Java, "missing {expected}");
    assert!(
        launch_effect(app).is_none(),
        "no launch may run while {expected} is missing"
    );
    assert!(
        app.feed.status.contains(expected),
        "status must name {expected}: {}",
        app.feed.status
    );
}

#[test]
fn launch_requires_java_tinyremapper_and_aria2() {
    let mut app = app();
    essentials_ready(&mut app);
    app.start_game(crate::launch::Credentials::offline("Steve"));
    assert!(
        launch_effect(&mut app).is_some(),
        "all essentials installed allows the launch"
    );

    let tmp = tempfile::tempdir().unwrap();
    app.set_runtimes(tmp.path().join("missing-java"));
    assert_launch_redirected(&mut app, "JDK 28");

    essentials_ready(&mut app);
    app.pages.tiny_remapper.dep.installed = None;
    app.pages.tiny_remapper.dep.path = None;
    assert_launch_redirected(&mut app, "TinyRemapper");

    essentials_ready(&mut app);
    app.pages.aria2.dep.installed = None;
    app.pages.aria2.dep.path = None;
    assert_launch_redirected(&mut app, "aria2c");
}

#[cfg(target_os = "linux")]
#[test]
fn launch_requires_gamescope_and_redirects_before_refreshing() {
    let mut app = app();
    essentials_ready(&mut app);
    app.pages.gamescope.dep.installed = None;
    app.pages.gamescope.dep.path = None;
    app.library.account = Account::Offline {
        name: "Steve".to_string(),
        copy: 0,
        file: std::path::PathBuf::from("/acc/Steve.json"),
    };

    app.request_launch();
    assert_eq!(app.nav.screen, Screen::Java);
    assert!(
        !app.effects()
            .iter()
            .any(|effect| matches!(effect, Effect::Launch { .. } | Effect::RefreshSession(_))),
        "a missing Gamescope must stop launch before token refresh: {:?}",
        app.effects()
    );
    assert!(app.feed.status.contains("Gamescope"), "{}", app.feed.status);
}
