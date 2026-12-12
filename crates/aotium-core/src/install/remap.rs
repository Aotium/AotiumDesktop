use super::*;

/// Rewrite the freshly installed client jar into readable class names.
///
/// Every failure is returned: the install reports the version as failed rather
/// than leaving an unmapped instance behind.
#[allow(clippy::too_many_arguments)]
pub(super) async fn remap_client(
    root: &std::path::Path,
    deps: &std::path::Path,
    cache: &std::path::Path,
    source: Source,
    version: &str,
    target: crate::mappings::Target,
    plan: &mdt::plan::DownloadPlan,
    sender: &Sender<InstallEvent>,
) -> Result<Option<&'static str>> {
    let jar = root
        .join("versions")
        .join(&plan.id)
        .join(format!("{}.jar", plan.id));
    if !jar.is_file() {
        return Err(Error::missing(format!(
            "重映射：找不到客户端 jar {}",
            jar.display()
        )));
    }
    let log = sender.clone();
    remap_jar(
        root,
        deps,
        cache,
        source,
        version,
        target,
        &jar,
        library_classpath(root, plan),
        move |line| {
            let _ = log.send(InstallEvent::Log(line));
        },
    )
    .await
}

/// The library jars a plan links against, as the remapper's classpath.
///
/// They let it see which methods override something outside the mappings
/// (`toString`, interface defaults), so those are recognised instead of renamed
/// by accident.
pub(crate) fn library_classpath(
    root: &std::path::Path,
    plan: &mdt::plan::DownloadPlan,
) -> Vec<PathBuf> {
    let libraries = root.join("libraries");
    plan.entries
        .iter()
        .map(|entry| root.join(&entry.path))
        .filter(|path| {
            path.starts_with(&libraries)
                && path.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("jar"))
        })
        .collect()
}

/// Rewrite `jar` with the mappings for `mc_version`.
///
/// Shared by install and repair: both end with a freshly downloaded client jar
/// that has to be remapped before its hash is recorded, and neither may leave an
/// unmapped jar behind. The mappings are resolved by version — Mojang's ProGuard
/// file from the version JSON (1.14.4+), or Feather's Tiny v2 file for the older,
/// MCP-era releases; a version whose JSON has no mappings and is not that old is
/// already unobfuscated and is left alone.
///
/// `target` selects the namespace: `named` for a plain install, `intermediary`
/// for a Fabric profile, Calamus for an Ornithe one. A loader profile has to be
/// in the loader's own runtime namespace, and the jar is stamped with it
/// afterwards so the launch knows to declare it
/// (`fabric.gameMappingNamespace`) and the loader skips remapping.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn remap_jar(
    root: &std::path::Path,
    deps: &std::path::Path,
    cache: &std::path::Path,
    source: Source,
    mc_version: &str,
    target: crate::mappings::Target,
    jar: &std::path::Path,
    classpath: Vec<PathBuf>,
    log: impl Fn(String) + Send + 'static,
) -> Result<Option<&'static str>> {
    let client = MdtClient::builder()
        .mirror(source.to_mdt())
        .root_dir(root)
        .list_dir(cache)
        .build()
        .map_err(|error| Error::internal(format!("重映射：无法初始化下载器：{error}")))?;
    // Calamus comes from Ornithe's own Maven and covers versions Mojang's
    // manifest no longer lists, so the version JSON is only needed for the
    // mapping sets that quote it (Mojang's ProGuard file).
    let json = if target == crate::mappings::Target::Calamus {
        None
    } else {
        let (_, json) =
            mdt::manifest::fetch_version_json(client.downloader(), client.mirror(), mc_version)
                .await
                .map_err(|error| {
                    Error::network(format!("重映射：无法读取 {mc_version} 的版本清单：{error}"))
                })?;
        Some(json)
    };
    let http = crate::http::async_client()?;
    let Some(mappings) = crate::mappings::resolve(
        mc_version,
        target,
        json.as_ref(),
        cache,
        client.mirror(),
        &http,
    )
    .await?
    else {
        log(format!("重映射：{mc_version} 的核心文件没有混淆，跳过"));
        return Ok(None);
    };

    let (java, _) = crate::launch::find_java(&deps.join(crate::paths::JAVA))?;
    let tool = crate::tinyremapper::installed(deps)
        .ok_or_else(|| Error::missing("还没安装 TinyRemapper，请先在依赖页安装它".to_string()))?;
    log(format!(
        "重映射：{}（{} 个库）…",
        mappings.label,
        classpath.len()
    ));
    let request = crate::remap::Request {
        java,
        tool,
        input: jar.to_path_buf(),
        mappings: mappings.path,
        from: mappings.from.to_string(),
        to: mappings.to.to_string(),
        classpath,
    };
    let namespace = mappings.to;
    tokio::task::spawn_blocking(move || {
        crate::remap::run(&request, log)?;
        Ok::<_, Error>(())
    })
    .await
    .map_err(|error| Error::internal(format!("重映射线程异常结束：{error}")))??;
    // The launch reads this to know what the jar already is; a loader profile
    // rewritten into `intermediary` must say so, or the loader remaps it again
    // from `official` and finds nothing.
    crate::jar::stamp_mapping_namespace(jar, namespace)?;
    Ok(Some(namespace))
}

/// Add the loader's API jar to the download list.
///
/// Fabric brings Fabric API, Ornithe brings the Standard Libraries. Returns
/// whether the plan grew, because the caller has to write the aria2 list again
/// when it did: MDT wrote it before this step ran.
///
/// Nothing here can fail the install. The API is mandatory in the sense that
/// every loader install asks for it, but a metadata or network hiccup must not
/// throw away the several hundred megabytes that are about to be downloaded, so
/// a failure is reported loudly and the install continues without it.
pub(super) async fn add_api(
    plan: &mut mdt::plan::DownloadPlan,
    loader: Loader,
    mc_version: &str,
    sender: &Sender<InstallEvent>,
) -> bool {
    match loader {
        Loader::Fabric => add_fabric_api(plan, mc_version, sender).await,
        Loader::Ornithe => add_osl(plan, mc_version, sender).await,
        Loader::None => false,
    }
}

/// The Ornithe Standard Libraries bundle.
async fn add_osl(
    plan: &mut mdt::plan::DownloadPlan,
    mc_version: &str,
    sender: &Sender<InstallEvent>,
) -> bool {
    let _ = sender.send(InstallEvent::Log("Ornithe 标准库：解析版本…".to_string()));
    let osl = match crate::ornithe::osl(mc_version).await {
        Ok(Some(osl)) => osl,
        Ok(None) => {
            let _ = sender.send(InstallEvent::Log(format!(
                "Ornithe 标准库：没有适用于 {mc_version} 的版本 —— 未安装（缺少 API 的模组会报错）"
            )));
            return false;
        }
        Err(error) => {
            let _ = sender.send(InstallEvent::Log(format!(
                "Ornithe 标准库：获取失败（{error}）—— 未安装（缺少 API 的模组会报错）"
            )));
            return false;
        }
    };
    let _ = sender.send(InstallEvent::Log(format!(
        "Ornithe 标准库 {}（{}）",
        osl.version,
        crate::discover::human_size(osl.size)
    )));
    push_mod(
        plan,
        ModFile {
            name: osl.file_name(),
            url: osl.url,
            size: osl.size,
            sha1: osl.sha1,
        },
    )
}

async fn add_fabric_api(
    plan: &mut mdt::plan::DownloadPlan,
    mc_version: &str,
    sender: &Sender<InstallEvent>,
) -> bool {
    let _ = sender.send(InstallEvent::Log("Fabric API：解析版本…".to_string()));
    let api = match crate::fabric_api::resolve(mc_version).await {
        Ok(Some(api)) => api,
        Ok(None) => {
            let _ = sender.send(InstallEvent::Log(format!(
                "Fabric API：没有适用于 {mc_version} 的版本 —— 未安装（缺少 API 的模组会报错）"
            )));
            return false;
        }
        Err(error) => {
            let _ = sender.send(InstallEvent::Log(format!(
                "Fabric API：获取失败（{error}）—— 未安装（缺少 API 的模组会报错）"
            )));
            return false;
        }
    };
    let _ = sender.send(InstallEvent::Log(format!(
        "Fabric API {}（{}，{}）",
        api.version,
        api.origin.label(),
        crate::discover::human_size(api.size)
    )));
    push_mod(
        plan,
        ModFile {
            name: api.file_name(),
            url: api.url,
            size: api.size,
            sha1: api.sha1,
        },
    )
}
