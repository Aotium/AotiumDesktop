//! Shared fixtures for the screen state-machine tests.
//!
//! The cases themselves live in per-screen modules under this directory; this
//! file only keeps the helpers that more than one of them needs.

use super::*;

use std::io::Write as _;
use std::path::Path;

/// The one login request the app queued, if any.
fn login_effect(app: &App) -> Option<Identity> {
    app.effects().iter().rev().find_map(|effect| match effect {
        Effect::Login(identity) => Some(identity.clone()),
        _ => None,
    })
}

/// The one session refresh the app queued, if any.
fn launch_effect(app: &mut App) -> Option<(String, launch::Credentials)> {
    app.take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Launch { dir, credentials } => Some((dir, credentials)),
            _ => None,
        })
}

fn refresh_effect(app: &App) -> Option<PathBuf> {
    app.effects().iter().rev().find_map(|effect| match effect {
        Effect::RefreshSession(file) => Some(file.clone()),
        _ => None,
    })
}

/// The one install the app queued, if any.
fn install_effect(app: &App) -> Option<(String, Loader)> {
    app.effects().iter().rev().find_map(|effect| match effect {
        Effect::Install {
            version, loader, ..
        } => Some((version.clone(), *loader)),
        _ => None,
    })
}

/// The one Java download the app queued, if any.
fn java_effect(app: &App) -> Option<(crate::java::Runtime, Vec<String>)> {
    app.effects().iter().rev().find_map(|effect| match effect {
        Effect::InstallJava { runtime, urls } => Some((runtime.clone(), urls.clone())),
        _ => None,
    })
}

/// Whether a TinyRemapper download was queued.
fn tiny_remapper_effect(app: &App) -> bool {
    app.effects()
        .iter()
        .any(|effect| matches!(effect, Effect::InstallTinyRemapper))
}

fn arthas_effect(app: &App) -> Option<(String, String)> {
    app.effects().iter().rev().find_map(|effect| match effect {
        Effect::InstallArthas { proxy, release } => Some((release.version.clone(), proxy.clone())),
        _ => None,
    })
}

fn has_fetch_arthas_latest(app: &App) -> bool {
    app.effects()
        .iter()
        .any(|effect| matches!(effect, Effect::FetchArthasLatest { .. }))
}

fn aria2_effect(app: &App) -> Option<(crate::aria2::Build, String)> {
    app.effects().iter().rev().find_map(|effect| match effect {
        Effect::InstallAria2 { build, proxy } => Some((*build, proxy.clone())),
        _ => None,
    })
}

#[cfg(target_os = "linux")]
fn gamescope_effect(app: &App) -> Option<(crate::gamescope::Build, String)> {
    app.effects().iter().rev().find_map(|effect| match effect {
        Effect::InstallGamescope { build, proxy } => Some((*build, proxy.clone())),
        _ => None,
    })
}

fn has_fetch_versions(app: &App) -> bool {
    app.effects()
        .iter()
        .any(|effect| matches!(effect, Effect::FetchVersions))
}

fn has_fetch_java_list(app: &App) -> bool {
    app.effects()
        .iter()
        .any(|effect| matches!(effect, Effect::FetchJavaList))
}

fn sweep_effect(app: &App) -> Option<Vec<String>> {
    app.effects().iter().rev().find_map(|effect| match effect {
        Effect::Sweep(installed) => Some(installed.clone()),
        _ => None,
    })
}

fn version(id: &str) -> LocalVersion {
    LocalVersion {
        dir: id.to_string(),
        id: id.to_string(),
        kind: crate::version::VersionKind::Release,
        java: Some(17),
        inherits: None,
        loader: false,
        main_class: Some("net.minecraft.client.main.Main".to_string()),
        has_jar: true,
        release_time: None,
        has_profile: true,
        aot: false,
    }
}

fn app() -> App {
    App::new(
        "/mc",
        "/mc/../data/credentials/accounts",
        vec![version("a"), version("b"), version("c")],
        Vec::new(),
    )
}

#[test]
fn the_selected_directory_follows_the_versions_folder() {
    assert_eq!(app().selected_dir(), Some(PathBuf::from("/mc/versions/a")));
}

fn write_version(root: &Path, id: &str, json: &str) {
    let dir = root.join("versions").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{id}.json")), json).unwrap();
}

/// A profile that declares one library, with the library already on disk.
fn install_with_library(root: &Path, id: &str, relative: &str) {
    write_version(
        root,
        id,
        &format!(
            r#"{{"id":"{id}","mainClass":"net.minecraft.client.main.Main","javaVersion":{{"majorVersion":17}},"libraries":[{{"name":"com.example:own:1.0","downloads":{{"artifact":{{"path":"{relative}"}}}}}}]}}"#
        ),
    );
    let file = root.join("libraries").join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00",
    )
    .unwrap();
}

/// A real [`std::process::ExitStatus`] for the code a shell reports.
fn exit_status(code: i32) -> std::process::ExitStatus {
    #[cfg(unix)]
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("exit {code}"))
        .status();
    #[cfg(windows)]
    let status = std::process::Command::new("cmd")
        .arg("/C")
        .arg(format!("exit {code}"))
        .status();
    status.expect("a shell that exits")
}

/// Run the background cleanup an uninstall scheduled, synchronously.
///
/// The app hands the sweep to the main loop; tests are the loop here.
fn flush_cleanup(app: &mut App) {
    let Some(installed) = sweep_effect(app) else {
        return;
    };
    app.take_effects();
    let sweep = cleanup::sweep(&app.env.root, app.env.cache.as_deref(), &installed);
    app.handle_sweep(sweep);
}

/// Put the selection on `id`, wherever the scan happened to sort it.
fn select(app: &mut App, id: &str) {
    app.library.selected = app
        .library
        .all_versions
        .iter()
        .position(|v| v.id == id)
        .unwrap_or_else(|| panic!("{id} is not listed"));
    app.machine.uninstall_confirm = None;
}

mod account_manager;
mod dependencies;
mod disk;
mod java_runtimes;
mod loader_bases;
mod login_overlay;
mod modpacks;
mod mods;
mod music;
mod page_state;
mod picker;
mod rename;
mod repair;
mod session_refresh;
mod uninstall;

/// Run the offline login flow the way the login screen does.
fn offline_login(app: &mut App, name: &str) {
    app.open_login();
    app.pages.login.choice = 2;
    app.confirm_login_choice();
    app.set_login_offline_name(name);
    app.confirm_offline_login();
}

/// Two saved accounts on disk, the second one active.
fn with_accounts() -> (tempfile::TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    for (name, app_id) in [("Alex", "app-2"), ("Steve", "app-1")] {
        accounts::save(
            tmp.path(),
            "Minecraft Launcher",
            app_id,
            name,
            "uuid",
            &serde_json::json!({}),
        )
        .unwrap();
    }
    let saved = accounts::list(tmp.path());
    let mut app = App::new("/mc", tmp.path(), vec![], saved);
    let steve = app
        .library
        .accounts
        .iter()
        .find(|account| account.player_name == "Steve")
        .unwrap()
        .clone();
    app.library.account = Account::SignedIn {
        name: steve.player_name.clone(),
        copy: steve.copy,
        application: steve.application.clone(),
        file: steve.file.clone(),
    };
    (tmp, app)
}

/// The one runtime the launcher offers, as Adoptium names it.
fn java_runtime() -> crate::java::Runtime {
    let (os, arch) = crate::java::platform();
    crate::java::Runtime {
        major: crate::java::FEATURE,
        release: "jdk-28+23-ea-beta".to_string(),
        name: format!("OpenJDK-jdk_{arch}_{os}_hotspot_28_23-ea-beta.tar.gz"),
        size: 50 * 1024 * 1024,
        sha256: "a".repeat(64),
        link: "https://github.com/adoptium/temurin28-binaries/releases/download/jdk-28%2B23-ea-beta/x.tar.gz".to_string(),
    }
}

/// Write a runtime directory: `bin/java`, plus `bin/javac` when it is a JDK.
fn write_runtime(runtimes: &Path, version: &str, jdk: bool) {
    let dir = crate::java::install_dir(runtimes, version);
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(dir.join("bin/java"), b"#!/bin/sh\n").unwrap();
    if jdk {
        std::fs::write(dir.join("bin/javac"), b"#!/bin/sh\n").unwrap();
    }
}

/// Give `app` a runtime directory holding the one build it accepts.
///
/// The picker is closed without Java, so every fixture that opens it needs a
/// JDK on disk. The directory name is stable, so the fixture is idempotent and
/// needs no cleanup.
fn java_ready(app: &mut App) {
    let runtimes = std::env::temp_dir().join(format!("aotium-test-java-{}", std::process::id()));
    write_runtime(&runtimes, "28+23-ea-beta", true);
    app.set_runtimes(runtimes);
}

fn remote(id: &str, kind: &str) -> RemoteVersion {
    RemoteVersion {
        id: id.to_string(),
        kind: crate::version::VersionKind::parse(kind),
    }
}

fn downloader() -> App {
    let mut app = App::new("/mc", "/acc", vec![], vec![]);
    tiny_remapper_ready(&mut app);
    // `set_dependencies` re-probes aria2, so its fake path goes in afterwards.
    aria2_ready(&mut app);
    java_ready(&mut app);
    app.open_download();
    app.handle_install_event(InstallEvent::Versions(vec![
        remote("1.20.1", "release"),
        remote("1.8.9", "release"),
    ]));
    app
}

fn type_search(app: &mut App, text: &str) {
    app.set_download_query(text);
}

/// Pretend the download engine is installed, the way `refresh_aria2` reports it
/// after probing `<data>/dependencies/aria2`.
/// Give `app` a dependency directory holding the pinned TinyRemapper.
///
/// The jar only has to answer `probe`: a manifest with the version and the main
/// class is what the dependency page reads, so a minimal zip is enough.
fn tiny_remapper_ready(app: &mut App) {
    // One directory for the whole test binary, written once: `probe` parses the
    // jar, so a second test rewriting it under a reader would see a half zip.
    static DEPS: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    let deps = DEPS.get_or_init(|| {
        let deps = std::env::temp_dir().join(format!("aotium-test-deps-{}", std::process::id()));
        let dir = crate::tinyremapper::install_dir(&deps);
        std::fs::create_dir_all(&dir).unwrap();
        let path = crate::tinyremapper::jar(&deps);
        let staging = dir.join(".manifest.tmp");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&staging).unwrap());
        zip.start_file(
            "META-INF/MANIFEST.MF",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(
            format!(
                "Manifest-Version: 1.0\r\nImplementation-Version: {}\r\nMain-Class: net.fabricmc.tinyremapper.Main\r\n",
                crate::tinyremapper::VERSION
            )
            .as_bytes(),
        )
        .unwrap();
        zip.finish().unwrap();
        std::fs::rename(&staging, &path).unwrap();
        deps
    });
    app.set_dependencies(deps.clone());
}

fn aria2_ready(app: &mut App) {
    app.pages.aria2.dep.path = Some(PathBuf::from("/deps/aria2/aria2c"));
    app.pages.aria2.dep.installed = Some(crate::aria2::VERSION.to_string());
}

fn gamescope_ready(app: &mut App) {
    #[cfg(target_os = "linux")]
    {
        app.pages.gamescope.dep.installed = Some(crate::gamescope::VERSION.to_string());
        app.pages.gamescope.dep.path = Some(PathBuf::from("/deps/gamescope/gamescope.AppImage"));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = app;
}

/// Mark every tool under 必需品 except Java as installed.
fn non_java_essentials_ready(app: &mut App) {
    tiny_remapper_ready(app);
    aria2_ready(app);
    gamescope_ready(app);
}

/// Mark every tool under 必需品 as installed.
fn essentials_ready(app: &mut App) {
    java_ready(app);
    non_java_essentials_ready(app);
}
