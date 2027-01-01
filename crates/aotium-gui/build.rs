use std::path::PathBuf;

#[path = "../../build-support/platform.rs"]
mod platform;

fn main() {
    platform::require_gnu_linux_target();

    // Read at run time: cargo does not rerun a cached build script when the
    // checkout moves, and `env!` would freeze the old path into the binary,
    // making every later build look for fonts in the previous directory.
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .expect("CARGO_MANIFEST_DIR is set by cargo for build scripts");
    let root = PathBuf::from(manifest_dir).join("../..");
    let assets = [
        (
            "assets/fonts/aotium-pixel8.ttf.gz",
            "tools/fetch_pixel_font.py",
        ),
        (
            "assets/fonts/aotium-unifont.otf.gz",
            "tools/fetch_unifont.py",
        ),
    ];

    for (asset, script) in assets {
        let path = root.join(asset);
        println!("cargo:rerun-if-changed={}", path.display());
        if !path.exists() {
            panic!(
                "missing embedded font asset: {}\n\
                 Run `python3 {script}` from the repository root first.",
                path.display()
            );
        }
    }

    // The expanded Unifont is cached under `data/cache/fonts`, and its name has to
    // change when the face does — otherwise an upgrade that keeps the same
    // length would keep serving the old glyphs. Hashing the 3.4 MB source here
    // costs nothing at run time and keeps the cache key honest.
    let unifont_gz = std::fs::read(root.join("assets/fonts/aotium-unifont.otf.gz"))
        .unwrap_or_else(|error| panic!("cannot read the Unifont asset: {error}"));
    println!(
        "cargo:rustc-env=AOTIUM_UNIFONT_ID={}",
        short_hash(&unifont_gz)
    );

    // The About dialog names the commit the binary was built from. Nothing in
    // the sources says what it is, and the build script is the only build-time
    // step allowed to run `git`.
    //
    // A workflow may name the commit itself through `AOTIUM_BUILD_COMMIT`, and
    // it has to: a pull request is built from a merge commit that the runner
    // creates locally and never pushes, so the hash in that checkout belongs to
    // no branch. The named commit wins over anything `git` can report, and the
    // checkout is then taken as clean — the commit was named, not inferred.
    println!("cargo:rerun-if-env-changed=AOTIUM_BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    let named = std::env::var("AOTIUM_BUILD_COMMIT")
        .ok()
        .filter(|sha| !sha.trim().is_empty())
        .map(|sha| short(&sha));

    // `git` is not guaranteed to exist — a source tarball, or any build from a
    // vendored tree without `.git`, has to keep compiling — so every failure
    // degrades to "unknown" rather than panicking.
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(&root)
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };

    let revision = if let Some(sha) = named {
        sha
    } else if let Some(hash) = git(&["rev-parse", "--short=7", "HEAD"]) {
        // Cargo caches build-script output, so the files that identify the
        // commit have to be declared: switching branches rewrites `HEAD`,
        // committing on a branch only rewrites the branch ref. Without both
        // a rebuild would keep stamping the previous commit.
        let git_dir = root.join(".git");
        println!("cargo:rerun-if-changed={}", git_dir.join("HEAD").display());
        if let Some(reference) = git(&["symbolic-ref", "-q", "HEAD"]) {
            let path = git_dir.join(reference);
            println!("cargo:rerun-if-changed={}", path.display());
        }
        // Uncommitted changes mean the hash alone would misdescribe the
        // binary. Untracked files are ignored: they do not change what the
        // commit contains, and this runs on every build.
        let dirty = git(&["status", "--porcelain", "--untracked-files=no"])
            .is_some_and(|status| !status.is_empty());
        if dirty {
            format!("{hash}-dirty")
        } else {
            hash
        }
    } else {
        // Last resort for a build without `git`: CI still knows which revision
        // it queued, and that is closer than "unknown".
        std::env::var("GITHUB_SHA")
            .ok()
            .filter(|sha| !sha.trim().is_empty())
            .map_or_else(|| "unknown".to_owned(), |sha| short(&sha))
    };
    println!("cargo:rustc-env=AOTIUM_BUILD_COMMIT={revision}");
}

/// FNV-1a over the asset, rendered as eight hex digits: the cache key for the
/// expanded face. Not a security hash — it only has to change when the font does.
fn short_hash(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:08x}", hash & 0xffff_ffff)
}

/// The abbreviated form of a commit id: seven characters, as `--short=7`
/// prints it. Full ids arrive from CI environment variables.
fn short(sha: &str) -> String {
    sha.trim().chars().take(7).collect()
}
