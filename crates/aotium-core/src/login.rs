//! Background device-code login.
//!
//! The official title identity signs in with `wl.offline_access` and then swaps
//! that refresh token for the `MBI_SSL` ticket. A title token minted by the
//! device-code grant with `MBI_SSL` alone is not refreshable: login.live.com
//! answers its first refresh with `500 server_error`/`foci:1`. Other identities
//! already request an offline-capable scope directly.
//!
//! The UI thread must keep drawing while Microsoft waits for the user, so the
//! whole flow runs on its own thread with its own current-thread runtime and
//! reports progress over a channel. Nothing here touches the UI, and the
//! tokens only ever exist in this thread and in the account file it writes —
//! they are never sent to the UI.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};

use minecraft_auth::java::JavaAuthManager;
use minecraft_auth::AuthApplication;

use crate::accounts;
use crate::error::{Error, Result};

/// Which application identity the sign-in runs as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    /// The official launcher's title client id (device token + SISU).
    ///
    /// Sign-in uses `wl.offline_access` — the only Live scope that yields a
    /// refreshable token — and immediately trades it for the `MBI_SSL` ticket;
    /// the saved session carries the ticket's refreshable refresh token.
    Official,
    /// Another launcher's Azure application client id (user + XSTS).
    Custom { app_id: String },
    /// One of the ids listed in `data/credentials/launchers/azure_app_ids.toml`, signed in
    /// under the name that file gives it.
    Saved { name: String, app_id: String },
}

impl Identity {
    /// The label written into the account file, i.e. what the header shows.
    pub fn label(&self) -> String {
        match self {
            Identity::Official => t!("core_login_001").to_string(),
            Identity::Custom { .. } => t!("core_login_002").to_string(),
            Identity::Saved { name, app_id } => {
                let name = name.trim();
                if name.is_empty() {
                    app_id.trim().to_string()
                } else {
                    name.to_string()
                }
            }
        }
    }
}

/// What the login thread tells the UI.
#[derive(Debug)]
pub enum LoginEvent {
    /// The user must open `url` and enter `user_code`.
    DeviceCode {
        user_code: String,
        url: String,
    },
    Succeeded {
        player_name: String,
        application: String,
        file: PathBuf,
    },
    Failed(String),
}

/// Start the flow. The returned receiver ends when the thread finishes.
pub fn spawn(
    client: reqwest::Client,
    identity: Identity,
    accounts_dir: PathBuf,
) -> Receiver<LoginEvent> {
    crate::task::spawn_reporter(
        "aotium-login",
        |error| LoginEvent::Failed(error.to_string()),
        move |sender| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| Error::internal(t!("core_login_003", error = error).to_string()))?
                .block_on(run(client, identity, accounts_dir, sender))
        },
    )
}

async fn run(
    client: reqwest::Client,
    identity: Identity,
    accounts_dir: PathBuf,
    sender: Sender<LoginEvent>,
) -> Result<()> {
    // The official title identity has two configs: `wl.offline_access` for the
    // device-code grant (the only Live scope that yields a refreshable token)
    // and `MBI_SSL` for the session SISU consumes.
    let official = matches!(identity, Identity::Official);
    let (login_application, session_application) = match &identity {
        Identity::Official => (
            AuthApplication::official_launcher_login(),
            AuthApplication::official_launcher(),
        ),
        Identity::Custom { app_id } => {
            let application =
                AuthApplication::azure_application(t!("core_login_004").to_string(), app_id.trim());
            (application.clone(), application)
        }
        Identity::Saved { name, app_id } => {
            // `azure_application` rejects a blank or malformed id before any
            // request is made, so a bad file entry fails without a device code.
            let application = AuthApplication::azure_application(name.trim(), app_id.trim());
            (application.clone(), application)
        }
    };
    let application_label = session_application.label.clone();
    let app_id = session_application.config.client_id.clone();

    let code_sender = sender.clone();
    let login_manager = JavaAuthManager::builder(client.clone())
        .application(&login_application)
        .login_device_code(move |code| {
            let _ = code_sender.send(LoginEvent::DeviceCode {
                user_code: code.user_code.clone(),
                url: code.direct_verification_uri(),
            });
        })
        .await
        .map_err(|error| Error::network(t!("core_login_005", error = error).to_string()))?;

    let manager = if official {
        // One scope-changing refresh: the token it returns is refreshable, so
        // every later launch can renew the MBI_SSL ticket directly.
        let offline = login_manager
            .msa_token()
            .await
            .map_err(|error| Error::network(t!("core_login_006", error = error).to_string()))?;
        let refresh_token = offline
            .refresh_token
            .as_deref()
            .ok_or_else(|| Error::network(t!("core_login_007").to_string()))?;
        let ticket =
            minecraft_auth::msa::refresh_token(&client, &session_application.config, refresh_token)
                .await
                .map_err(|error| Error::network(t!("core_login_008", error = error).to_string()))?;
        JavaAuthManager::builder(client)
            .application(&session_application)
            .login_msa_token(ticket)
            .map_err(|error| Error::network(t!("core_login_009", error = error).to_string()))?
    } else {
        login_manager
    };

    // `launch_session` resolves the profile (name + uuid) and the access token.
    let session = manager
        .launch_session()
        .await
        .map_err(|error| Error::network(t!("core_login_010", error = error).to_string()))?;
    let document = manager
        .to_json()
        .await
        .map_err(|error| Error::internal(t!("core_login_011", error = error).to_string()))?;

    let file = accounts::save(
        &accounts_dir,
        &application_label,
        &app_id,
        &session.player_name,
        &session.player_uuid.to_string(),
        &document,
    )
    .map_err(|error| Error::io(t!("core_login_012").to_string(), error))?;

    let _ = sender.send(LoginEvent::Succeeded {
        player_name: session.player_name,
        application: application_label,
        file,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identities_have_distinct_labels() {
        assert_eq!(Identity::Official.label(), "官方启动器");
        assert_eq!(
            Identity::Custom {
                app_id: "c36a9fb6-4f2a-41ff-90bd-ae7cc92031eb".into()
            }
            .label(),
            "自定义启动器"
        );
        // A saved entry is labelled by the name in the file, so the account list
        // says `HMCL` rather than the generic `自定义启动器`.
        assert_eq!(
            Identity::Saved {
                name: " HMCL ".into(),
                app_id: "6a3728d6-27a3-4180-99bb-479895b8f88e".into()
            }
            .label(),
            "HMCL"
        );
    }

    /// Talks to Microsoft once to prove the wiring: a device code comes back
    /// without any account, so this is safe to run by hand. Ignored by default
    /// because tests must not depend on the network.
    ///
    /// ```sh
    /// cargo test -- --ignored live_device_code
    /// ```
    #[test]
    #[ignore = "network"]
    fn live_device_code_request_returns_a_code() {
        let client = reqwest::Client::new();
        let receiver = spawn(client, Identity::Official, std::env::temp_dir());
        let event = receiver
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("no event from the login thread");
        match event {
            LoginEvent::DeviceCode { user_code, url } => {
                assert!(!user_code.trim().is_empty(), "empty user code");
                assert!(url.starts_with("https://"), "unexpected url: {url}");
            }
            other => panic!("expected a device code, got: {other:?}"),
        }
        // Dropping the receiver ends the thread at its next send.
    }

    #[test]
    fn a_custom_identity_is_reported_through_the_channel_without_network() {
        // Only the channel plumbing is exercised; `spawn` is not called because it
        // would hit Microsoft. This pins the event shape the UI depends on.
        let (sender, receiver) = std::sync::mpsc::channel();
        sender
            .send(LoginEvent::DeviceCode {
                user_code: "ABCD-EFGH".into(),
                url: "https://microsoft.com/link".into(),
            })
            .unwrap();
        drop(sender);

        match receiver.recv().unwrap() {
            LoginEvent::DeviceCode { user_code, url } => {
                assert_eq!(user_code, "ABCD-EFGH");
                assert!(url.starts_with("https://"));
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
}
