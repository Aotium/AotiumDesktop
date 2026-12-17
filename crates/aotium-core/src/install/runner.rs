use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_install_with(
    root: PathBuf,
    deps: PathBuf,
    // Where the aria2 list goes (`data/cache`); `None` keeps it in `<root>/list`.
    list_dir: Option<PathBuf>,
    source: Source,
    version: String,
    loader: Loader,
    options: PackInstall,
) -> Receiver<InstallEvent> {
    spawn_worker(move |sender| {
        // A cleanup sweep must not delete libraries while this install writes
        // them. The guard lives for the whole install, not just the setup.
        let _maintenance = crate::task::read();
        let list_dir = list_dir.unwrap_or_else(|| root.join(mdt::plan::LIST_DIR));
        let transferred = Arc::new(AtomicU64::new(0));
        let client = build_client(
            &root,
            &list_dir,
            source,
            sender.clone(),
            transferred.clone(),
        )?;
        let runtime = runtime()?;
        runtime.block_on(async move {
            let loader_version = match loader {
                Loader::None => None,
                Loader::Ornithe => {
                    let http = crate::http::async_client()?;
                    // The picker already fetched this list; a run that did not
                    // go through the picker still must not install blind.
                    crate::ornithe::ensure_supported(&http).await?;
                    if !crate::ornithe::supported(&version) {
                        return Err(Error::missing(
                            t!("core_install_runner_001", version = version).to_string(),
                        ));
                    }
                    let _ = sender.send(InstallEvent::Log(
                        t!("core_install_runner_002", arg1 = loader.label()).to_string(),
                    ));
                    let resolved = crate::ornithe::latest_loader(&http, &version).await?;
                    let _ = sender.send(InstallEvent::Log(
                        t!(
                            "core_install_runner_003",
                            arg1 = loader.label(),
                            resolved = resolved
                        )
                        .to_string(),
                    ));
                    Some(resolved)
                }
                Loader::Fabric => {
                    // The picker never offers Fabric before 1.14, but a pack
                    // install names its own `minecraft` and loader and does not
                    // go through it. Refuse here rather than build an instance
                    // whose loader cannot exist.
                    if !crate::version::fabric_supports(&version) {
                        return Err(Error::missing(
                            t!("core_install_runner_004", version = version).to_string(),
                        ));
                    }
                    let mdt_loader = loader.to_mdt().expect("checked above");
                    let resolved = match &options.loader_version {
                        Some(version) => {
                            let _ = sender.send(InstallEvent::Log(
                                t!(
                                    "core_install_runner_005",
                                    arg1 = loader.label(),
                                    arg2 = version
                                )
                                .to_string(),
                            ));
                            version.clone()
                        }
                        None => {
                            let _ = sender.send(InstallEvent::Log(
                                t!("core_install_runner_006", arg1 = loader.label()).to_string(),
                            ));
                            let resolved =
                                resolve_loader_version(&client, mdt_loader, &version).await?;
                            let _ = sender.send(InstallEvent::Log(
                                t!(
                                    "core_install_runner_007",
                                    arg1 = loader.label(),
                                    arg2 = resolved
                                )
                                .to_string(),
                            ));
                            resolved
                        }
                    };
                    Some(resolved)
                }
            };

            let _ = sender.send(InstallEvent::Log(
                t!(
                    "core_install_runner_008",
                    version = version,
                    arg1 = source.label()
                )
                .to_string(),
            ));

            // MDT writes loader profiles into `<mc>-fabric-<loader>`, which is
            // also the directory an ordinary Fabric install uses. When a pack
            // is staged under its own id, move any such instance aside first
            // and put it back after the generated profile has been moved away.
            // An Ornithe install never stages a pack, so it never collides.
            let standard_id = options.instance_id.as_ref().and_then(|_| {
                if loader != Loader::Fabric {
                    return None;
                }
                loader_version
                    .as_ref()
                    .map(|loader_version| format!("{version}-fabric-{loader_version}"))
            });
            let preserved = match &standard_id {
                Some(id) => preserve_instance(&root, id)?,
                None => None,
            };

            // MDT only resolves metadata and writes the list; nothing is
            // downloaded here. aria2 (or the front-end) consumes the list.
            let plan = match (&loader_version, loader) {
                (_, Loader::Ornithe) => {
                    let planned = crate::ornithe::plan(
                        &client,
                        &version,
                        loader_version.as_deref().unwrap_or_default(),
                    )
                    .await;
                    match planned {
                        // MDT writes the list as part of planning; this plan is
                        // ours, so it has to be written here before aria2 reads
                        // it.
                        Ok(plan) => plan
                            .write(client.root_dir(), &list_dir)
                            .await
                            .map(|_| plan)
                            .map_err(|error| {
                                Error::internal(
                                    t!("core_install_runner_009", error = error).to_string(),
                                )
                            }),
                        Err(error) => Err(error),
                    }
                }
                (None, _) => client
                    .plan_vanilla(&version)
                    .await
                    .map_err(|error| describe(&error)),
                (Some(loader_version), _) => client
                    .plan_loader(
                        &version,
                        loader.to_mdt().expect("checked above"),
                        loader_version,
                    )
                    .await
                    .map_err(|error| describe(&error)),
            };
            let mut plan = match plan {
                Ok(plan) => plan,
                Err(error) => {
                    let _ = restore_instance(preserved);
                    return Err(error);
                }
            };
            if let Some(instance_id) = &options.instance_id {
                if let Err(error) = rename_plan(&mut plan, &root, instance_id) {
                    let _ = restore_instance(preserved);
                    return Err(error);
                }
            }
            restore_instance(preserved)?;
            let mods_added = if options.fabric_api {
                add_api(&mut plan, loader, &version, &sender).await
            } else {
                false
            };
            if let Some(pack) = &options.pack {
                let added = add_pack_files(&mut plan, pack);
                let _ = sender.send(InstallEvent::Log(
                    t!(
                        "core_install_runner_010",
                        added = added,
                        arg1 = plan.entries.len()
                    )
                    .to_string(),
                ));
            }
            // `libraries/` and `assets/` are shared by every version, so a
            // second install of the same Minecraft version — vanilla first, then
            // Fabric — would move the same hundreds of megabytes again. Entries
            // an earlier install already finished are dropped from the list here;
            // `plan` keeps them, because the jar pass below and the integrity
            // record it writes still cover the whole install.
            let mut fetch = plan.clone();
            let skipped = drop_present(&mut fetch, client.root_dir());
            if skipped > 0 {
                let _ = sender.send(InstallEvent::Log(
                    t!("core_install_runner_011", skipped = skipped).to_string(),
                ));
            }

            if mods_added || skipped > 0 {
                // MDT writes the aria2 list before returning the plan, so the
                // extra entries and the dropped ones have to be written back
                // before aria2 reads it.
                fetch
                    .write(client.root_dir(), &list_dir)
                    .await
                    .map_err(|error| {
                        Error::internal(t!("core_install_runner_012", error = error).to_string())
                    })?;
            }
            let files = fetch.entries.len();
            let total_bytes = fetch.total_bytes();
            let list = fetch.path(&list_dir);

            // Whether this run actually replaces the client jar. The remap
            // rewrites it, so it only runs when the jar is fresh: an
            // already-remapped jar must not be remapped a second time.
            let client_entry = PathBuf::from("versions")
                .join(&fetch.id)
                .join(format!("{}.jar", fetch.id));
            let client_replaced = fetch.entries.iter().any(|entry| entry.path == client_entry);

            let _ = sender.send(InstallEvent::Log(
                t!(
                    "core_install_runner_013",
                    files = files,
                    arg1 = crate::discover::human_size(total_bytes)
                )
                .to_string(),
            ));

            // aria2 is what moves the bytes; the plan only says what and where.
            let Some(binary) = crate::aria2::installed(&deps) else {
                return Err(Error::missing(t!("core_install_runner_014").to_string()));
            };
            let _ = sender.send(InstallEvent::Log(
                t!("core_install_runner_015", arg1 = binary.display()).to_string(),
            ));
            let root_dir = root.clone();
            let mut done = 0usize;
            let log = sender.clone();
            let exit =
                crate::aria2::run_list(&binary, &list, &root_dir, std::process::id(), |file| {
                    done += 1;
                    let _ = log.send(InstallEvent::Log(file));
                })
                .map_err(|error| {
                    Error::internal(t!("core_install_runner_016", error = error).to_string())
                })?;
            let _ = sender.send(InstallEvent::Log(
                t!("core_install_runner_017", exit = exit, done = done).to_string(),
            ));

            // One verification, here: the list carries no checksum, so this is the
            // only place a file that was downloaded is judged. The skipped files
            // were judged when they were skipped (`drop_present`), against the
            // same two sources: the plan's hash, or the hash an earlier install
            // recorded for the file it finished with.
            let failed = fetch.verify(client.root_dir()).await;
            if !failed.is_empty() {
                let _ = sender.send(InstallEvent::Log(
                    t!("core_install_runner_018", arg1 = failed.len()).to_string(),
                ));
                for entry in failed.iter().take(3) {
                    let _ = sender.send(InstallEvent::Log(format!("  {}", entry.path.display())));
                }
                return Err(Error::network(
                    t!("core_install_runner_019", arg1 = failed.len()).to_string(),
                ));
            }
            let _ = sender.send(InstallEvent::Log(
                t!("core_install_runner_020", files = files).to_string(),
            ));

            // aria2 fetched the raw Mojang files, so the client jar is still
            // signed and some libraries are sealed. Remapping rewrites game
            // classes, which the JVM refuses in a signed jar, and a sealed
            // package rejects the legacy agent's shim classes. MDT stripped both while
            // it still downloaded the files itself; now the install does it —
            // for every jar on the list, mods included. A jar that keeps its
            // signature is a jar the launcher cannot guarantee, and having two
            // kinds on disk is how a "works for me" bug is born.
            let mut normalized = 0usize;
            for entry in &plan.entries {
                if !entry
                    .path
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .ends_with(".jar")
                {
                    continue;
                }
                if crate::jar::normalize_at(&client.root_dir().join(&entry.path))? {
                    normalized += 1;
                }
            }
            if normalized > 0 {
                let _ = sender.send(InstallEvent::Log(
                    t!("core_install_runner_021", normalized = normalized).to_string(),
                ));
            }

            // Rewrite every class name in the client jar. This runs before the
            // hashes are recorded, so the repair state describes what is
            // actually on disk. A failure here fails the install: there is no
            // unmapped profile to fall back to.
            // A loader profile runs in the loader's namespace, so that is what
            // its jar is rewritten into; the launch tells Fabric the jar is
            // already intermediary and the loader skips its own game-remap pass.
            let target = match loader {
                Loader::Fabric if crate::mappings::has_intermediary(&version) => {
                    crate::mappings::Target::Intermediary
                }
                // Ornithe's loader compares against the same `intermediary`
                // name, but the classes come from Calamus, which names them
                // differently from Fabric's mapping set.
                Loader::Ornithe => crate::mappings::Target::Calamus,
                // A plain install, and a loader on the unobfuscated 26.x line
                // where Fabric has no intermediary to translate to.
                _ => crate::mappings::Target::Named,
            };
            let remap = if client_replaced {
                match remap_client(
                    &root, &deps, &list_dir, source, &version, target, &plan, &sender,
                )
                .await?
                {
                    Some(namespace) => crate::repair::Remap::Namespace(namespace),
                    None => crate::repair::Remap::Unobfuscated,
                }
            } else {
                // The jar was already there; do not claim it was remapped now.
                crate::repair::Remap::Untouched
            };

            // The aria2 list only says what to fetch; natives jars also have to
            // be unpacked, or a pre-1.19 launch looks for a `<id>-natives`
            // directory nothing created.
            let mut unpacked = 0usize;
            for extraction in &plan.extractions {
                unpacked += crate::jar::extract_natives(
                    &client.root_dir().join(&extraction.jar),
                    &client.root_dir().join(&extraction.into),
                )?;
            }
            if unpacked > 0 {
                let _ = sender.send(InstallEvent::Log(
                    t!("core_install_runner_022", unpacked = unpacked).to_string(),
                ));
            }

            if let Some(pack) = &options.pack {
                let written = install_overrides(client.root_dir(), &plan.id, pack)?;
                if written > 0 {
                    let _ = sender.send(InstallEvent::Log(
                        t!("core_install_runner_023", written = written).to_string(),
                    ));
                }
                crate::modpack::write_metadata(client.root_dir(), &plan.id, pack)?;
            }

            // The game writes its language choice in `options.txt` under its
            // own game directory, which for Aotium is the version directory.
            // Setting it here means a fresh install opens in Simplified Chinese
            // without a first-launch trip through the language menu.
            let language = language_code(client.root_dir(), &plan.id, &version);
            set_language(client.root_dir(), &plan.id, language)?;
            let _ = sender.send(InstallEvent::Log(
                t!("core_install_runner_024", language = language).to_string(),
            ));

            // Record the final hash of every jar now that normalization and the
            // remap are done. A repair checks jars against this file; the plan's
            // Mojang SHA-1 only describes the raw download.
            crate::repair::record_install_jars(client.root_dir(), &plan, remap)?;

            let _ = sender.send(InstallEvent::Finished {
                version: plan.id.clone(),
                loader: loader_version.map(|v| format!("{} {v}", loader.label())),
                bytes: total_bytes,
            });
            Ok(())
        })
    })
}
