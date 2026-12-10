//! Where a player's skin texture comes from.
//!
//! Mojang's session server publishes a profile for every real (Microsoft) UUID,
//! with the skin URL among its signed `textures` property. The endpoint needs no
//! token — the UUID is public — but an offline identity has no profile at all,
//! which is exactly why the launcher only draws a skin for a signed-in session.

use base64::Engine as _;

use crate::error::{Error, Result};

const PROFILE: &str = "https://sessionserver.mojang.com/session/minecraft/profile";

/// Download the skin PNG for `uuid`.
///
/// Fails with a network error when the player has no skin or the texture host is
/// unreachable; the caller keeps whatever it cached last time.
pub fn fetch(client: &reqwest::blocking::Client, uuid: &str) -> Result<Vec<u8>> {
    let profile: serde_json::Value = client
        .get(format!("{PROFILE}/{uuid}"))
        .send()
        .and_then(|response| response.error_for_status())
        .map_err(|error| Error::network(format!("读取玩家档案失败：{error}")))?
        .json()
        .map_err(|error| Error::network(format!("玩家档案不是 JSON：{error}")))?;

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
        .ok_or_else(|| Error::network("玩家档案里没有皮肤属性"))?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| Error::network(format!("皮肤属性不是 base64：{error}")))?;
    let textures: serde_json::Value = serde_json::from_slice(&decoded)
        .map_err(|error| Error::network(format!("皮肤属性不是 JSON：{error}")))?;
    let url = textures
        .get("textures")
        .and_then(|textures| textures.get("SKIN"))
        .and_then(|skin| skin.get("url"))
        .and_then(|url| url.as_str())
        .ok_or_else(|| Error::network("玩家没有设置皮肤"))?;

    // Mojang still hands out `http://` texture URLs. The host serves https, and
    // plain http is blocked on some networks, so ask for the secure scheme.
    let url = match url.strip_prefix("http://") {
        Some(rest) => format!("https://{rest}"),
        None => url.to_string(),
    };

    let png = client
        .get(&url)
        .send()
        .and_then(|response| response.error_for_status())
        .map_err(|error| Error::network(format!("下载皮肤失败：{error}")))?
        .bytes()
        .map_err(|error| Error::network(format!("读取皮肤失败：{error}")))?;
    Ok(png.to_vec())
}
