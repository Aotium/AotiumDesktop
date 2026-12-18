//! Refreshing a saved session before launch.

use super::*;

fn signed_in_app(account_file: PathBuf) -> App {
    let mut app = App::new("/mc", "/acc", vec![version("1.20.1")], vec![]);
    app.library.accounts = vec![SavedAccount {
        file: account_file.clone(),
        player_name: "Steve".into(),
        copy: 0,
        application: "Minecraft Launcher".into(),
        offline: false,
    }];
    app.library.account = Account::SignedIn {
        name: "Steve".into(),
        copy: 0,
        application: "Minecraft Launcher".into(),
        file: account_file,
    };
    essentials_ready(&mut app);
    app
}

#[test]
fn a_signed_in_launch_refreshes_before_building_anything() {
    let mut app = signed_in_app(PathBuf::from("/acc/Steve.json"));
    app.request_launch();
    assert_eq!(refresh_effect(&app), Some(PathBuf::from("/acc/Steve.json")));
    assert!(
        !app.feed.log.iter().any(|line| line.contains("准备启动")),
        "nothing is built before the refresh: {:?}",
        app.feed.log
    );
}

#[test]
fn a_second_enter_while_refreshing_does_not_queue_another_launch() {
    let mut app = signed_in_app(PathBuf::from("/acc/Steve.json"));
    app.request_launch();
    app.request_launch();
    let refreshes = app
        .effects()
        .iter()
        .filter(|effect| matches!(effect, Effect::RefreshSession(_)))
        .count();
    assert_eq!(
        refreshes,
        1,
        "one refresh for one launch, got {:?}",
        app.effects()
    );
    assert!(app.feed.status.contains("刷新"), "{}", app.feed.status);
}

#[test]
fn a_signed_out_launch_asks_for_a_login_instead_of_inventing_a_name() {
    let mut app = App::new("/mc", "/acc", vec![version("1.20.1")], vec![]);
    essentials_ready(&mut app);
    app.request_launch();

    // No account and no offline name: nothing may be launched as "Player".
    assert!(refresh_effect(&app).is_none());
    assert!(launch_effect(&mut app).is_none(), "no fake identity");
    assert_eq!(app.nav.screen, Screen::Login, "the identity list is opened");
    assert_eq!(app.pages.login.step, LoginStep::Choose);
    assert!(
        app.feed
            .log
            .iter()
            .any(|line| line.contains("没有账户：先选一种登录方式")),
        "{:?}",
        app.feed.log
    );
}

#[test]
fn an_offline_session_launches_without_being_asked_again() {
    let tmp = tempfile::tempdir().unwrap();
    let (file, copy) = crate::accounts::save_offline(tmp.path(), "Steve").unwrap();
    let mut app = App::new("/mc", "/acc", vec![version("1.20.1")], vec![]);
    essentials_ready(&mut app);
    app.library.account = Account::Offline {
        name: "Steve".to_string(),
        copy,
        file,
    };
    app.request_launch();

    let (_, credentials) = launch_effect(&mut app).expect("the offline name launches");
    assert_eq!(credentials.username, "Steve");
    assert_eq!(credentials.user_type, "legacy");
}

#[test]
fn a_version_without_a_profile_is_refused_before_any_network_work() {
    let mut app = App::new(
        "/mc",
        "/acc",
        vec![LocalVersion {
            has_profile: false,
            ..version("half-installed")
        }],
        vec![],
    );
    app.request_launch();
    assert!(
        refresh_effect(&app).is_none(),
        "a broken version must not refresh a token: {:?}",
        app.effects()
    );
    assert!(
        app.feed
            .log
            .iter()
            .any(|line| line.contains("安装可能中断")),
        "the log must say what to do: {:?}",
        app.feed.log
    );
}

#[test]
fn a_refreshed_token_is_what_gets_launched() {
    let mut app = signed_in_app(PathBuf::from("/acc/Steve.json"));
    app.request_launch();
    // The main loop takes the request before the worker reports.
    app.take_effects();
    app.handle_session_event(SessionEvent::Ready {
        username: "Steve".into(),
        uuid: "uuid".into(),
        access_token: "fresh-token".into(),
        xuid: Some("42".into()),
        refreshed: true,
    });
    assert!(refresh_effect(&app).is_none());
    assert!(
        app.feed
            .log
            .iter()
            .any(|line| line.contains("准备启动 1.20.1，正版会话（Steve）")),
        "the refreshed session is what launches: {:?}",
        app.feed.log
    );
    assert!(app
        .feed
        .log
        .iter()
        .any(|line| line.contains("令牌已刷新并写回凭据")));
}

#[test]
fn an_expired_session_falls_back_to_offline_with_a_clear_message() {
    let mut app = signed_in_app(PathBuf::from("/acc/Steve.json"));
    app.request_launch();
    // The main loop takes the request before the worker reports.
    app.take_effects();
    app.handle_session_event(SessionEvent::NeedsSignIn {
        username: "Steve".into(),
        reason: "invalid_grant".into(),
    });
    assert!(
        app.feed
            .log
            .iter()
            .any(|line| line.contains("准备启动 1.20.1，离线（Steve）")),
        "it falls back to offline with the player name: {:?}",
        app.feed.log
    );
    assert!(app.feed.log.iter().any(|line| line.contains("登录已失效")));
    // The follow-up line tells the user what to do about it.
    assert!(app
        .feed
        .log
        .iter()
        .any(|line| line.contains("到账户页重新登录")));
}

#[test]
fn a_failed_refresh_uses_the_token_already_on_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("Steve.json");
    std::fs::write(
        &file,
        serde_json::json!({
            "player": { "name": "Steve", "uuid": "uuid" },
            "session": {
                "minecraft_token": {
                    "access_token": "stored",
                    "expire_time_ms": i64::MAX
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let mut app = signed_in_app(file.clone());
    app.request_launch();
    // The main loop takes the request before the worker reports.
    app.take_effects();
    app.handle_session_event(SessionEvent::Failed {
        username: "Steve".into(),
        reason: "网络超时".into(),
    });

    assert!(
        app.feed
            .log
            .iter()
            .any(|line| line.contains("准备启动 1.20.1，正版会话（Steve）")),
        "the token on disk is used: {:?}",
        app.feed.log
    );
    assert_eq!(
        launch::Credentials::from_account_file(&file)
            .expect("the file is usable")
            .access_token,
        "stored"
    );
    assert!(app.feed.log.iter().any(|line| line.contains("网络超时")));
}

#[test]
fn a_failed_refresh_with_an_expired_token_starts_offline() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("Steve.json");
    std::fs::write(
        &file,
        serde_json::json!({
            "player": { "name": "Steve", "uuid": "uuid" },
            "session": {
                "minecraft_token": {
                    "access_token": "expired",
                    "expire_time_ms": 0
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let mut app = signed_in_app(file);
    app.request_launch();
    app.take_effects();
    app.handle_session_event(SessionEvent::Failed {
        username: "Steve".into(),
        reason: "网络超时".into(),
    });

    // The expired token must not be replayed as a signed-in session.
    assert!(
        app.feed
            .log
            .iter()
            .any(|line| line.contains("准备启动 1.20.1，离线（Steve）")),
        "{:?}",
        app.feed.log
    );
    assert!(
        app.feed
            .log
            .iter()
            .any(|line| line.contains("已保存的登录令牌已过期")),
        "{:?}",
        app.feed.log
    );
    assert!(
        !app.feed
            .log
            .iter()
            .any(|line| line.contains("正版会话（Steve）")),
        "an expired token must not claim to be a real session: {:?}",
        app.feed.log
    );
}

#[test]
fn a_failed_refresh_without_a_usable_file_still_starts_offline() {
    let mut app = signed_in_app(PathBuf::from("/acc/missing.json"));
    app.request_launch();
    // The main loop takes the request before the worker reports.
    app.take_effects();
    app.handle_session_event(SessionEvent::Failed {
        username: "Steve".into(),
        reason: "读取失败".into(),
    });
    assert!(
        app.feed
            .log
            .iter()
            .any(|line| line.contains("准备启动 1.20.1，离线（Steve）")),
        "an unusable file falls back to offline: {:?}",
        app.feed.log
    );
}

#[test]
fn a_signed_in_training_run_refreshes_and_uses_the_real_session() {
    let mut app = signed_in_app(PathBuf::from("/acc/Steve.json"));
    app.start_aot_training();
    assert_eq!(refresh_effect(&app), Some(PathBuf::from("/acc/Steve.json")));
    assert!(
        !app.effects()
            .iter()
            .any(|effect| matches!(effect, Effect::TrainAot { .. })),
        "training waits for the refreshed token: {:?}",
        app.effects()
    );

    app.handle_session_event(SessionEvent::Ready {
        username: "Steve".into(),
        uuid: "uuid".into(),
        access_token: "fresh-token".into(),
        xuid: Some("42".into()),
        refreshed: true,
    });
    let (dir, credentials) = app
        .take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::TrainAot { dir, credentials } => Some((dir, credentials)),
            _ => None,
        })
        .expect("the training game starts after the refresh");
    assert_eq!(dir, "1.20.1");
    assert_eq!(credentials.username, "Steve");
    assert_eq!(credentials.user_type, "msa");
    assert_eq!(credentials.access_token, "fresh-token");
    assert_eq!(credentials.xuid.as_deref(), Some("42"));
}

#[test]
fn an_offline_training_run_uses_the_offline_name_and_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    let (file, copy) = crate::accounts::save_offline(tmp.path(), "Steve").unwrap();
    let mut app = App::new("/mc", "/acc", vec![version("1.20.1")], vec![]);
    app.library.account = Account::Offline {
        name: "Steve".to_string(),
        copy,
        file,
    };
    app.start_aot_training();

    let credentials = app
        .take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::TrainAot { credentials, .. } => Some(credentials),
            _ => None,
        })
        .expect("offline training starts without a refresh");
    assert_eq!(credentials.username, "Steve");
    assert_eq!(credentials.user_type, "legacy");
    assert!(
        app.feed
            .log
            .iter()
            .any(|line| line.contains("无法进入正版服务器")),
        "{:?}",
        app.feed.log
    );
}
