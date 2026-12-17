//! Rewrite one jar's class names with TinyRemapper.
//!
//! TinyRemapper is the pinned `-fat.jar` the dependency page installs; it runs
//! on the Java 28 EA JDK, so a machine without the JDK cannot remap and the
//! install says so instead of skipping the step. The command line is the tool's
//! own: `<input> <output> <mappings> <from> <to> [classpath]...`, plus the flags
//! that keep a mapping conflict from aborting a whole client jar.
//!
//! The output is written beside the input and renamed over it only after the JVM
//! exits successfully and the file is non-empty. A failed remap leaves the
//! downloaded jar untouched and returns an error the install reports as a failed
//! install — there is deliberately no unmapped profile to fall back to.
//!
//! The caller stamps the namespace into the jar's manifest afterwards
//! ([`crate::jar::stamp_mapping_namespace`]); the launch reads it to decide
//! whether a loader still has to remap the jar.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{Error, Result};

/// Everything one remap run needs. Owned so it can move to a worker thread.
#[derive(Debug, Clone)]
pub struct Request {
    /// The JDK's `bin/java`.
    pub java: PathBuf,
    /// The TinyRemapper `-fat.jar`.
    pub tool: PathBuf,
    /// The jar to rewrite; replaced on success.
    pub input: PathBuf,
    /// Tiny v1/v2 mappings.
    pub mappings: PathBuf,
    pub from: String,
    pub to: String,
    /// The libraries the jar links against, so overrides of their methods are
    /// recognised instead of renamed by accident.
    pub classpath: Vec<PathBuf>,
}

/// The command one run executes, without touching the filesystem.
pub fn command(request: &Request) -> Command {
    let mut command = Command::new(&request.java);
    command
        .arg("-jar")
        .arg(&request.tool)
        .arg(&request.input)
        .arg(temporary(&request.input))
        .arg(&request.mappings)
        .arg(&request.from)
        .arg(&request.to);
    for entry in &request.classpath {
        command.arg(entry);
    }
    // Conflicts are expected in a full client jar (two members mapped to the
    // same name); the tool picks one and logs it. `--threads` uses the machine.
    // `--fixPackageAccess` widens the `protected`/package-private members the
    // mappings moved to another package: 1.12.2's `BiomeDecorator` lives in
    // `net.minecraft.world.biome` in the official jar, so `BiomePlains` may
    // write its protected fields there, and the named mapping puts it in
    // `net.minecraft.world.gen.feature.decorator`. Without the flag the game
    // dies on the first such access with an `IllegalAccessError`.
    command
        .arg("--ignoreConflicts")
        .arg("--fixPackageAccess")
        .arg(format!(
            "--threads={}",
            std::thread::available_parallelism().map_or(1, |count| count.get())
        ));
    command
}

/// Where the remapped jar is written before it replaces the input.
///
/// The name has to end in `.jar`: given anything else, TinyRemapper treats the
/// output as a directory and writes loose class files into it.
pub fn temporary(input: &Path) -> PathBuf {
    let name = input
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "client.jar".to_string());
    let stem = name.strip_suffix(".jar").unwrap_or(&name);
    input.with_file_name(format!(".{stem}.remap.jar"))
}

/// Run the remap; on success `request.input` is the remapped jar.
pub fn run(request: &Request, mut log: impl FnMut(String)) -> Result<()> {
    let output = temporary(&request.input);
    let _ = std::fs::remove_file(&output);

    let result = command(request).output();
    let output_result = match result {
        Ok(output) => output,
        Err(error) => {
            let _ = std::fs::remove_file(&output);
            return Err(Error::internal(
                t!(
                    "core_remap_001",
                    arg1 = request.java.display(),
                    error = error
                )
                .to_string(),
            ));
        }
    };

    for line in String::from_utf8_lossy(&output_result.stdout)
        .lines()
        .chain(String::from_utf8_lossy(&output_result.stderr).lines())
        .filter(|line| !line.trim().is_empty())
    {
        log(line.to_string());
    }

    if !output_result.status.success() {
        let _ = std::fs::remove_file(&output);
        return Err(Error::invalid(
            t!(
                "core_remap_002",
                arg1 = format!("{:?}", output_result.status.code())
            )
            .to_string(),
        ));
    }
    let written = std::fs::metadata(&output)
        .map(|meta| meta.len())
        .unwrap_or(0);
    if written == 0 {
        let _ = std::fs::remove_file(&output);
        return Err(Error::invalid(t!("core_remap_003").to_string()));
    }
    std::fs::rename(&output, &request.input).map_err(|error| {
        let _ = std::fs::remove_file(&output);
        Error::io(
            t!("core_remap_004", arg1 = request.input.display()).to_string(),
            error,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Request {
        Request {
            java: PathBuf::from("/data/dependencies/java/28+23-ea-beta/bin/java"),
            tool: PathBuf::from("/data/dependencies/tiny-remapper/tiny-remapper.jar"),
            input: PathBuf::from("/data/game/1.8.9/1.8.9.jar"),
            mappings: PathBuf::from("/data/cache/mappings/1.8.9-feather.tiny"),
            from: "official".to_string(),
            to: "named".to_string(),
            classpath: vec![PathBuf::from("/data/libraries/lwjgl.jar")],
        }
    }

    #[test]
    fn the_command_is_the_tools_own_argument_order() {
        let command = command(&request());
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            &args[..7],
            [
                "-jar",
                "/data/dependencies/tiny-remapper/tiny-remapper.jar",
                "/data/game/1.8.9/1.8.9.jar",
                "/data/game/1.8.9/.1.8.9.remap.jar",
                "/data/cache/mappings/1.8.9-feather.tiny",
                "official",
                "named",
            ]
        );
        assert_eq!(args[7], "/data/libraries/lwjgl.jar");
        assert!(args.iter().any(|arg| arg == "--ignoreConflicts"));
        // Without this, a renamed profile dies on the first `protected` member
        // the mapping moved to another package (1.12.2's `IllegalAccessError`).
        assert!(args.iter().any(|arg| arg == "--fixPackageAccess"));
        assert!(args.iter().any(|arg| arg.starts_with("--threads=")));
    }

    #[test]
    fn the_temporary_file_sits_beside_the_input() {
        let temporary = temporary(Path::new("/a/b/client.jar"));
        assert_eq!(temporary, Path::new("/a/b/.client.remap.jar"));
        assert_eq!(temporary.parent(), Some(Path::new("/a/b")));
    }

    #[test]
    fn a_missing_jvm_is_an_error_not_a_panic() {
        let mut broken = request();
        broken.java = PathBuf::from("/definitely/not/java");
        broken.input = std::env::temp_dir().join("aotium-remap-never.jar");
        let error = run(&broken, |_| {}).unwrap_err();
        assert!(error.to_string().contains("TinyRemapper"), "{error}");
    }
}
