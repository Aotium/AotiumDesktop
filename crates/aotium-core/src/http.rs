//! One place that builds HTTP clients.
//!
//! The GUI's login and icon clients, token refresh, Adoptium, aria2, Modrinth and
//! the install/repair workers all build their clients here, so the user agent,
//! timeouts and TLS policy are one decision rather than several.
//!
//! The vendored crates keep their own clients (they are separate workspaces with
//! their own configuration surfaces).

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::error::{Error, Result};

/// How often a streaming download reports its progress.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

/// A metadata request is small; a worker must not hang on it.
const METADATA_TIMEOUT: Duration = Duration::from_secs(30);

/// Adoptium's API sits behind Cloudflare and answers 403 to clients that look
/// like a script, so the agent is not optional. Modrinth also requires a
/// uniquely-identifying agent and asks that it name the project.
const USER_AGENT: &str = concat!(
    "aotium-launcher/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/Aotium/AotiumDesktop)"
);

/// A stalled login poll or version-list request must not hold a worker forever.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// The client used by login and token refresh.
pub fn async_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .build()
        .map_err(|error| Error::internal(t!("core_http_001", error = error).to_string()))
}

/// The client used by the Java runtime downloader.
///
/// `total` caps the whole artifact download, which is why it is a parameter: a
/// metadata request wants seconds, a 200 MB runtime wants minutes.
pub fn blocking_client(total: Duration) -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(15))
        .timeout(total)
        .build()
        .map_err(|error| Error::internal(t!("core_http_002", error = error).to_string()))
}

/// Stream one URL into `dest`, reporting progress as it goes.
///
/// Every dependency downloader (Java, aria2, TinyRemapper, Arthas) reads a
/// blocking response into a file 64 KiB at a time and reports throughput on a
/// fixed interval. The three copies of that loop had already drifted apart —
/// one flushed explicitly, two relied on `drop`, one guessed the total from a
/// manifest — so the loop lives here once. `expected` is the size the manifest
/// promised; it is only used when the server sends no `Content-Length`.
///
/// `progress` receives bytes so far, bytes expected and bytes per second. The
/// caller owns what to do with them (a channel send, a log line).
pub fn download_to_file(
    client: &reqwest::blocking::Client,
    url: &str,
    dest: &Path,
    expected: u64,
    mut progress: impl FnMut(u64, u64, f64),
) -> Result<()> {
    let mut response = client.get(url).send().map_err(|error| {
        Error::network(t!("core_http_003", url = url, error = error).to_string())
    })?;
    let status = response.status();
    if !status.is_success() {
        return Err(Error::network(
            t!("core_http_013", url = url, status = status).to_string(),
        ));
    }
    let total = response.content_length().unwrap_or(expected);
    let mut file = File::create(dest).map_err(|error| {
        Error::io(
            t!("core_http_004", arg1 = dest.display()).to_string(),
            error,
        )
    })?;

    let started = Instant::now();
    let mut last = Instant::now();
    let mut done = 0u64;
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = response
            .read(&mut buffer)
            .map_err(|error| Error::network(t!("core_http_005", error = error).to_string()))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .map_err(|error| Error::io(t!("core_http_006").to_string(), error))?;
        done += read as u64;
        if last.elapsed() >= PROGRESS_INTERVAL {
            let elapsed = started.elapsed().as_secs_f64().max(0.001);
            progress(done, total.max(done), done as f64 / elapsed);
            last = Instant::now();
        }
    }
    // One last sample, so a bar reaches its end even when the transfer finished
    // inside the reporting interval.
    let elapsed = started.elapsed().as_secs_f64().max(0.001);
    progress(done, total.max(done), done as f64 / elapsed);
    file.flush()
        .map_err(|error| Error::io(t!("core_http_007").to_string(), error))
}

/// GET `url` and return its body as text (async).
///
/// A loader profile, a mapping index and Maven metadata are all "fetch a small
/// text document and parse it". Three modules carried their own copy of this
/// request — and of the wording for its two failures — so it lives here once.
pub async fn get_text_async(client: &reqwest::Client, url: &str, what: &str) -> Result<String> {
    let response = client.get(url).send().await.map_err(|error| {
        Error::network(t!("core_http_008", what = what, url = url, error = error).to_string())
    })?;
    if !response.status().is_success() {
        return Err(Error::network(
            t!(
                "core_http_009",
                what = what,
                url = url,
                arg1 = response.status()
            )
            .to_string(),
        ));
    }
    response.text().await.map_err(|error| {
        Error::network(t!("core_http_010", what = what, error = error).to_string())
    })
}

/// The blocking flavour, for workers that already run on their own thread.
///
/// `on_status` receives the log line a failed status deserves; the JDK and
/// Arthas cards put it in their own log pane instead of a shared one.
pub fn get_text_blocking(
    client: &reqwest::blocking::Client,
    url: &str,
    what: &str,
    on_status: impl FnOnce(String),
) -> Result<String> {
    let outcome = client
        .get(url)
        .timeout(METADATA_TIMEOUT)
        .send()
        .and_then(|response| {
            let status = response.status();
            response.text().map(|text| (status, text))
        });
    match outcome {
        Ok((status, text)) if status.is_success() => Ok(text),
        Ok((status, _)) => {
            on_status(t!("core_http_013", url = url, status = status).to_string());
            Err(Error::network(
                t!("core_http_011", what = what, status = status).to_string(),
            ))
        }
        Err(error) => Err(Error::network(
            t!("core_http_012", what = what, error = error).to_string(),
        )),
    }
}

/// Keep log lines readable: show the host and the file name, not the whole URL.
pub fn shorten(url: &str) -> String {
    let without_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let (host, path) = without_scheme
        .split_once('/')
        .unwrap_or((without_scheme, ""));
    let file = path.rsplit('/').next().unwrap_or("");
    if file.is_empty() {
        host.to_string()
    } else {
        format!("{host}/…/{file}")
    }
}

/// Normalise what the user typed into a proxy base.
///
/// `gh-proxy.com`, `https://gh-proxy.com/` and `http://127.0.0.1:8080` all work;
/// anything without a scheme gets `https://`.
pub fn normalize_proxy(input: &str) -> Option<String> {
    let trimmed = input.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    Some(if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    })
}

/// Every URL to try for a `github.com` release asset, in order.
///
/// The direct link comes last: a proxy that is down is a slow download rather
/// than a dead end. Both spellings proxies expect are offered — `proxy/host/…`
/// and `proxy/https://host/…` — because the two are not interchangeable.
pub fn github_candidates(url: &str, proxy: &str) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(proxy) = normalize_proxy(proxy) {
        let bare = url.split_once("://").map_or(url, |(_, rest)| rest);
        urls.push(format!("{proxy}/{bare}"));
        urls.push(format!("{proxy}/{url}"));
    }
    urls.push(url.to_string());
    urls.dedup();
    urls
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_user_agent_names_the_project_for_modrinth() {
        assert!(
            USER_AGENT.contains("https://github.com/Aotium/AotiumDesktop"),
            "{USER_AGENT}"
        );
    }

    #[test]
    fn both_clients_build() {
        assert!(async_client().is_ok());
        assert!(blocking_client(Duration::from_secs(60)).is_ok());
    }

    #[test]
    fn a_proxy_goes_in_front_of_a_github_url_both_ways() {
        let url = "https://github.com/a/b/releases/download/v1/x.zip";
        assert_eq!(github_candidates(url, "  "), [url]);
        let proxied = github_candidates(url, "gh-proxy.com");
        assert_eq!(proxied.len(), 3, "{proxied:?}");
        assert_eq!(
            proxied[0],
            "https://gh-proxy.com/github.com/a/b/releases/download/v1/x.zip"
        );
        assert_eq!(proxied[1], format!("https://gh-proxy.com/{url}"));
        assert_eq!(proxied[2], url);
    }
}
