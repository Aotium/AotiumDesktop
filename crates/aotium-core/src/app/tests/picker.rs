//! Version picker, install progress, and the AOT training trigger.

use super::*;

/// A picker whose "全部" list contains a real snapshot cycle.
fn tree_picker() -> App {
    let mut app = App::new("/mc", "/acc", vec![], vec![]);
    tiny_remapper_ready(&mut app);
    aria2_ready(&mut app);
    java_ready(&mut app);
    app.open_download();
    app.handle_install_event(InstallEvent::Versions(vec![
        remote("1.21.8", "release"),
        remote("1.21.9-pre3", "snapshot"),
        remote("1.21.9-pre2", "snapshot"),
        remote("1.21.9-pre1", "snapshot"),
        remote("1.21.7", "release"),
    ]));
    app
}

#[test]
fn the_all_view_folds_a_snapshot_cycle_into_one_row() {
    let app = tree_picker();
    let rows = &app.pages.download.rows;
    assert_eq!(rows.len(), 3, "five versions, one folded cycle: {rows:?}");
    assert!(matches!(
        rows[1].kind,
        crate::version_tree::RowKind::Group {
            first: 1,
            last: 3,
            expanded: false,
            ..
        }
    ));
    assert_eq!(
        crate::version_tree::title(&app.pages.download.all, app.pages.download.visible(), 1, 3),
        "1.21.9-pre3 ~ 1.21.9-pre1"
    );
    assert_eq!(app.pages.download.picked_version().unwrap().id, "1.21.8");
}

#[test]
fn opening_a_group_reveals_its_members_and_closing_it_collapses_them() {
    let mut app = tree_picker();
    // The folded cycle is drawn as one row at index 1.
    app.toggle_row(1);
    assert_eq!(app.pages.download.expanded.len(), 1);
    assert_eq!(app.pages.download.rows.len(), 6);

    // Toggling the header again folds it back up.
    app.toggle_row(1);
    assert!(app.pages.download.expanded.is_empty());
    assert_eq!(app.pages.download.rows.len(), 3);

    // A plain release has no children, so toggling it changes nothing.
    let before = app.pages.download.rows.clone();
    app.toggle_row(0);
    assert_eq!(app.pages.download.rows, before, "a release has no children");
}

#[test]
fn other_filters_and_a_search_keep_every_version_on_its_own_row() {
    let mut app = tree_picker();
    app.set_download_filter(VersionFilter::Release);
    assert_eq!(app.pages.download.filter, VersionFilter::Release);
    assert_eq!(app.pages.download.rows.len(), app.pages.download.matched());
    assert!(app
        .pages
        .download
        .rows
        .iter()
        .all(|row| matches!(row.kind, crate::version_tree::RowKind::Version(_))));

    // Back to "全部", then search: a folded group would hide the match.
    app.set_download_filter(VersionFilter::All);
    assert_eq!(app.pages.download.filter, VersionFilter::All);
    app.set_download_query("pre2");
    assert_eq!(app.pages.download.matched(), 1);
    assert_eq!(app.pages.download.rows.len(), 1, "the match is its own row");
    assert_eq!(
        app.pages.download.picked_version().unwrap().id,
        "1.21.9-pre2"
    );
}

#[test]
fn installing_from_a_folded_group_installs_its_newest_member() {
    let mut app = tree_picker();
    app.pages.download.picked = 1;
    app.pages.download.refresh_loaders();
    app.start_install();
    let (version, _) = install_effect(&app).expect("an install started");
    assert_eq!(version, "1.21.9-pre3");
}

#[test]
fn uninstall_plan_only_exists_while_a_confirmation_is_pending() {
    let mut app = app();
    // Selecting a version is not a question; a front-end that draws a dialog
    // whenever a plan exists would show it on every frame.
    assert!(app.uninstall_plan().is_none());

    app.request_uninstall();
    let (dir, dependents, _) = app.uninstall_plan().expect("a pending question has a plan");
    assert_eq!(dir, "a");
    assert!(dependents.is_empty());

    app.cancel_uninstall();
    assert!(app.uninstall_plan().is_none());
}

#[test]
fn opening_the_picker_asks_for_the_version_list() {
    let mut app = App::new("/mc", "/acc", vec![], vec![]);
    tiny_remapper_ready(&mut app);
    aria2_ready(&mut app);
    java_ready(&mut app);
    app.open_download();
    assert_eq!(app.nav.screen, Screen::Download);
    assert_eq!(app.pages.download.stage, DownloadStage::LoadingVersions);
    assert!(has_fetch_versions(&app));
}

#[test]
fn the_download_page_is_closed_until_java_is_installed() {
    // A version installed without the JDK that runs it is a profile that cannot
    // start, so the picker never opens: the click lands on the dependency page,
    // where the fix is.
    let mut app = App::new("/mc", "/acc", vec![], vec![]);
    aria2_ready(&mut app);
    app.open_download();

    assert_eq!(app.nav.screen, Screen::Java, "the fix is one page over");
    assert_eq!(app.pages.download.stage, DownloadStage::Unavailable);
    assert!(
        app.pages
            .download
            .blocked
            .as_ref()
            .is_some_and(|blocked| blocked.on == BlockedOn::Java),
        "{:?}",
        app.pages.download.blocked
    );
    assert!(app.feed.status.contains("JDK 28"), "{}", app.feed.status);
    assert!(app.pages.download.all.is_empty());
    assert!(!has_fetch_versions(&app));

    // Having the engine is not enough, and the 安装 button cannot bypass it.
    app.start_install();
    assert!(!app.machine.install_running);
    assert_eq!(app.pages.download.stage, DownloadStage::Unavailable);
}

#[test]
fn the_download_page_is_closed_until_tinyremapper_is_installed() {
    // A downloaded jar has to be rewritten before it lands; without the tool
    // there is nothing the picker could install.
    let mut app = App::new("/mc", "/acc", vec![], vec![]);
    java_ready(&mut app);
    aria2_ready(&mut app);
    app.open_download();

    assert_eq!(app.nav.screen, Screen::Java, "the fix is one page over");
    assert_eq!(app.pages.download.stage, DownloadStage::Unavailable);
    assert!(
        app.pages
            .download
            .blocked
            .as_ref()
            .is_some_and(|blocked| blocked.on == BlockedOn::TinyRemapper),
        "{:?}",
        app.pages.download.blocked
    );
    assert!(
        app.feed.status.contains("TinyRemapper"),
        "{}",
        app.feed.status
    );
    assert!(!has_fetch_versions(&app));

    app.start_install();
    assert!(!app.machine.install_running);
}

#[test]
fn a_leftover_jre_does_not_open_the_download_page() {
    let mut app = App::new("/mc", "/acc", vec![], vec![]);
    aria2_ready(&mut app);
    let runtimes = std::env::temp_dir().join("aotium-test-jre-only");
    write_runtime(&runtimes, "28+23-ea-beta", false);
    app.set_runtimes(runtimes);

    app.open_download();
    assert_eq!(app.nav.screen, Screen::Java);
    assert_eq!(app.pages.download.stage, DownloadStage::Unavailable);
}

#[test]
fn installing_java_reopens_a_page_that_was_blocked() {
    let mut app = App::new("/mc", "/acc", vec![], vec![]);
    aria2_ready(&mut app);
    app.open_download();
    assert_eq!(app.pages.download.stage, DownloadStage::Unavailable);

    // A list can already be here (fetched before the runtime went away); the
    // blocked stage must not hide it once the JDK is back.
    app.handle_install_event(InstallEvent::Versions(vec![remote("1.20.1", "release")]));
    app.pages.download.stage = DownloadStage::Unavailable;
    java_ready(&mut app);
    // Opening the Java page re-probes the dependency directory; the fixture's
    // fake jar and binary are not on disk, so put both back the way a real
    // install would.
    tiny_remapper_ready(&mut app);
    aria2_ready(&mut app);
    app.open_download();

    assert_eq!(app.nav.screen, Screen::Download);
    assert_eq!(app.pages.download.stage, DownloadStage::Picking);
    assert!(app.pages.download.blocked.is_none());
    assert!(!has_fetch_versions(&app), "the list on disk is reused");
}

#[test]
fn the_download_list_stays_shut_without_the_engine() {
    // Every install is one `aria2c` run, so without the binary the page has
    // nothing to offer — the Modrinth page's rule for a non-Fabric instance.
    let mut app = App::new("/mc", "/acc", vec![], vec![]);
    tiny_remapper_ready(&mut app);
    java_ready(&mut app);
    app.open_download();
    assert_eq!(app.nav.screen, Screen::Download);
    assert_eq!(app.pages.download.stage, DownloadStage::Unavailable);
    assert!(
        app.pages
            .download
            .blocked
            .as_ref()
            .is_some_and(|blocked| blocked.reason.contains("aria2")),
        "{:?}",
        app.pages.download.blocked
    );
    // There is no list to fill, so there is nothing to fetch.
    assert!(app.pages.download.all.is_empty());
    assert!(!has_fetch_versions(&app));

    // The button the page used to offer cannot start anything either.
    app.start_install();
    assert!(!app.machine.install_running);
    assert_eq!(app.pages.download.stage, DownloadStage::Unavailable);

    // With the engine installed, the same call lands on the picker.
    aria2_ready(&mut app);
    app.open_download();
    assert!(app.pages.download.blocked.is_none());
    assert_eq!(app.pages.download.stage, DownloadStage::LoadingVersions);
    assert!(has_fetch_versions(&app));
}

#[test]
fn the_version_list_arrives_and_loaders_are_filtered_per_version() {
    let mut app = downloader();
    assert_eq!(app.pages.download.stage, DownloadStage::Picking);
    assert_eq!(app.pages.download.matched(), 2);
    // 1.20.1: vanilla and Fabric.
    assert!(app.pages.download.loaders.contains(&Loader::Fabric));
    assert!(app.pages.download.loaders.contains(&Loader::None));

    // Move to 1.8.9: Fabric does not exist before 1.14, so only vanilla remains.
    app.pages.download.picked = 1;
    app.pages.download.refresh_loaders();
    assert_eq!(app.pages.download.picked, 1);
    assert!(!app.pages.download.loaders.contains(&Loader::Fabric));
    assert_eq!(app.pages.download.loaders, vec![Loader::None]);
}

/// Versions from before Fabric existed must not offer it, whether their id is
/// release-style (`1.8.9`), a beta/alpha (`b1.8.1`, `rd-113211`) or an old
/// snapshot (`13w01a`). The last three are not parseable as `major.minor`, and
/// mdt's own loader check read every such id as a modern version.
#[test]
fn old_betas_and_old_snapshots_never_offer_fabric() {
    let mut app = App::new("/mc", "/acc", vec![], vec![]);
    tiny_remapper_ready(&mut app);
    aria2_ready(&mut app);
    java_ready(&mut app);
    app.open_download();
    app.handle_install_event(InstallEvent::Versions(vec![
        remote("b1.8.1", "old_beta"),
        remote("rd-113211", "old_alpha"),
        remote("13w01a", "snapshot"),
        remote("1.8.9", "release"),
        remote("18w43a", "snapshot"),
        remote("18w43b", "snapshot"),
        remote("25w46a", "snapshot"),
        remote("1.20.1", "release"),
    ]));

    for (id, expected) in [
        ("b1.8.1", false),
        ("rd-113211", false),
        ("13w01a", false),
        ("1.8.9", false),
        ("18w43a", false),
        ("18w43b", true),
        ("25w46a", true),
        ("1.20.1", true),
    ] {
        let picked = app
            .pages
            .download
            .versions()
            .position(|version| version.id == id)
            .expect("in the list");
        app.pages.download.picked = picked;
        app.pages.download.refresh_loaders();
        assert_eq!(
            app.pages.download.loaders.contains(&Loader::Fabric),
            expected,
            "Fabric for {id}"
        );
    }
}

/// A frame drawn before the loader filter ran is still a frame; the install
/// button must not carry its stale Fabric selection into a beta.
#[test]
fn a_stale_selection_cannot_install_fabric_on_a_beta() {
    let mut app = App::new("/mc", "/acc", vec![], vec![]);
    tiny_remapper_ready(&mut app);
    aria2_ready(&mut app);
    java_ready(&mut app);
    app.open_download();
    app.handle_install_event(InstallEvent::Versions(vec![remote("b1.8.1", "old_beta")]));
    // What the frame held before the filter ran for this version.
    app.pages.download.loaders = vec![Loader::None, Loader::Fabric];
    app.pages.download.loader_pick = 1;
    app.start_install();
    assert_eq!(
        install_effect(&app),
        Some(("b1.8.1".to_string(), Loader::None))
    );
}

/// An old version offers exactly two rows: vanilla, and Ornithe with the
/// Standard Libraries. Fabric never appears there, because Fabric has no
/// intermediary for it.
#[test]
fn an_old_version_offers_vanilla_and_ornithe() {
    let _guard = crate::ornithe::test_guard();
    crate::ornithe::mark_supported(&["1.8.9"]);
    let mut app = downloader();
    let old = app
        .pages
        .download
        .versions()
        .position(|version| version.id == "1.8.9")
        .expect("1.8.9 in the list");
    app.pages.download.picked = old;
    app.pages.download.refresh_loaders();
    assert_eq!(
        app.pages.download.loaders,
        vec![Loader::None, Loader::Ornithe],
        "only the loaders that exist for this version are offered"
    );
    assert_eq!(Loader::Ornithe.display_label(), "Ornithe & OSL");

    let ornithe = app
        .pages
        .download
        .loaders
        .iter()
        .position(|loader| *loader == Loader::Ornithe)
        .expect("ornithe listed for 1.8.9");
    app.pages.download.loader_pick = ornithe;
    app.start_install();
    assert_eq!(
        install_effect(&app),
        Some(("1.8.9".to_string(), Loader::Ornithe))
    );
    crate::ornithe::mark_supported(&[]);
}

fn mixed_picker() -> App {
    let mut app = App::new("/mc", "/acc", vec![], vec![]);
    tiny_remapper_ready(&mut app);
    aria2_ready(&mut app);
    java_ready(&mut app);
    app.open_download();
    app.handle_install_event(InstallEvent::Versions(vec![
        remote("1.20.1", "release"),
        remote("1.19.2", "release"),
        remote("23w31a", "snapshot"),
        remote("a1.2.6", "old_alpha"),
    ]));
    app
}

#[test]
fn typing_in_the_search_box_filters_the_versions() {
    let mut app = mixed_picker();
    type_search(&mut app, "1.19");
    assert_eq!(
        app.pages.download.all.len(),
        4,
        "the mirror list is untouched"
    );
    assert_eq!(app.pages.download.matched(), 1);
    assert_eq!(app.pages.download.picked_version().unwrap().id, "1.19.2");
}

#[test]
fn the_search_is_case_insensitive_and_matches_inside_the_id() {
    let mut app = mixed_picker();
    type_search(&mut app, "w31");
    assert_eq!(app.pages.download.picked_version().unwrap().id, "23w31a");
}

#[test]
fn the_filter_buttons_pick_each_kind() {
    let mut app = mixed_picker();
    assert_eq!(app.pages.download.matched(), 4);

    app.set_download_filter(VersionFilter::Release);
    assert_eq!(app.pages.download.filter, VersionFilter::Release);
    assert_eq!(app.config.settings.download_filter, VersionFilter::Release);
    assert_eq!(app.pages.download.matched(), 2);
    assert!(app
        .pages
        .download
        .versions()
        .all(|v| v.kind == crate::version::VersionKind::Release));

    app.set_download_filter(VersionFilter::Snapshot);
    assert_eq!(app.pages.download.filter, VersionFilter::Snapshot);
    assert_eq!(app.pages.download.picked_version().unwrap().id, "23w31a");

    app.set_download_filter(VersionFilter::Old);
    assert_eq!(app.pages.download.filter, VersionFilter::Old);
    assert_eq!(app.pages.download.picked_version().unwrap().id, "a1.2.6");

    app.set_download_filter(VersionFilter::All);
    assert_eq!(app.pages.download.filter, VersionFilter::All);
    assert_eq!(app.config.settings.download_filter, VersionFilter::All);
    assert_eq!(app.pages.download.matched(), 4);
}

#[test]
fn filtering_keeps_the_picked_version_when_it_survives() {
    let mut app = mixed_picker();
    app.pages.download.picked = 1;
    assert_eq!(app.pages.download.picked_version().unwrap().id, "1.19.2");

    type_search(&mut app, "1.19");
    assert_eq!(
        app.pages.download.picked_version().unwrap().id,
        "1.19.2",
        "the same version stays picked, at its new index"
    );
    assert_eq!(app.pages.download.picked, 0);

    // Clearing the search restores the full list and re-finds it.
    app.set_download_query("");
    assert_eq!(app.pages.download.matched(), 4);
    assert_eq!(app.pages.download.picked, 1);
}

#[test]
fn filtering_rebuilds_the_loader_list() {
    let mut app = mixed_picker();
    type_search(&mut app, "1.20");
    assert!(app.pages.download.loaders.contains(&Loader::Fabric));
    // Nothing left to pick: the loader list collapses to vanilla.
    app.set_download_query("1.20x");
    assert!(app.pages.download.matched() == 0);
    assert_eq!(app.pages.download.loaders, vec![Loader::None]);
}

#[test]
fn enter_with_no_match_does_not_start_an_install() {
    let mut app = mixed_picker();
    type_search(&mut app, "zzz");
    assert!(app.pages.download.matched() == 0);
    app.start_install();
    assert!(install_effect(&app).is_none());
    assert_eq!(app.nav.screen, Screen::Download);
}

#[test]
fn the_source_button_toggles_between_the_two_mirrors() {
    let mut app = downloader();
    assert_eq!(
        app.env.source,
        crate::install::Source::Mojang,
        "the default source"
    );
    assert_eq!(app.source_label(), "官方源");

    app.toggle_source();
    assert_eq!(app.env.source, crate::install::Source::Bmclapi);
    assert_eq!(app.source_label(), "BMCLAPI");
    assert!(app
        .feed
        .log
        .iter()
        .any(|line| line.contains("下载源：BMCLAPI")));

    app.toggle_source();
    assert_eq!(
        app.env.source,
        crate::install::Source::Mojang,
        "the switch is a two-way toggle"
    );
}

#[test]
fn enter_starts_the_install_and_switches_to_the_progress_screen() {
    let mut app = downloader();
    app.start_install();
    assert_eq!(app.nav.screen, Screen::Download);
    assert_eq!(app.pages.download.stage, DownloadStage::Installing);
    assert_eq!(
        install_effect(&app),
        Some(("1.20.1".to_string(), Loader::None))
    );
}

#[test]
fn finishing_reports_the_version_and_closing_returns_to_the_picker() {
    let mut app = downloader();
    app.start_install();
    app.handle_install_event(InstallEvent::Finished {
        version: "1.20.1".to_string(),
        loader: Some("Fabric 0.16.0".to_string()),
        bytes: 0,
    });
    assert_eq!(app.pages.download.stage, DownloadStage::Done);
    assert_eq!(
        app.pages.download.installed,
        Some(("1.20.1".to_string(), Some("Fabric 0.16.0".to_string())))
    );

    app.close_download();
    app.reload();
    assert_eq!(app.nav.screen, Screen::Main);
}

#[test]
fn finishing_reports_elapsed_time_and_average_download_speed() {
    let mut app = downloader();
    app.start_install();
    // Four seconds from confirmation, eight MiB actually transferred.
    app.pages.download.started =
        Some(std::time::Instant::now() - std::time::Duration::from_secs(4));
    app.handle_install_event(InstallEvent::Finished {
        version: "1.20.1".to_string(),
        loader: Some("Fabric 0.16.0".to_string()),
        bytes: 8 * 1024 * 1024,
    });

    let summary = app
        .pages
        .download
        .summary
        .as_ref()
        .expect("a summary on finish");
    assert_eq!(summary.bytes, 8 * 1024 * 1024);
    assert!(summary.elapsed >= std::time::Duration::from_secs(4));
    // 8 MiB / ~4 s = ~2 MiB/s.
    assert!(summary.average_bytes_per_sec() > 1_500_000, "{summary:?}");
    let text = summary.text();
    assert!(text.contains("用时"), "{text}");
    assert!(text.contains("共 8.0 MiB"), "{text}");
    assert!(text.contains("平均"), "{text}");
    assert!(text.contains("/s"), "{text}");
    assert!(app.feed.status.contains("平均"), "{}", app.feed.status);
}

#[test]
fn a_summary_without_bytes_reports_zeros_instead_of_dividing_by_time() {
    let summary = InstallSummary {
        elapsed: std::time::Duration::from_millis(2500),
        bytes: 0,
    };
    assert_eq!(summary.average_bytes_per_sec(), 0);
    let text = summary.text();
    assert!(text.contains("用时 2.5 秒"), "{text}");
    assert!(text.contains("共 0 B"), "{text}");
    assert!(text.contains("平均 0 B/s"), "{text}");
}

#[test]
fn installing_never_trains_aot_behind_the_players_back() {
    let mut app = downloader();
    app.handle_install_event(InstallEvent::Finished {
        version: "26.3".to_string(),
        loader: None,
        bytes: 0,
    });
    assert_eq!(app.pages.download.stage, DownloadStage::Done);
    assert!(
        !app.effects()
            .iter()
            .any(|effect| matches!(effect, Effect::TrainAot { .. })),
        "training is voluntary: the install ends at Done and nothing else"
    );
    assert!(app.pages.aot.training.is_none());
}

#[test]
fn opening_the_picker_does_not_reset_a_running_install() {
    let mut app = downloader();
    app.machine.install_running = true;
    app.pages.download.stage = DownloadStage::Installing;
    app.take_effects();
    app.open_download();
    assert_eq!(app.pages.download.stage, DownloadStage::Installing);
    assert!(
        !has_fetch_versions(&app),
        "a running install must not be replaced by a version-list request"
    );
    app.start_install();
    assert_eq!(
        app.effects()
            .iter()
            .filter(|effect| matches!(effect, Effect::Install { .. }))
            .count(),
        0,
        "a second install must be refused"
    );
}

#[test]
fn aot_progress_and_completion_land_on_the_main_screen() {
    let mut app = downloader();
    app.handle_install_event(InstallEvent::Finished {
        version: "26.3".to_string(),
        loader: None,
        bytes: 0,
    });
    app.library.all_versions = vec![version("26.3")];
    app.clamp_selection();
    app.library.selected = 0;
    app.take_effects();
    app.start_aot_training();
    assert_eq!(app.pages.aot.training.as_deref(), Some("26.3"));
    assert!(matches!(
        app.effects().last(),
        Some(Effect::TrainAot { dir, .. }) if dir == "26.3"
    ));

    app.handle_aot_event(crate::aot::Event::Progress {
        version: "26.3".to_string(),
        loaded: 100,
        total: 200,
    });
    assert_eq!(app.pages.aot.loaded, 100);
    assert_eq!(app.pages.aot.total, 200);
    assert_eq!(app.feed.status, "AOT 训练：100 / 200 个类");

    app.handle_aot_event(crate::aot::Event::Menu {
        version: "26.3".to_string(),
        loaded: 150,
        total: 200,
    });
    assert!(app.pages.aot.playing);
    assert!(
        app.feed.status.contains("退出游戏"),
        "the player has to be told the run ends when they quit: {}",
        app.feed.status
    );
    // Progress keeps arriving while the game runs; it must not bury the ask.
    app.handle_aot_event(crate::aot::Event::Progress {
        version: "26.3".to_string(),
        loaded: 180,
        total: 200,
    });
    assert!(app.feed.status.contains("退出游戏"), "{}", app.feed.status);

    app.handle_aot_event(crate::aot::Event::Assembling {
        version: "26.3".to_string(),
        elapsed_secs: 0,
    });
    assert!(app.pages.aot.assembling);
    assert!(app.feed.status.contains("组装"), "{}", app.feed.status);
    // A late class-count report must not bury the assembly status.
    app.handle_aot_event(crate::aot::Event::Progress {
        version: "26.3".to_string(),
        loaded: 185,
        total: 200,
    });
    assert!(app.feed.status.contains("组装"), "{}", app.feed.status);

    app.handle_aot_event(crate::aot::Event::Finished {
        version: "26.3".to_string(),
        loaded: 190,
        total: 200,
        code_entries: 470,
        java_major: 28,
        java_version: "28+23-ea-beta".to_string(),
    });
    assert!(!app.pages.aot.assembling);
    assert!(!app.pages.aot.playing);
    assert!(app.pages.aot.training.is_none());
    assert!(
        app.pages
            .aot
            .note
            .as_deref()
            .unwrap()
            .contains("AOT 缓存已生成"),
        "{:?}",
        app.pages.aot.note
    );
    assert!(
        app.pages
            .aot
            .note
            .as_deref()
            .unwrap()
            .contains("470 段编译代码"),
        "a cache with compiled code must say so: {:?}",
        app.pages.aot.note
    );
}

#[test]
fn loader_versions_can_be_trained_too() {
    let mut loader = version("1.8.9-forge-11.15.0.1656");
    loader.loader = true;
    let mut app = App::new("/mc", "/acc", vec![loader], Vec::new());
    app.start_aot_training();
    assert_eq!(
        app.pages.aot.training.as_deref(),
        Some("1.8.9-forge-11.15.0.1656")
    );
    assert!(
        app.effects()
            .iter()
            .any(|effect| matches!(effect, Effect::TrainAot { dir, .. } if dir == "1.8.9-forge-11.15.0.1656")),
        "a loader install gets a cache for the classes the app loader can see"
    );
}

#[test]
fn a_launchwrapper_version_can_be_trained_too() {
    let mut old = version("1.5.2");
    old.java = Some(8);
    old.main_class = Some(crate::launch::LAUNCHWRAPPER.to_string());
    let mut app = App::new("/mc", "/acc", vec![old], Vec::new());
    app.start_aot_training();
    assert_eq!(app.pages.aot.training.as_deref(), Some("1.5.2"));
    assert!(
        app.effects()
            .iter()
            .any(|effect| matches!(effect, Effect::TrainAot { dir, .. } if dir == "1.5.2")),
        "the agent keeps these versions archivable"
    );
}

#[test]
fn a_second_training_run_is_refused_while_one_is_in_flight() {
    let mut app = App::new("/mc", "/acc", vec![version("1.8.9")], Vec::new());
    app.start_aot_training();
    app.take_effects();
    app.start_aot_training();
    assert_eq!(app.feed.status, "已有 AOT 训练在进行");
    assert!(!app
        .effects()
        .iter()
        .any(|effect| matches!(effect, Effect::TrainAot { .. })));
}

#[test]
fn a_failure_is_shown_and_can_be_dismissed() {
    let mut app = downloader();
    app.start_install();
    app.handle_install_event(InstallEvent::Failed("镜像超时".to_string()));
    assert_eq!(app.pages.download.stage, DownloadStage::Failed);
    assert_eq!(app.pages.download.error.as_deref(), Some("镜像超时"));
    assert!(app.feed.log.iter().any(|line| line.contains("镜像超时")));

    app.close_download();
    assert_eq!(app.nav.screen, Screen::Main);
}

#[test]
fn leaving_the_page_while_installing_keeps_the_download_running() {
    let mut app = downloader();
    app.start_install();
    app.show_main();
    assert_eq!(app.nav.screen, Screen::Main);
    assert_eq!(
        app.pages.download.stage,
        DownloadStage::Installing,
        "the worker keeps going; only the screen was left"
    );
}

/// Every Fabric install carries Fabric API; there is no switch to turn it off.
#[test]
fn a_fabric_install_always_carries_fabric_api() {
    let mut app = downloader();
    let fabric = app
        .pages
        .download
        .loaders
        .iter()
        .position(|l| *l == Loader::Fabric)
        .expect("fabric listed for 1.20.1");
    app.pages.download.loader_pick = fabric;
    // The row names both halves of the install, because there is no way to
    // install the loader without the API.
    assert_eq!(Loader::Fabric.display_label(), "Fabric Loader & API");

    app.start_install();
    assert_eq!(
        install_effect(&app),
        Some(("1.20.1".to_string(), Loader::Fabric))
    );
}

/// The launcher never puts a Fabric mod into a vanilla install.
#[test]
fn a_vanilla_install_never_carries_fabric_api() {
    let mut app = downloader();
    assert_eq!(app.pages.download.picked_loader(), Loader::None);

    app.start_install();
    assert_eq!(
        install_effect(&app),
        Some(("1.20.1".to_string(), Loader::None))
    );
}

#[test]
fn a_launch_is_refused_while_a_training_run_owns_the_version_directory() {
    let mut app = App::new("/mc", "/acc", vec![version("26.3")], Vec::new());
    app.start_aot_training();
    app.take_effects();

    app.request_launch();
    assert!(
        app.feed.status.contains("AOT 训练正在进行"),
        "{}",
        app.feed.status
    );
    assert!(
        !app.effects()
            .iter()
            .any(|effect| matches!(effect, Effect::Launch { .. } | Effect::RefreshSession(_))),
        "nothing may be launched or refreshed during training: {:?}",
        app.effects()
    );

    // The same guard covers the paths that call `start_game` directly.
    app.start_game(crate::launch::Credentials::offline("Steve"));
    assert!(
        !app.effects()
            .iter()
            .any(|effect| matches!(effect, Effect::Launch { .. })),
        "a direct start is refused too: {:?}",
        app.effects()
    );
}
