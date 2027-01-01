use super::*;
use std::io::Write;

fn runtime() -> Runtime {
    Runtime {
            major: FEATURE,
            release: "jdk-28+23-ea-beta".to_string(),
            name: "OpenJDK-jdk_x64_linux_hotspot_28_23-ea-beta.tar.gz".to_string(),
            size: 79777499,
            sha256: "b95395db6acc6aa4ff46495b0c58814356676787d2f50f64dbfed77d76ae9523"
                .to_string(),
            link: "https://github.com/adoptium/temurin28-binaries/releases/download/jdk-28%2B23-ea-beta/OpenJDK-jdk_x64_linux_hotspot_28_23-ea-beta.tar.gz".to_string(),
        }
}

#[test]
#[ignore = "network: queries Adoptium for the Java 28 EA release"]
fn live_list_offers_java28_ea() {
    let receiver = spawn_list();
    match receiver
        .recv_timeout(Duration::from_secs(120))
        .expect("a list event")
    {
        Event::Listed(runtimes) => {
            assert_eq!(runtimes.len(), 1, "{runtimes:?}");
            let ea = &runtimes[0];
            assert_eq!(ea.major, FEATURE);
            assert!(
                ea.name.contains("jdk"),
                "only the JDK is downloaded: {}",
                ea.name
            );
            assert!(!ea.link.is_empty());
        }
        other => panic!("unexpected event: {other:?}"),
    }
}

#[test]
fn early_access_uses_the_feature_releases_endpoint() {
    assert_eq!(
            api_ea_url(28, ("linux", "x64")),
            "https://api.adoptium.net/v3/assets/feature_releases/28/ea?os=linux&architecture=x64&image_type=jdk&vendor=eclipse&heap_size=normal&project=jdk&page=0&page_size=1&sort_method=DATE&sort_order=DESC"
        );
}

#[test]
fn an_ea_response_has_a_binaries_array_not_a_single_binary() {
    // The JRE entry comes first: the pick is by `image_type`, not by order.
    let text = r#"[{
            "release_name": "jdk-28+23-ea-beta",
            "release_type": "ea",
            "binaries": [
                {"image_type": "jre", "package": {"name": "OpenJDK-jre_x64_linux_hotspot_28_23-ea.tar.gz", "size": 1, "checksum": "0", "link": "https://example/jre"}},
                {"image_type": "jdk", "package": {"name": "OpenJDK-jdk_x64_linux_hotspot_28_23-ea.tar.gz", "size": 79777499, "checksum": "b95395db6acc6aa4ff46495b0c58814356676787d2f50f64dbfed77d76ae9523", "link": "https://github.com/adoptium/temurin28-binaries/releases/download/jdk-28%2B23-ea-beta/OpenJDK-jdk_x64_linux_hotspot_28_23-ea.tar.gz"}}
            ]
        }]"#;
    let runtime = parse_ea_assets(text, 28).unwrap();
    assert_eq!(runtime.major, 28);
    assert_eq!(runtime.version(), "28+23-ea-beta");
    assert_eq!(runtime.size, 79777499);
    assert!(runtime.name.starts_with("OpenJDK-jdk"));
}

#[test]
fn the_ea_build_comes_from_github_only() {
    // No mirror carries an EA build, so the direct link is all there is; a
    // proxy the user typed in goes in front of it.
    assert_eq!(candidates(&runtime(), ""), [runtime().link]);
    let urls = candidates(&runtime(), "gh-proxy.com");
    assert_eq!(urls.len(), 3, "{urls:?}");
    assert!(urls[0].starts_with("https://gh-proxy.com/github.com/"));
}

#[test]
fn ea_install_directories_are_recognised() {
    assert!(is_install_dir_name("28+23-ea-beta"));
    assert!(is_install_dir_name("28+22-ea-beta"));
    assert!(
        !is_install_dir_name("28"),
        "a hand-made directory is not ours"
    );
    assert!(
        !is_install_dir_name("21.0.13+9"),
        "other features are not supported at all"
    );
}

#[test]
fn newer_builds_are_compared_by_their_numbers() {
    assert!(is_newer("28+24-ea-beta", "28+23-ea-beta"));
    assert!(!is_newer("28+23-ea-beta", "28+24-ea-beta"));
    assert!(!is_newer("28+23-ea-beta", "28+23-ea-beta"));
    assert!(!is_newer("28+22-ea-beta", "28+23-ea-beta"));
}

#[test]
fn installed_runtimes_keep_the_version_and_whether_they_are_ours() {
    let tmp = tempfile::tempdir().unwrap();
    for version in ["28+22-ea-beta", "28+23-ea-beta", "28"] {
        let dir = install_dir(tmp.path(), version);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("bin/java"), b"#!/bin/sh\n").unwrap();
    }
    // A JDK is recognised by its `javac`; the other build is a leftover JRE.
    let jdk = install_dir(tmp.path(), "28+23-ea-beta");
    fs::write(jdk.join("bin/javac"), b"#!/bin/sh\n").unwrap();

    let found = installed_runtimes(tmp.path());
    assert_eq!(
        found
            .iter()
            .map(|runtime| runtime.version.as_str())
            .collect::<Vec<_>>(),
        ["28+23-ea-beta", "28+22-ea-beta", "28"]
    );
    assert!(found[0].jdk);
    assert!(
        !found[1].jdk,
        "no javac means a JRE, not the JDK we install"
    );
    assert!(found[0].managed);
    assert!(!found[2].managed, "a bare 28 is the user's own copy");
}

#[test]
fn other_feature_versions_are_not_even_listed() {
    let tmp = tempfile::tempdir().unwrap();
    for version in ["21.0.13+9", "28+23-ea-beta"] {
        let dir = install_dir(tmp.path(), version);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("bin/java"), b"#!/bin/sh\n").unwrap();
    }
    let found = installed_runtimes(tmp.path());
    assert_eq!(
        found
            .iter()
            .map(|runtime| runtime.version.as_str())
            .collect::<Vec<_>>(),
        ["28+23-ea-beta"]
    );
}

#[test]
fn github_goes_direct_without_a_proxy() {
    let urls = candidates(&runtime(), "  ");
    assert_eq!(urls, [runtime().link]);
}

#[test]
fn a_proxy_is_put_in_front_of_the_github_url_both_ways() {
    let urls = candidates(&runtime(), "gh-proxy.com");
    assert_eq!(urls.len(), 3, "{urls:?}");
    assert_eq!(
            urls[0],
            "https://gh-proxy.com/github.com/adoptium/temurin28-binaries/releases/download/jdk-28%2B23-ea-beta/OpenJDK-jdk_x64_linux_hotspot_28_23-ea-beta.tar.gz"
        );
    // The spelling other proxies want, then the direct URL.
    assert!(urls[1].starts_with("https://gh-proxy.com/https://github.com/"));
    assert_eq!(urls[2], runtime().link);

    // A proxy that already carries a scheme and a trailing slash still works.
    let urls = candidates(&runtime(), "http://127.0.0.1:8080/");
    assert!(
        urls[0].starts_with("http://127.0.0.1:8080/github.com/"),
        "{urls:?}"
    );
}

#[test]
fn normalize_proxy_handles_what_a_user_types() {
    assert_eq!(
        normalize_proxy(" gh-proxy.com ").as_deref(),
        Some("https://gh-proxy.com")
    );
    assert_eq!(
        normalize_proxy("https://gh-proxy.com/").as_deref(),
        Some("https://gh-proxy.com")
    );
    assert_eq!(normalize_proxy(""), None);
    assert_eq!(normalize_proxy("   /  "), None);
}

#[test]
fn ea_versions_keep_the_spelling_the_api_uses() {
    assert_eq!(runtime().version(), "28+23-ea-beta");
}

#[test]
fn a_response_without_a_jdk_is_an_error_not_a_panic() {
    let text = r#"[{"release_name":"jdk-28+23-ea-beta","binaries":[{"image_type":"jre","package":{"name":"x","size":1,"checksum":"0","link":"https://example/x"}}]}]"#;
    let error = parse_ea_assets(text, 28).unwrap_err();
    assert_eq!(error.kind(), crate::error::Kind::Missing);
    assert!(error.to_string().contains("Java 28"), "{error}");
}

#[test]
#[ignore = "network: downloads the Java 28 EA JDK from GitHub"]
fn live_install_java28_ea_produces_a_runnable_jdk() {
    let receiver = spawn_list();
    let runtime = match receiver
        .recv_timeout(Duration::from_secs(120))
        .expect("a list event")
    {
        Event::Listed(runtimes) => runtimes
            .into_iter()
            .find(|runtime| runtime.major == 28)
            .expect("Java 28 is offered"),
        other => panic!("unexpected event: {other:?}"),
    };
    assert!(runtime.name.contains("jdk"), "only the JDK is downloaded");
    let dir = tempfile::tempdir().unwrap();
    let urls = candidates(&runtime, "");
    let events = spawn_install(dir.path().to_path_buf(), runtime, urls);
    let mut installed = None;
    while let Ok(event) = events.recv_timeout(Duration::from_secs(600)) {
        match event {
            Event::Installed { java, version, .. } => {
                installed = Some((java, version));
                break;
            }
            Event::Failed(message) => panic!("Java 28 install failed: {message}"),
            Event::Log(line) => eprintln!("{line}"),
            Event::Progress { .. } | Event::Listed(_) => {}
        }
    }
    let (java, version) = installed.expect("an Installed event");
    assert!(java.is_file(), "{}", java.display());
    let dir = java.parent().and_then(Path::parent).expect("runtime root");
    assert!(is_jdk(dir), "a JDK ships javac next to java");
    assert!(version.starts_with("28+"), "{version}");
}

#[test]
fn the_hash_check_accepts_the_api_value_and_rejects_anything_else() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.bin");
    fs::write(&path, b"hello").unwrap();
    let expected = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    assert!(verify(&path, expected).is_ok());
    assert!(
        verify(&path, &expected.to_uppercase()).is_ok(),
        "case-insensitive"
    );
    let error = verify(&path, &"0".repeat(64)).unwrap_err();
    assert_eq!(error.kind(), crate::error::Kind::Integrity);
    assert!(error.to_string().contains("哈希不匹配"), "{error}");
}

#[test]
fn only_the_launchers_own_directory_names_are_pruned() {
    // What `install_dir` writes.
    assert!(is_install_dir_name("28+23-ea-beta"));
    // Somebody else's copy: usable, but not ours to delete.
    assert!(!is_install_dir_name("28"));
    assert!(!is_install_dir_name("jdk-28+23-ea-beta"));
    assert!(!is_install_dir_name("21.0.13+9"));
    assert!(!is_install_dir_name("runtime"));
}

#[test]
fn ensure_feature_reuses_an_existing_jdk_without_network() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = install_dir(tmp.path(), "28+23-ea-beta");
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::write(dir.join("bin/java"), b"#!/bin/sh\n").unwrap();
    fs::write(dir.join("bin/javac"), b"#!/bin/sh\n").unwrap();
    let found = ensure_feature(tmp.path(), "").unwrap();
    assert_eq!(found.major, 28);
    assert_eq!(found.version, "28+23-ea-beta");
    assert!(found.jdk);
}

#[test]
fn a_directory_name_gives_its_feature_version() {
    assert_eq!(major_of("21.0.13+9"), Some(21));
    assert_eq!(major_of("8u512-b09"), Some(8));
    assert_eq!(major_of("17.0.21+9"), Some(17));
    assert_eq!(major_of("junk"), None);
}

/// Build a tar.gz shaped like Adoptium's: one top-level directory.
fn make_tarball(path: &Path) {
    let file = File::create(path).unwrap();
    let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    for dir in ["jdk-21.0.13+9-jre", "jdk-21.0.13+9-jre/bin"] {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_size(0);
        header.set_mode(0o755);
        header.set_cksum();
        builder.append_data(&mut header, dir, io::empty()).unwrap();
    }
    let body = b"#!/bin/sh\necho hi\n";
    let mut header = tar::Header::new_gnu();
    header.set_size(body.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    builder
        .append_data(&mut header, "jdk-21.0.13+9-jre/bin/java", &body[..])
        .unwrap();
    builder.into_inner().unwrap().finish().unwrap();
}

#[test]
fn a_tarball_is_unpacked_to_its_single_top_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("jre.tar.gz");
    make_tarball(&archive);
    let dest = tmp.path().join("out");
    extract(&archive, &dest).unwrap();
    let java = single_entry(&dest).unwrap().join("bin/java");
    assert!(java.is_file(), "{}", java.display());
    assert_eq!(fs::read_to_string(&java).unwrap(), "#!/bin/sh\necho hi\n");
}

#[test]
fn a_zip_is_unpacked_too() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("jre.zip");
    {
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.add_directory("jdk-21.0.13+9-jre/bin", options).unwrap();
        zip.start_file("jdk-21.0.13+9-jre/bin/java", options)
            .unwrap();
        zip.write_all(b"#!/bin/sh\n").unwrap();
        zip.finish().unwrap();
    }
    let dest = tmp.path().join("out");
    extract(&archive, &dest).unwrap();
    assert!(single_entry(&dest).unwrap().join("bin/java").is_file());
}

#[test]
fn installing_a_newer_build_removes_the_older_one_of_that_feature() {
    let tmp = tempfile::tempdir().unwrap();
    let runtimes = tmp.path();
    for version in ["28+22-ea-beta", "28+23-ea-beta"] {
        fs::create_dir_all(install_dir(runtimes, version).join("bin")).unwrap();
    }
    fs::create_dir_all(runtimes.join(".incoming-28")).unwrap();
    let (sender, receiver) = mpsc::channel();

    let keep = install_dir(runtimes, "28+23-ea-beta");
    prune_older(runtimes, 28, &keep, &sender);

    assert!(keep.is_dir(), "the new build stays");
    assert!(
        !install_dir(runtimes, "28+22-ea-beta").exists(),
        "the old 28 goes"
    );
    assert!(
        runtimes.join(".incoming-28").is_dir(),
        "work dirs are left alone"
    );
    assert!(
        receiver.try_iter().any(|event| matches!(
            event,
            Event::Log(line) if line.contains("28+22-ea-beta")
        )),
        "removal is reported"
    );
}

#[test]
fn install_directories_are_named_by_version() {
    assert_eq!(
        install_dir(Path::new("/data/dependencies/java"), "28+23-ea-beta"),
        Path::new("/data/dependencies/java/28+23-ea-beta")
    );
}

#[test]
fn log_lines_keep_the_host_and_the_file_name() {
    assert_eq!(
            shorten(
                "https://github.com/adoptium/temurin28-binaries/releases/download/jdk-28%2B23-ea-beta/OpenJDK-jre_x64_linux_hotspot_28_23-ea-beta.tar.gz"
            ),
            "github.com/…/OpenJDK-jre_x64_linux_hotspot_28_23-ea-beta.tar.gz"
        );
    assert_eq!(shorten("https://gh-proxy.com"), "gh-proxy.com");
}
