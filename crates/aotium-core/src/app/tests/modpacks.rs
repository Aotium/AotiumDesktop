//! The Modrinth modpack page: Fabric-only search, version choice and effect
//! hand-off. Installation itself is covered by the core `.mrpack` tests.

use super::*;

fn pack_hit() -> crate::modrinth::SearchHit {
    crate::modrinth::SearchHit {
        project_id: "pack123".into(),
        title: "Test Pack".into(),
        description: "A Fabric pack".into(),
        author: "author".into(),
        icon_url: None,
        downloads: 99,
        environment: vec![],
        game_versions: vec!["1.20.1".into()],
        categories: vec!["fabric".into()],
        project_type: "modpack".into(),
    }
}

fn pack_version() -> crate::modrinth::Version {
    serde_json::from_value(serde_json::json!({
        "id": "v1",
        "project_id": "pack123",
        "name": "Test Pack 1.0.0",
        "version_number": "1.0.0",
        "version_type": "release",
        "date_published": "2026-01-01T00:00:00Z",
        "game_versions": ["1.20.1"],
        "loaders": ["fabric"],
        "files": [{
            "filename": "pack.mrpack",
            "url": "https://cdn.modrinth.com/pack.mrpack",
            "size": 12,
            "primary": true,
            "file_type": "modpack",
            "hashes": {"sha1": "0123456789012345678901234567890123456789"}
        }],
        "dependencies": []
    }))
    .unwrap()
}

#[test]
fn opening_the_page_searches_without_an_instance() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path(), "/acc", Vec::new(), Vec::new());
    app.open_mods();
    app.set_modrinth_tab(ModrinthTab::Modpacks);

    assert_eq!(app.nav.screen, Screen::Mods);
    assert!(app
        .effects()
        .iter()
        .any(|effect| matches!(effect, Effect::SearchModpacks { .. })));
}

#[test]
fn choosing_a_pack_requests_its_versions_and_keeps_the_release() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path(), "/acc", Vec::new(), Vec::new());
    app.open_mods();
    app.set_modrinth_tab(ModrinthTab::Modpacks);
    app.take_effects();
    app.handle_pack_search_event(crate::modrinth::PackSearchEvent::Loaded(vec![pack_hit()]));

    assert_eq!(app.pages.modpacks.list.selected, 0);
    assert!(app.effects().iter().any(|effect| matches!(
        effect,
        Effect::FetchModpackVersions { project_id } if project_id == "pack123"
    )));

    app.handle_pack_versions_event(crate::modrinth::PackVersionsEvent::Loaded {
        project_id: "pack123".into(),
        versions: vec![pack_version()],
    });
    assert_eq!(app.pages.modpacks.list.versions.len(), 1);
    assert!(app
        .pages
        .modpacks
        .selected_version()
        .unwrap()
        .pack_file()
        .is_some());
}

#[test]
fn a_worker_dying_does_not_leave_the_page_searching() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path(), "/acc", Vec::new(), Vec::new());
    app.open_mods();
    app.set_modrinth_tab(ModrinthTab::Modpacks);
    app.handle_task_gone(TaskKind::PackSearch);

    assert!(!app.pages.modpacks.list.searching);
    assert!(app.pages.modpacks.list.error.is_some());
}
