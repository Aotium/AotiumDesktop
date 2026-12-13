//! Switching sidebar pages must preserve each page's own state.

use super::music::{music_app, music_home};
use super::*;

#[test]
fn leaving_and_returning_keeps_the_download_picker_where_it_was() {
    let mut app = downloader();
    app.set_download_filter(VersionFilter::Release);
    type_search(&mut app, "1.20");
    let picked = app.pages.download.picked;
    assert_eq!(app.pages.download.filter, VersionFilter::Release);

    app.show_main();
    app.take_effects();
    app.open_download();

    assert_eq!(app.nav.screen, Screen::Download);
    assert_eq!(app.pages.download.query, "1.20");
    assert_eq!(app.pages.download.filter, VersionFilter::Release);
    assert_eq!(app.pages.download.picked, picked);
    assert_eq!(app.pages.download.stage, DownloadStage::Picking);
    assert!(!has_fetch_versions(&app), "the list is not requested again");
}

#[test]
fn leaving_and_returning_shows_a_running_install_and_its_log() {
    let mut app = downloader();
    app.start_install();
    app.handle_install_event(InstallEvent::Log(
        "libraries/com/example/a-1.0.jar".to_string(),
    ));

    app.show_main();
    app.open_download();

    assert_eq!(app.nav.screen, Screen::Download);
    assert!(app.machine.install_running);
    assert_eq!(app.pages.download.stage, DownloadStage::Installing);
    assert!(
        app.feed.log.iter().any(|line| line.contains("a-1.0.jar")),
        "the aria2 line survives the screen switch"
    );
}

#[test]
fn leaving_and_returning_keeps_the_music_transport_and_cursor() {
    let root = music_home();
    let mut app = music_app(root.path());
    app.open_music();
    app.pages.music.focus = MusicFocus::Tracks;
    app.pages.music.cursor = 1;
    let title = app
        .pages
        .music
        .selected_track()
        .map(|track| track.title.clone());
    app.music_play_pause();
    app.pages.music.position = std::time::Duration::from_secs(30);
    app.take_effects();

    app.show_main();
    app.open_music();

    assert_eq!(app.nav.screen, Screen::Music);
    assert!(app.pages.music.playing, "the transport keeps running");
    assert_eq!(app.pages.music.position, std::time::Duration::from_secs(30));
    assert_eq!(app.pages.music.cursor, 1);
    assert_eq!(
        app.pages
            .music
            .selected_track()
            .map(|track| track.title.clone()),
        title
    );
    assert!(app.pages.music.library.is_some());
    // Reopening must not stop the queue it was playing.
    assert!(!app
        .ui_requests()
        .iter()
        .any(|request| matches!(request, UiRequest::Audio(crate::audio::Command::Stop))));
}

#[test]
fn the_java_page_does_not_ask_adoptium_again_while_a_request_is_in_flight() {
    let mut app = app();
    app.open_java();
    assert!(has_fetch_java_list(&app));
    app.take_effects();

    app.show_main();
    app.open_java();

    assert_eq!(app.nav.screen, Screen::Java);
    assert!(!has_fetch_java_list(&app), "one request, not one per visit");
}

#[test]
fn a_loaded_java_list_survives_a_page_switch() {
    let mut app = app();
    app.open_java();
    app.handle_java_event(crate::java::Event::Listed(vec![java_runtime()]));
    app.pages.java.selected = 0;
    app.take_effects();

    app.show_main();
    app.open_java();

    assert_eq!(app.pages.java.stage, JavaStage::Picking);
    assert_eq!(app.pages.java.runtimes.len(), 1);
    assert!(!has_fetch_java_list(&app));
}

#[test]
fn leaving_and_returning_keeps_the_account_cursor() {
    let (_tmp, mut app) = with_accounts();
    app.open_accounts();
    app.pages.accounts_ui.selected = 1;
    let selected = app.pages.accounts_ui.selected;

    app.show_main();
    app.open_accounts();

    assert_eq!(app.pages.accounts_ui.selected, selected);
}

#[test]
fn account_label_distinguishes_signed_out_and_in() {
    assert_eq!(Account::SignedOut.label(), "未登录");
    assert_eq!(
        Account::SignedIn {
            name: "Steve".into(),
            copy: 0,
            application: "官方启动器".into(),
            file: PathBuf::from("/acc/Steve.json"),
        }
        .label(),
        "Steve，官方启动器"
    );
    // A repeated session says which one it is.
    assert_eq!(
        Account::SignedIn {
            name: "Steve".into(),
            copy: 2,
            application: "官方启动器".into(),
            file: PathBuf::from("/acc/Steve (2).json"),
        }
        .label(),
        "Steve (2)，官方启动器"
    );
}
