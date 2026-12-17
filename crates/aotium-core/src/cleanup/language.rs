use super::*;

pub fn language_sweep(root: &Path, installed: &[String]) -> LanguageSweep {
    let _maintenance = crate::task::write();
    let mut installed = installed.to_vec();
    for version in crate::discover::scan(root) {
        if !installed.contains(&version.dir) {
            installed.push(version.dir);
        }
    }

    // index id -> languages still needed, or `None` for "unknown, keep all".
    let mut wanted: HashMap<String, Option<HashSet<String>>> = HashMap::new();
    for id in &installed {
        let references = match launch::references(root, id) {
            Ok(references) => references,
            Err(reason) => {
                return LanguageSweep {
                    skipped: Some(
                        t!("core_cleanup_language_001", id = id, reason = reason).to_string(),
                    ),
                    ..LanguageSweep::default()
                };
            }
        };
        let Some(index) = references.asset_index else {
            continue;
        };
        let slot = wanted.entry(index).or_insert_with(|| Some(HashSet::new()));
        match version_language(root, id) {
            Some(language) => {
                if let Some(set) = slot {
                    set.insert(language.to_ascii_lowercase());
                }
            }
            None => *slot = None,
        }
    }

    let indexes_dir = root.join("assets").join("indexes");
    let objects_dir = root.join("assets").join("objects");
    let mut keep_hashes: HashSet<String> = HashSet::new();
    let mut drop_hashes: HashSet<String> = HashSet::new();
    for (index, languages) in &wanted {
        let path = indexes_dir.join(format!("{index}.json"));
        let parsed = match read_index(&path) {
            Ok(Some(parsed)) => parsed,
            Ok(None) => {
                return LanguageSweep {
                    skipped: Some(t!("core_cleanup_language_002", index = index).to_string()),
                    ..LanguageSweep::default()
                };
            }
            Err(reason) => {
                return LanguageSweep {
                    skipped: Some(
                        t!("core_cleanup_language_003", index = index, reason = reason).to_string(),
                    ),
                    ..LanguageSweep::default()
                };
            }
        };
        for (name, hash) in &parsed.objects {
            let stale = asset_language(name).is_some_and(|language| {
                languages
                    .as_ref()
                    .is_some_and(|set| !set.contains(&language))
            });
            if stale {
                drop_hashes.insert(hash.clone());
            } else {
                keep_hashes.insert(hash.clone());
            }
        }
    }
    // A hash can be a language in one index and a texture in another; preserving
    // every non-language use keeps the sweep from breaking a shared object.
    drop_hashes.retain(|hash| !keep_hashes.contains(hash));

    let candidates: Vec<PathBuf> = drop_hashes
        .iter()
        .map(|hash| object_path(&objects_dir, hash))
        .filter(|path| path.is_file())
        .collect();
    let (entries, _) = weigh(candidates);
    let mut sweep = LanguageSweep::default();
    for entry in &entries {
        match std::fs::remove_file(&entry.path) {
            Ok(()) => {
                sweep.files += 1;
                sweep.bytes += entry.frees;
            }
            Err(_) => sweep.failed += 1,
        }
    }
    prune_empty_dirs(&[objects_dir]);
    sweep
}

/// Run [`language_sweep`] on its own thread.
pub fn spawn_language_sweep(root: PathBuf, installed: Vec<String>) -> Receiver<LanguageSweep> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(language_sweep(&root, &installed));
    });
    receiver
}

/// The `lang:` value in an instance's options, or `None` when unknown.
fn version_language(root: &Path, version_dir_name: &str) -> Option<String> {
    let path = root
        .join("versions")
        .join(version_dir_name)
        .join("options.txt");
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("lang:"))
        .map(str::trim)
        .filter(|language| !language.is_empty())
        .map(str::to_string)
}

/// The locale an asset index key names, e.g. `minecraft/lang/zh_cn.json`.
fn asset_language(name: &str) -> Option<String> {
    let mut parts = name.split('/');
    let source = parts.next()?;
    if !source.eq_ignore_ascii_case("minecraft") && !source.eq_ignore_ascii_case("realms") {
        return None;
    }
    if !parts.next()?.eq_ignore_ascii_case("lang") {
        return None;
    }
    let file = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    // `deprecated.json` lives next to real locales but is not one. Every real
    // locale key has a language_region separator.
    stem.contains('_').then(|| stem.to_ascii_lowercase())
}
