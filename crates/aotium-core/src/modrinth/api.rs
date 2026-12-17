use super::*;

pub(super) fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::internal(t!("core_modrinth_api_001", error = error).to_string()))
}

// ---- HTTP ----------------------------------------------------------------

pub(super) async fn search(
    client: &reqwest::Client,
    game_version: &str,
    query: &str,
) -> Result<Vec<SearchHit>> {
    let environments = CLIENT_ENVIRONMENTS
        .iter()
        .map(|value| format!("\"environment:{value}\""))
        .collect::<Vec<_>>()
        .join(",");
    let facets = format!(
        "[[\"categories:fabric\"],[\"versions:{game_version}\"],[\"project_type:mod\"],[{environments}]]"
    );
    // An empty query means "browse": the downloads index is what a player
    // expects to see on first open. A typed query keeps relevance ordering.
    let index = if query.trim().is_empty() {
        "downloads"
    } else {
        "relevance"
    };
    let limit = SEARCH_LIMIT.to_string();
    let url = query_url(
        &format!("{API}/search"),
        &[
            ("query", query),
            ("facets", facets.as_str()),
            ("index", index),
            ("limit", limit.as_str()),
        ],
    )?;
    let response =
        client.get(url).send().await.map_err(|error| {
            Error::network(t!("core_modrinth_api_002", error = error).to_string())
        })?;
    let response = success(response, t!("core_modrinth_api_003").as_ref()).await?;
    let parsed: SearchResponse = response
        .json()
        .await
        .map_err(|error| Error::network(t!("core_modrinth_api_004", error = error).to_string()))?;
    Ok(parsed
        .hits
        .into_iter()
        .filter(|hit| {
            hit.game_versions.is_empty()
                || hit.game_versions.iter().any(|value| value == game_version)
        })
        .filter(|hit| {
            hit.environment.is_empty()
                || hit
                    .environment
                    .iter()
                    .any(|value| is_client_environment(value))
        })
        .collect())
}

pub(super) async fn search_packs(client: &reqwest::Client, query: &str) -> Result<Vec<SearchHit>> {
    let facets = "[[\"categories:fabric\"],[\"project_type:modpack\"]]";
    let index = if query.trim().is_empty() {
        "downloads"
    } else {
        "relevance"
    };
    let limit = SEARCH_LIMIT.to_string();
    let url = query_url(
        &format!("{API}/search"),
        &[
            ("query", query),
            ("facets", facets),
            ("index", index),
            ("limit", limit.as_str()),
        ],
    )?;
    let response =
        client.get(url).send().await.map_err(|error| {
            Error::network(t!("core_modrinth_api_005", error = error).to_string())
        })?;
    let response = success(response, t!("core_modrinth_api_006").as_ref()).await?;
    let parsed: SearchResponse = response
        .json()
        .await
        .map_err(|error| Error::network(t!("core_modrinth_api_007", error = error).to_string()))?;
    Ok(parsed
        .hits
        .into_iter()
        .filter(|hit| hit.project_type == "modpack")
        .filter(|hit| hit.categories.iter().any(|value| value == "fabric"))
        // A pack that also advertises Forge/NeoForge/Quilt is not a Fabric-only
        // pack; its version list would be empty, so it is not a row at all.
        .filter(|hit| {
            !hit.categories.iter().any(|value| {
                matches!(
                    value.as_str(),
                    "forge" | "neoforge" | "quilt" | "liteloader" | "risugami"
                )
            })
        })
        .collect())
}

/// Modpack versions that are Fabric and carry a `.mrpack` file.
///
/// The search facet already asks for Fabric, but a project can publish a Forge
/// pack later; the version filter is what keeps that row out of the picker.
pub(super) async fn pack_versions_for_project(
    client: &reqwest::Client,
    project_id: &str,
) -> Result<Vec<Version>> {
    let url = query_url(
        &format!("{API}/project/{project_id}/version"),
        &[("loaders", "[\"fabric\"]"), ("include_changelog", "false")],
    )?;
    let response =
        client.get(url).send().await.map_err(|error| {
            Error::network(t!("core_modrinth_api_008", error = error).to_string())
        })?;
    let response = success(response, t!("core_modrinth_api_009").as_ref()).await?;
    let mut versions: Vec<Version> = response
        .json()
        .await
        .map_err(|error| Error::network(t!("core_modrinth_api_010", error = error).to_string()))?;
    versions.retain(|version| {
        version.pack_file().is_some()
            && version.loaders.iter().any(|loader| loader == "fabric")
            && !version
                .loaders
                .iter()
                .any(|loader| matches!(loader.as_str(), "forge" | "neoforge" | "quilt"))
    });
    versions.sort_by(|a, b| b.date_published.cmp(&a.date_published));
    Ok(versions)
}

pub(super) async fn versions_for_project(
    client: &reqwest::Client,
    project_id: &str,
    game_version: &str,
) -> Result<Vec<Version>> {
    let loaders = "[\"fabric\"]".to_string();
    let games = format!("[\"{game_version}\"]");
    let url = query_url(
        &format!("{API}/project/{project_id}/version"),
        &[
            ("loaders", loaders.as_str()),
            ("game_versions", games.as_str()),
            ("include_changelog", "false"),
        ],
    )?;
    let response =
        client.get(url).send().await.map_err(|error| {
            Error::network(t!("core_modrinth_api_011", error = error).to_string())
        })?;
    let response = success(response, t!("core_modrinth_api_012").as_ref()).await?;
    let mut versions: Vec<Version> = response
        .json()
        .await
        .map_err(|error| Error::network(t!("core_modrinth_api_013", error = error).to_string()))?;
    versions.retain(|version| {
        version.primary_file().is_some()
            && version.loaders.iter().any(|loader| loader == "fabric")
            && version
                .game_versions
                .iter()
                .any(|game| game == game_version)
            && version.is_client_compatible()
    });
    versions.sort_by(|a, b| b.date_published.cmp(&a.date_published));
    Ok(versions)
}

pub(super) async fn version_by_id(client: &reqwest::Client, version_id: &str) -> Result<Version> {
    let url = format!("{API}/version/{version_id}");
    let response =
        client.get(&url).send().await.map_err(|error| {
            Error::network(t!("core_modrinth_api_014", error = error).to_string())
        })?;
    success(response, t!("core_modrinth_api_015").as_ref())
        .await?
        .json()
        .await
        .map_err(|error| Error::network(t!("core_modrinth_api_016", error = error).to_string()))
}

pub(super) fn query_url(base: &str, params: &[(&str, &str)]) -> Result<reqwest::Url> {
    let mut url = reqwest::Url::parse(base)
        .map_err(|error| Error::internal(t!("core_modrinth_api_017", error = error).to_string()))?;
    {
        let mut pairs = url.query_pairs_mut();
        for (key, value) in params {
            pairs.append_pair(key, value);
        }
    }
    Ok(url)
}

pub(super) async fn success(response: reqwest::Response, what: &str) -> Result<reqwest::Response> {
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    let body = body.chars().take(240).collect::<String>();
    Err(Error::network(
        t!(
            "core_modrinth_api_018",
            what = what,
            status = status,
            body = body
        )
        .to_string(),
    ))
}
