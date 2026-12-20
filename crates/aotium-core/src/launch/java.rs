//! Java runtime selection.
//!
//! The launcher only runs on the Java 28 EA it downloaded itself. There is no
//! `JAVA_HOME`, no `PATH` fallback and no per-version choice: the launch shims
//! have only been tested on this JVM, and it is the only one that can replay an
//! AOT cache.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::java::FEATURE;

/// The main class LaunchWrapper installs run on.
pub const LAUNCHWRAPPER: &str = "net.minecraft.launchwrapper.Launch";

/// The entry point the legacy agent installs.
///
/// It replaces `net.minecraft.launchwrapper.Launch`, whose first line casts the
/// system class loader to `URLClassLoader` and thereby fails on Java 9+, and it
/// calls the game's own `main`, which works on every JVM.
pub const LEGACY_MAIN: &str = "aotium.legacy.Main";

/// How a profile starts, which is all that is left to distinguish: the Java is
/// the same for every one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchPath {
    /// Plain Minecraft and loader profiles: the game's own `main` class.
    Plain,
    /// Minecraft that boots through LaunchWrapper with no loader on top, i.e.
    /// up to 1.5.2. A java agent replaces the wrapper's entry point and renames
    /// the `java.applet` references JDK 28 no longer resolves.
    Legacy,
}

/// Which path this profile takes.
///
/// A loader profile is recognised by its own [`crate::profile::LOADER_MARKER`]
/// (self-contained install) or by `inheritsFrom` (an older one), never by its
/// `mainClass`: legacy Forge and vanilla 1.5.2 both boot through LaunchWrapper,
/// and only the bare one gets the agent.
pub fn launch_path(is_loader: bool, main_class: Option<&str>) -> LaunchPath {
    if !is_loader && uses_launchwrapper(main_class) {
        LaunchPath::Legacy
    } else {
        LaunchPath::Plain
    }
}

/// Whether this profile boots through LaunchWrapper.
///
/// It only says how the game starts: a bare LaunchWrapper profile gets the
/// legacy agent, while a loader profile that happens to use the same entry
/// point (old Forge) does not.
pub fn uses_launchwrapper(main_class: Option<&str>) -> bool {
    main_class == Some(LAUNCHWRAPPER)
}

/// Find the Java 28 EA JDK this launcher installed.
///
/// Only `data/dependencies/java` is consulted, and only a JDK counts: a leftover JRE has
/// the same `bin/java` but none of the tools that attach a diagnostic agent, so
/// it is reported as something to replace rather than run.
pub fn find_java(runtimes: &Path) -> Result<PathBuf> {
    let found = crate::java::installed_runtimes(runtimes);
    let Some(runtime) = found.iter().find(|runtime| runtime.jdk) else {
        return Err(Error::missing(if found.is_empty() {
            t!(
                "core_launch_java_001",
                FEATURE = FEATURE,
                arg1 = runtimes.display()
            )
            .to_string()
        } else {
            t!("core_launch_java_002", FEATURE = FEATURE).to_string()
        }));
    };
    Ok(runtime.java.clone())
}
