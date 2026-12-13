//! Account manager: switching, deleting, and the login overlay return path.

use super::*;

#[test]
fn opening_the_manager_selects_the_active_account() {
    let (_tmp, mut app) = with_accounts();
    app.open_accounts();
    assert_eq!(app.nav.screen, Screen::Accounts);
    // list() sorts by player name: Alex, Steve.
    assert_eq!(
        app.library.accounts[app.pages.accounts_ui.selected].player_name,
        "Steve"
    );
}

#[test]
fn enter_switches_the_active_account() {
    let (_tmp, mut app) = with_accounts();
    app.open_accounts();
    app.pages.accounts_ui.selected = 0;
    app.activate_selected_account();
    assert_eq!(app.library.account.label(), "Alex，Minecraft Launcher");
    assert!(app.feed.log.iter().any(|line| line.contains("切换账户")));
}

#[test]
fn deleting_needs_two_presses_and_updates_the_list_and_the_header() {
    let (_tmp, mut app) = with_accounts();
    app.open_accounts();
    app.pages.accounts_ui.selected = 0; // Alex
    app.remove_selected_account();
    assert!(app.pages.accounts_ui.confirm_delete);
    assert_eq!(app.library.accounts.len(), 2, "first press only asks");

    app.remove_selected_account();
    assert_eq!(app.library.accounts.len(), 1, "second press deletes");
    assert!(!app.pages.accounts_ui.confirm_delete);
    assert_eq!(app.library.accounts[0].player_name, "Steve");
    // Alex was not the active account, so the header keeps Steve.
    assert_eq!(app.library.account.label(), "Steve，Minecraft Launcher");
}

#[test]
fn deleting_the_active_account_signs_out() {
    let (_tmp, mut app) = with_accounts();
    app.open_accounts();
    app.pages.accounts_ui.selected = app.library.accounts.len() - 1; // Steve, active
    app.remove_selected_account();
    app.remove_selected_account();

    assert_eq!(app.library.account, Account::SignedOut);
    assert_eq!(app.library.accounts.len(), 1);
    assert_eq!(
        app.pages.accounts_ui.selected, 0,
        "selection is clamped after removal"
    );
}

#[test]
fn deleting_an_empty_list_is_a_no_op() {
    let mut app = App::new("/mc", "/acc", vec![], vec![]);
    app.open_accounts();
    app.remove_selected_account();
    assert!(app.library.accounts.is_empty());
    assert!(!app.pages.accounts_ui.confirm_delete);
}

#[test]
fn login_opened_from_the_manager_returns_to_it() {
    let (_tmp, mut app) = with_accounts();
    app.open_accounts();
    app.open_login();
    assert_eq!(app.nav.screen, Screen::Login);
    app.close_login();
    assert_eq!(app.nav.screen, Screen::Accounts, "not the main screen");
}

#[test]
fn an_offline_login_is_written_as_an_account_file() {
    let (tmp, mut app) = with_accounts();
    offline_login(&mut app, "Offline_Guy");

    // One JSON file per account, offline included.
    let file = tmp.path().join("Offline_Guy.json");
    assert!(
        file.is_file(),
        "the offline account is written next to sessions"
    );
    let doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(doc["offline"], true);
    assert_eq!(doc["application"], "Offline");
    assert_eq!(doc["player"]["name"], "Offline_Guy");
    assert!(doc.get("session").is_none(), "no session to refresh");

    // And the list has it, selected, labelled by the same file.
    assert_eq!(app.library.account.label(), "Offline_Guy，Offline");
    assert!(app.library.accounts.iter().any(|account| account.offline
        && account.player_name == "Offline_Guy"
        && account.file == file));
    let index = app
        .library
        .accounts
        .iter()
        .position(|account| account.file == file);
    assert_eq!(Some(app.pages.accounts_ui.selected), index);
}

#[test]
fn switching_away_from_offline_and_back_uses_the_stored_file() {
    let (_tmp, mut app) = with_accounts();
    offline_login(&mut app, "Offline_Guy");
    let offline_file = app.library.account.file().unwrap().to_path_buf();

    app.open_accounts();
    // The cursor opens on the offline account, since it is the active one.
    assert_eq!(
        app.selected_account().unwrap().file,
        offline_file,
        "the manager opens on the offline row"
    );

    app.activate_selected_account();
    assert!(matches!(app.library.account, Account::Offline { .. }));
    assert_eq!(app.library.account.label(), "Offline_Guy，Offline");

    // A session row is a different file; going back lands on the offline one.
    let session = app
        .library
        .accounts
        .iter()
        .position(|account| !account.offline)
        .unwrap();
    app.pages.accounts_ui.selected = session;
    app.activate_selected_account();
    assert!(app
        .library
        .account
        .file()
        .is_some_and(|file| file != offline_file));

    let index = app
        .library
        .accounts
        .iter()
        .position(|account| account.file == offline_file)
        .unwrap();
    app.pages.accounts_ui.selected = index;
    app.activate_selected_account();
    assert_eq!(app.library.account.label(), "Offline_Guy，Offline");
}

#[test]
fn removing_an_offline_account_deletes_only_its_file() {
    let (tmp, mut app) = with_accounts();
    offline_login(&mut app, "Offline_Guy");
    let offline_file = tmp.path().join("Offline_Guy.json");
    assert!(offline_file.is_file());

    app.open_accounts();
    // The cursor is on the active (offline) row already.
    app.remove_selected_account();
    assert!(app.pages.accounts_ui.confirm_delete);
    assert!(offline_file.is_file(), "first press only asks");

    app.remove_selected_account();
    assert!(!offline_file.exists());
    assert_eq!(app.library.account, Account::SignedOut);
    assert!(
        app.config.settings.account.is_empty(),
        "removing the active account signs out in the config too"
    );
    assert!(tmp.path().join("Steve.json").exists(), "sessions untouched");
    assert_eq!(app.library.accounts.len(), 2);
}

#[test]
fn an_offline_account_is_not_treated_as_a_session_at_startup() {
    let tmp = tempfile::tempdir().unwrap();
    crate::accounts::save_offline(tmp.path(), "Steve").unwrap();
    let saved = crate::accounts::list(tmp.path());
    let app = App::new("/mc", tmp.path(), vec![version("1.8.9")], saved);

    // Startup picks the only account; the file says it has no session, so it
    // must come back as offline and never ask for a token refresh.
    assert!(
        matches!(app.library.account, Account::Offline { .. }),
        "{:?}",
        app.library.account
    );
    assert_eq!(app.library.account.label(), "Steve，Offline");
}

#[test]
fn activating_an_account_remembers_its_file() {
    let (_tmp, mut app) = with_accounts();
    app.open_accounts();
    let alex = app
        .library
        .accounts
        .iter()
        .position(|account| account.player_name == "Alex")
        .unwrap();
    app.pages.accounts_ui.selected = alex;
    app.activate_selected_account();
    assert_eq!(app.config.settings.account, "Alex.json");
    assert_eq!(app.library.account.label(), "Alex，Minecraft Launcher");
}

#[test]
fn the_account_named_in_settings_wins_at_startup() {
    let (_tmp, mut app) = with_accounts();
    app.config.settings.account = "Alex.json".to_string();
    app.restore_account();
    assert_eq!(app.library.account.label(), "Alex，Minecraft Launcher");
    assert_eq!(
        app.pages.accounts_ui.selected,
        app.library
            .accounts
            .iter()
            .position(|account| account.player_name == "Alex")
            .unwrap()
    );
}

#[test]
fn a_settings_account_that_no_longer_exists_falls_back_to_the_startup_one() {
    let (_tmp, mut app) = with_accounts();
    app.config.settings.account = "Gone.json".to_string();
    app.restore_account();
    // The startup default is still Steve; the stale name is replaced by it.
    assert_eq!(app.library.account.label(), "Steve，Minecraft Launcher");
    assert_eq!(app.config.settings.account, "Steve.json");
}
