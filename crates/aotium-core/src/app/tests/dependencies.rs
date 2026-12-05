//! The aria2, TinyRemapper and Arthas cards on the 依赖 page: probing,
//! downloading, reporting.

use super::*;

#[test]
fn opening_the_page_reports_the_pinned_build_and_no_install() {
    let mut app = app();
    app.open_java();
    assert_eq!(app.screen, Screen::Java);
    // This machine has a pinned build, and nothing has been downloaded yet.
    assert_eq!(app.aria2.build, crate::aria2::build());
    assert!(app.aria2.installed.is_none());
    assert!(!app.aria2.downloading);
    assert!(aria2_effect(&app).is_none());
}

#[test]
fn the_card_downloads_the_pinned_build_with_the_configured_proxy() {
    let mut app = app();
    app.open_java();
    app.settings.github_proxy = "gh-proxy.com".to_string();

    app.start_aria2_install();
    let (build, proxy) = aria2_effect(&app).expect("a download started");
    assert_eq!(
        build,
        crate::aria2::build().expect("a build for this platform")
    );
    assert_eq!(proxy, "gh-proxy.com");
    assert!(app.aria2.downloading);
    assert!(app.status.contains("aria2"), "{}", app.status);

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
    assert!(app.aria2.progress_text().contains("MiB/s"));
    assert!(app.status.contains("aria2"), "{}", app.status);

    app.handle_aria2_event(crate::aria2::Event::Installed {
        version: crate::aria2::VERSION.to_string(),
        path: std::path::PathBuf::from("/data/依赖/aria2/aria2c"),
    });
    assert!(!app.aria2.downloading);
    assert_eq!(app.aria2.installed.as_deref(), Some(crate::aria2::VERSION));
    assert_eq!(
        app.aria2.path.as_deref(),
        Some(std::path::Path::new("/data/依赖/aria2/aria2c"))
    );
    assert!(app.status.contains("已安装"), "{}", app.status);
}

#[test]
fn the_update_button_lights_up_only_for_an_older_binary() {
    let mut app = app();
    app.open_java();

    // Nothing installed: a download, not an update.
    assert!(!app.aria2.update_available());

    app.handle_aria2_event(crate::aria2::Event::Installed {
        version: crate::aria2::VERSION.to_string(),
        path: std::path::PathBuf::from("/data/依赖/aria2/aria2c"),
    });
    assert!(!app.aria2.update_available(), "the pinned build is current");

    app.handle_aria2_event(crate::aria2::Event::Installed {
        version: "1.36.0".to_string(),
        path: std::path::PathBuf::from("/data/依赖/aria2/aria2c"),
    });
    assert!(
        app.aria2.update_available(),
        "an older binary can be updated"
    );
}

#[test]
fn a_failed_download_re_enables_the_button_and_says_why() {
    let mut app = app();
    app.open_java();
    app.start_aria2_install();
    app.handle_aria2_event(crate::aria2::Event::Failed("哈希不匹配".to_string()));
    assert!(!app.aria2.downloading, "the card must offer a retry");
    assert_eq!(app.aria2.message.as_deref(), Some("哈希不匹配"));
    assert_eq!(app.status, "aria2 下载失败");
    assert!(app.log.iter().any(|line| line.contains("哈希不匹配")));
}

#[test]
fn a_dead_worker_does_not_leave_the_card_disabled() {
    let mut app = app();
    app.open_java();
    app.start_aria2_install();
    app.handle_task_gone(TaskKind::Aria2Install);
    assert!(!app.aria2.downloading);
}

#[test]
fn the_tiny_remapper_card_starts_with_nothing_installed() {
    let mut app = app();
    app.open_java();
    assert!(app.tiny_remapper.installed.is_none());
    assert!(app.tiny_remapper.path.is_none());
    assert!(!app.tiny_remapper.downloading);
    assert!(!app.tiny_remapper_ready());
    assert!(!tiny_remapper_effect(&app));
}

#[test]
fn the_tiny_remapper_card_downloads_the_pinned_jar_once() {
    let mut app = app();
    app.open_java();
    app.start_tiny_remapper_install();
    assert!(tiny_remapper_effect(&app));
    assert!(app.tiny_remapper.downloading);
    assert!(app.status.contains("TinyRemapper"), "{}", app.status);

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
    assert!(app.tiny_remapper.progress_text().contains("KiB/s"));
    assert!(app.status.contains("TinyRemapper"), "{}", app.status);

    app.handle_tiny_remapper_event(crate::tinyremapper::Event::Installed {
        version: crate::tinyremapper::VERSION.to_string(),
        path: std::path::PathBuf::from("/data/依赖/tiny-remapper/tiny-remapper.jar"),
    });
    assert!(!app.tiny_remapper.downloading);
    assert_eq!(
        app.tiny_remapper.installed.as_deref(),
        Some(crate::tinyremapper::VERSION)
    );
    assert!(app.tiny_remapper_ready());
    assert!(app.status.contains("已安装"), "{}", app.status);
}

#[test]
fn the_tiny_remapper_update_lights_up_only_for_an_older_jar() {
    let mut app = app();
    app.open_java();
    assert!(!app.tiny_remapper.update_available());

    app.handle_tiny_remapper_event(crate::tinyremapper::Event::Installed {
        version: crate::tinyremapper::VERSION.to_string(),
        path: std::path::PathBuf::from("/data/依赖/tiny-remapper/tiny-remapper.jar"),
    });
    assert!(
        !app.tiny_remapper.update_available(),
        "the pinned jar is current"
    );

    app.handle_tiny_remapper_event(crate::tinyremapper::Event::Installed {
        version: "0.14.1".to_string(),
        path: std::path::PathBuf::from("/data/依赖/tiny-remapper/tiny-remapper.jar"),
    });
    assert!(app.tiny_remapper.update_available());
}

#[test]
fn a_failed_tiny_remapper_download_re_enables_the_button_and_says_why() {
    let mut app = app();
    app.open_java();
    app.start_tiny_remapper_install();
    app.handle_tiny_remapper_event(crate::tinyremapper::Event::Failed("哈希不匹配".to_string()));
    assert!(
        !app.tiny_remapper.downloading,
        "the card must offer a retry"
    );
    assert_eq!(app.tiny_remapper.message.as_deref(), Some("哈希不匹配"));
    assert_eq!(app.status, "TinyRemapper 下载失败");
    assert!(app.log.iter().any(|line| line.contains("哈希不匹配")));
}

#[test]
fn a_dead_tiny_remapper_worker_does_not_leave_the_card_disabled() {
    let mut app = app();
    app.open_java();
    app.start_tiny_remapper_install();
    app.handle_task_gone(TaskKind::TinyRemapperInstall);
    assert!(!app.tiny_remapper.downloading);
}

#[test]
fn the_arthas_card_starts_with_nothing_installed() {
    let mut app = app();
    app.open_java();
    assert!(app.arthas.installed.is_none());
    assert!(app.arthas.path.is_none());
    assert!(!app.arthas.downloading);
    assert!(!app.arthas.update_available());
    assert_eq!(arthas_effect(&app), None);
}

#[test]
fn arthas_downloads_the_pinned_release_through_the_configured_proxy() {
    let mut app = app();
    app.open_java();
    app.settings.github_proxy = "gh-proxy.com".to_string();

    app.start_arthas_install();
    assert_eq!(arthas_effect(&app).as_deref(), Some("gh-proxy.com"));
    assert!(app.arthas.downloading);
    assert!(app.status.contains("Arthas"), "{}", app.status);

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
fn arthas_progress_then_installed_records_the_revision() {
    let mut app = app();
    app.open_java();
    app.start_arthas_install();

    app.handle_arthas_install_event(crate::arthas::InstallEvent::Progress {
        done: 2 * 1024 * 1024,
        total: 17 * 1024 * 1024,
        speed: 1024.0 * 1024.0,
    });
    assert!(app.arthas.progress_text().contains("MiB/s"));
    assert!(app.status.contains("Arthas"), "{}", app.status);

    app.handle_arthas_install_event(crate::arthas::InstallEvent::Installed {
        version: crate::arthas::REVISION.to_string(),
        path: std::path::PathBuf::from("/data/依赖/arthas"),
    });
    assert!(!app.arthas.downloading);
    assert_eq!(
        app.arthas.installed.as_deref(),
        Some(crate::arthas::REVISION)
    );
    assert!(!app.arthas.update_available());
    assert!(app.status.contains("已安装"), "{}", app.status);
}

#[test]
fn the_arthas_update_lights_up_for_an_older_revision() {
    let mut app = app();
    app.open_java();
    app.handle_arthas_install_event(crate::arthas::InstallEvent::Installed {
        version: "4.3.6-aotium.0".to_string(),
        path: std::path::PathBuf::from("/data/依赖/arthas"),
    });
    assert!(app.arthas.update_available());
}

#[test]
fn a_failed_arthas_download_re_enables_the_button_and_says_why() {
    let mut app = app();
    app.open_java();
    app.start_arthas_install();
    app.handle_arthas_install_event(crate::arthas::InstallEvent::Failed(
        "哈希不匹配".to_string(),
    ));
    assert!(!app.arthas.downloading, "the card must offer a retry");
    assert_eq!(app.arthas.message.as_deref(), Some("哈希不匹配"));
    assert_eq!(app.status, "Arthas 下载失败");
    assert!(app.log.iter().any(|line| line.contains("哈希不匹配")));
}

#[test]
fn a_dead_arthas_worker_does_not_leave_the_card_disabled() {
    let mut app = app();
    app.open_java();
    app.start_arthas_install();
    app.handle_task_gone(TaskKind::ArthasInstall);
    assert!(!app.arthas.downloading);
}
