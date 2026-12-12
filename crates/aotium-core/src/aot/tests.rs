use super::*;

/// The preloader is passed with `-javaagent`; without `Premain-Class` the
/// VM refuses to start. Assert the committed jar keeps it.
#[test]
fn the_preloader_jar_declares_its_premain() {
    use std::io::Read as _;

    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(PRELOADER)).unwrap();
    let mut manifest = String::new();
    archive
        .by_name("META-INF/MANIFEST.MF")
        .unwrap()
        .read_to_string(&mut manifest)
        .unwrap();
    assert!(
        manifest
            .lines()
            .any(|line| line.trim() == "Premain-Class: aotium.aot.Preloader"),
        "manifest: {manifest}"
    );
    archive.by_name("aotium/aot/Preloader.class").unwrap();
}

#[cfg(unix)]
#[test]
fn cancelling_stops_the_whole_process_group_it_was_given() {
    // `sleep` stands in for the training JVM; the process group is what a
    // forked assembler would join.
    use std::os::unix::process::CommandExt as _;
    let mut child = Command::new("sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .unwrap();
    let started = Instant::now();
    terminate_and_reap(&mut child);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(child.try_wait().unwrap().is_some(), "the child was reaped");
}

#[test]
fn the_assembly_keeps_the_training_gc_heap_and_module_options() {
    // This is the order the launcher produces: the profile's `-cp` comes
    // before the forced GC policy and heap size are appended.
    let args = vec![
        "-Djava.library.path=ignored".to_string(),
        "-XX:+UnlockDiagnosticVMOptions".to_string(),
        "--add-exports".to_string(),
        "java.base/jdk.internal.misc=ALL-UNNAMED".to_string(),
        "--enable-native-access=ALL-UNNAMED".to_string(),
        "-cp".to_string(),
        "game.jar".to_string(),
        "-XX:+UseZGC".to_string(),
        "-XX:+ZAdaptiveHeapSizing".to_string(),
        "-Xmx4096M".to_string(),
        "-javaagent:ignored.jar".to_string(),
        "net.minecraft.client.main.Main".to_string(),
        "--username".to_string(),
        "Steve".to_string(),
    ];
    assert_eq!(
        assembly_jvm_options(&args),
        [
            "-XX:+UnlockDiagnosticVMOptions",
            "--add-exports",
            "java.base/jdk.internal.misc=ALL-UNNAMED",
            "--enable-native-access=ALL-UNNAMED",
            "-XX:+UseZGC",
            "-XX:+ZAdaptiveHeapSizing",
            "-Xmx4096M",
        ]
    );
}

#[test]
fn the_assembly_reuses_the_training_line_without_its_aot_phase_options() {
    // The shape the training run actually spawns: the AOT pair in front,
    // then the phase options, then the profile's and the launcher's flags.
    let mut args = vec![
        "-XX:+UnlockDiagnosticVMOptions".to_string(),
        "-XX:+AOTStreamableObjects".to_string(),
        "-XX:AOTConfiguration=.aotium-aot/abc/session.aot.new.config".to_string(),
        "-XX:AOTMode=record".to_string(),
        "-Xlog:class+load=info:file=.aotium-aot/abc/class.log".to_string(),
        "-Xlog:aot=info:file=.aotium-aot/abc/aot.log".to_string(),
        "-javaagent:1.8.9.aot-agent.jar".to_string(),
        "-Daotium.aot.preload=1".to_string(),
        "--add-exports".to_string(),
        "java.base/jdk.internal.misc=ALL-UNNAMED".to_string(),
        "-cp".to_string(),
        "1.8.9.jar:../../libraries/a.jar".to_string(),
        "-XX:+UseZGC".to_string(),
        "-Xmx4096M".to_string(),
        "net.minecraft.client.main.Main".to_string(),
        "--username".to_string(),
        "Steve".to_string(),
    ];
    crate::launch::ensure_aot_jvm_options(&mut args);
    assert_eq!(
        assembly_jvm_options(&args),
        [
            "-XX:+UnlockDiagnosticVMOptions",
            "-XX:+AOTStreamableObjects",
            "--add-exports",
            "java.base/jdk.internal.misc=ALL-UNNAMED",
            "-XX:+UseZGC",
            "-Xmx4096M",
        ]
    );
}

#[test]
fn the_aot_options_are_added_once_ahead_of_the_unlock_they_need() {
    // A profile that adds `--add-exports` passes the unlock itself; the
    // pair still ends up at the front, exactly once, in unlock-first order.
    let mut args = vec![
        "-Djava.library.path=natives".to_string(),
        "-XX:+UnlockDiagnosticVMOptions".to_string(),
        "-XX:+UseZGC".to_string(),
        "Main".to_string(),
        "--username".to_string(),
        "Steve".to_string(),
    ];
    crate::launch::ensure_aot_jvm_options(&mut args);
    assert_eq!(
        args,
        [
            "-XX:+UnlockDiagnosticVMOptions",
            "-XX:+AOTStreamableObjects",
            "-Djava.library.path=natives",
            "-XX:+UseZGC",
            "Main",
            "--username",
            "Steve",
        ]
    );
    // Running it twice must not stack copies: the training line is built
    // once, but replay adds the pair to a profile that may already have it.
    crate::launch::ensure_aot_jvm_options(&mut args);
    assert_eq!(
        args.iter()
            .filter(|arg| *arg == "-XX:+AOTStreamableObjects")
            .count(),
        1
    );
}

#[test]
fn a_failed_assembly_reports_the_child_error_instead_of_blaming_the_game() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("aot-cache.log");
    std::fs::write(
        &path,
        "[1s][info][aot] Selected AOTMode=record\n\
             [2s][error][aot] Child process failed; status = 1\n",
    )
    .unwrap();
    let detail = aot_failure_detail(&path);
    assert!(detail.contains("Child process failed"), "{detail}");
}

#[test]
fn a_padded_warning_explains_a_configuration_mismatch() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("aot-cache.log");
    std::fs::write(
            &path,
            "[0.006s][warning][aot] Unable to use AOT configuration file.\n\
             [                    ] The saved state of UseCompressedOops (0) is different from runtime (1), CDS will be disabled.\n\
             [0.006s][error  ][aot] Loading AOT configuration file failed.\n",
        )
        .unwrap();
    let detail = aot_failure_detail(&path);
    assert!(detail.contains("different from runtime"), "{detail}");
}

#[test]
fn classpath_entries_become_relative_to_the_jvm_cwd() {
    let separator = if cfg!(windows) { ';' } else { ':' };
    let cwd = Path::new("/game/versions/1.8.9");
    let mut args = vec![
            "-cp".to_string(),
            format!(
                "/game/versions/1.8.9/1.8.9.jar{separator}/game/libraries/a.jar{separator}/outside/b.jar"
            ),
        ];
    let rewritten = relative_classpath_argument(&mut args, cwd).unwrap();
    assert_eq!(
        rewritten,
        format!("1.8.9.jar{separator}../../libraries/a.jar{separator}../../../outside/b.jar")
    );
    assert_eq!(args[1], rewritten);
}

#[test]
fn a_classpath_without_jars_has_no_candidate_classes() {
    assert_eq!(
        classpath_classes(
            &["-cp".to_string(), "/tmp/missing.jar".to_string()],
            Path::new("/"),
        ),
        0
    );
}

#[test]
fn the_game_log_tail_sees_a_marker_split_across_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("latest.log");
    let mut tail = TextTail::default();
    std::fs::write(&path, "starting\nSound engine").unwrap();
    assert!(!tail.contains(&path, "Sound engine started"));
    std::fs::write(&path, "starting\nSound engine started\n").unwrap();
    assert!(tail.contains(&path, "Sound engine started"));
}

#[test]
fn the_game_log_tail_survives_non_ascii_text_around_the_cut() {
    // Chinese player names and mod messages are common in latest.log. The
    // tail keeps a byte window of the decoded text, and that window must
    // not be cut inside a multi-byte character.
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("latest.log");
    let mut tail = TextTail::default();
    std::fs::write(&path, format!("a{}", "中".repeat(10))).unwrap();
    assert!(!tail.contains(&path, "Sound engine started"));
    std::fs::write(
        &path,
        format!("a{}\nSound engine started\n", "中".repeat(10)),
    )
    .unwrap();
    assert!(tail.contains(&path, "Sound engine started"));
}

#[test]
fn the_class_log_tail_only_reads_what_was_appended() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("aot-classload.log");
    let line = "[0.1s][info][class,load] example.A source: file:/game/a.jar\n";
    let mut tail = ClassLogTail::default();

    std::fs::write(&path, format!("{line}{line}")).unwrap();
    assert_eq!(tail.count(&path), 2);

    // A partial write is not a line yet.
    std::fs::write(&path, format!("{line}{line}partial")).unwrap();
    assert_eq!(tail.count(&path), 2);

    // Completing it and appending another line counts the new matching line
    // exactly once; the partial line itself does not match.
    std::fs::write(&path, format!("{line}{line}partial\n{line}")).unwrap();
    assert_eq!(tail.count(&path), 3);
    assert_eq!(tail.count(&path), 3, "no new bytes, no double count");
}
