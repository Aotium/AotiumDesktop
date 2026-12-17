//! Where a player's textures come from.
//!
//! Mojang's session server publishes a profile for every real (Microsoft) UUID,
//! with the skin and cape URLs among its signed `textures` property. The
//! endpoint needs no token — the UUID is public — but an offline identity has no
//! profile at all, which is exactly why the launcher only draws a player for a
//! signed-in session.

use base64::Engine as _;

use crate::error::{Error, Result};

const PROFILE: &str = "https://sessionserver.mojang.com/session/minecraft/profile";

/// The PNGs a profile points at.
pub struct Textures {
    /// The player's skin. Every profile has one.
    pub skin: Vec<u8>,
    /// The cape, when the profile declares one. `None` means the player has no
    /// cape, which is different from "the download failed" (an error).
    pub cape: Option<Vec<u8>>,
}

/// Download the skin (and cape, if any) for `uuid`.
///
/// Fails with a network error when the profile or a texture cannot be read; the
/// caller keeps whatever it cached last time.
pub fn fetch(client: &reqwest::blocking::Client, uuid: &str) -> Result<Textures> {
    let profile: serde_json::Value = client
        .get(format!("{PROFILE}/{uuid}"))
        .send()
        .and_then(|response| response.error_for_status())
        .map_err(|error| Error::network(t!("core_skin_001", error = error).to_string()))?
        .json()
        .map_err(|error| Error::network(t!("core_skin_002", error = error).to_string()))?;

    // The property's value is base64 of another JSON document, which holds the
    // signed texture URLs.
    let encoded = profile
        .get("properties")
        .and_then(|properties| properties.as_array())
        .and_then(|properties| {
            properties.iter().find(|property| {
                property.get("name").and_then(|name| name.as_str()) == Some("textures")
            })
        })
        .and_then(|property| property.get("value"))
        .and_then(|value| value.as_str())
        .ok_or_else(|| Error::network(t!("core_skin_003").to_string()))?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| Error::network(t!("core_skin_004", error = error).to_string()))?;
    let textures: serde_json::Value = serde_json::from_slice(&decoded)
        .map_err(|error| Error::network(t!("core_skin_005", error = error).to_string()))?;
    let texture_url = |kind: &str| {
        textures
            .get("textures")
            .and_then(|textures| textures.get(kind))
            .and_then(|texture| texture.get("url"))
            .and_then(|url| url.as_str())
            .map(secure)
    };

    let skin =
        texture_url("SKIN").ok_or_else(|| Error::network(t!("core_skin_006").to_string()))?;
    let cape = texture_url("CAPE")
        .map(|url| download(client, &url, t!("core_skin_007").as_ref()))
        .transpose()?;
    Ok(Textures {
        skin: download(client, &skin, t!("core_skin_008").as_ref())?,
        cape,
    })
}

/// Mojang still hands out `http://` texture URLs. The host serves https, and
/// plain http is blocked on some networks, so ask for the secure scheme.
fn secure(url: &str) -> String {
    match url.strip_prefix("http://") {
        Some(rest) => format!("https://{rest}"),
        None => url.to_string(),
    }
}

fn download(client: &reqwest::blocking::Client, url: &str, what: &str) -> Result<Vec<u8>> {
    let png = client
        .get(url)
        .send()
        .and_then(|response| response.error_for_status())
        .map_err(|error| {
            Error::network(t!("core_skin_009", what = what, error = error).to_string())
        })?
        .bytes()
        .map_err(|error| {
            Error::network(t!("core_skin_010", what = what, error = error).to_string())
        })?;
    Ok(png.to_vec())
}
