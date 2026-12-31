//! SSH transport + authentication driver.
//!
//! Single home for the auth dispatch that was previously duplicated across
//! `connect_and_authenticate`, the jump-host target leg, and the SFTP task.
//! Keyboard-interactive (2FA) fallback lives here too.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::config::ResolvedAuth;

use super::port_forward::PortForwardConfig;

use super::auth_prompt::{AuthPromptBridge, AuthPromptField, PromptError};
use super::session::SshClient;

/// Cap on keyboard-interactive rounds. Real servers use 1-3; a malicious
/// or buggy server sending endless 0-prompt info rounds must not hang the
/// auth task forever.
pub const MAX_KBDINT_ROUNDS: usize = 20;

/// Budget for the SSH banner/key-exchange leg once TCP is established — a
/// server that accepts the connection but never completes the handshake
/// must not hang the connect task. Applies to direct dials and proxied
/// tunnels alike.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Bound on one authentication round-trip (method attempt, kbd-int round).
/// Only server responses are bounded — the interactive prompt wait through
/// the bridge is deliberately exempt, so a user taking their time on a
/// 2FA code is never penalized.
const AUTH_ROUNDTRIP_TIMEOUT: Duration = Duration::from_secs(30);

/// How `check_server_key` treats host keys.
///
/// * `Learn` — production behavior: known keys pass, unknown keys are
///   auto-added to known_hosts, changed keys are a hard MITM error.
/// * `AcceptAll` — accept any key without touching known_hosts.
///   Only reachable through [`open_ssh_connection`] — tests only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyPolicy {
    Learn,
    AcceptAll,
}

/// The transport config for a real TCP leg: keepalive mapping plus
/// `TCP_NODELAY`. russh defaults `nodelay` to false (Nagle active), which
/// is the classic interactive-session lag: a keystroke packet sits in the
/// local socket waiting for Nagle/delayed-ACK before it leaves, so typing
/// in a remote pane (vim, shells) feels rubber-banded. OpenSSH sets
/// TCP_NODELAY for interactive sessions for the same reason.
fn client_config(keepalive: Option<(Duration, usize)>) -> russh::client::Config {
    let mut config = russh::client::Config {
        nodelay: true,
        ..Default::default()
    };
    if let Some((interval, max)) = keepalive {
        config.keepalive_interval = Some(interval);
        config.keepalive_max = max;
    }
    config
}

/// Open the transport (TCP + key exchange) without authenticating.
///
/// `keepalive` mirrors the previous per-caller russh configs: the direct
/// path always used (15s, 30); the jump-target leg only enables it when
/// the configured interval is > 0. The `usize` is russh's `keepalive_max`.
///
/// When `proxy` is set, the TCP leg goes through the proxy first (HTTP
/// CONNECT or SOCKS5 tunnel) and the SSH handshake runs over the tunnel.
pub async fn open_ssh_connection(
    host: &str,
    port: u16,
    policy: HostKeyPolicy,
    keepalive: Option<(Duration, usize)>,
    remote_forwards: Arc<Mutex<Vec<PortForwardConfig>>>,
    proxy: Option<&crate::config::ResolvedProxy>,
) -> Result<russh::client::Handle<SshClient>, String> {
    let config = Arc::new(client_config(keepalive));

    let client = SshClient::with_policy(host, port, policy, remote_forwards);

    match proxy {
        // Direct: bounded dial (per-attempt budget + Happy Eyeballs race),
        // then the SSH handshake over the established stream.
        None => match super::dial::connect(host, port).await {
            Ok(stream) => russh_handshake(config, stream, client, host, port).await,
            Err(e) => Err(e.to_string()),
        },
        Some(proxy) => {
            let stream = super::proxy::connect_through_proxy(proxy, host, port)
                .await
                .map_err(|e| format!("Proxy connect failed: {}", e))?;
            russh_handshake(config, stream, client, host, port).await
        }
    }
}

/// Classify a handshake failure: a changed host key is a hard MITM error
/// with its own message; anything else keeps the established
/// "Connect failed" prefix.
fn connect_error(msg: String, host: &str, port: u16) -> String {
    if msg.contains("KeyChanged") || msg.contains("key changed") {
        format!("Host key verification failed: server key has changed for {host}:{port}.\nThis could indicate a MITM attack.\nRemove the old key from ~/.ssh/known_hosts to connect.")
    } else {
        format!("Connect failed: {msg}")
    }
}

/// Run the SSH handshake (banner + KEX + server key check) over an
/// established stream, bounded by [`HANDSHAKE_TIMEOUT`]. Shared by the
/// direct path (after [`super::dial::connect`]) and proxied tunnels.
async fn russh_handshake(
    config: Arc<russh::client::Config>,
    stream: tokio::net::TcpStream,
    client: SshClient,
    host: &str,
    port: u16,
) -> Result<russh::client::Handle<SshClient>, String> {
    match tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        russh::client::connect_stream(config, stream, client),
    )
    .await
    {
        Ok(Ok(handle)) => Ok(handle),
        Ok(Err(e)) => Err(connect_error(e.to_string(), host, port)),
        Err(_elapsed) => Err(format!(
            "SSH handshake with {host}:{port} timed out after {} s — the server accepted \
             the TCP connection but never completed the SSH banner/key exchange.",
            HANDSHAKE_TIMEOUT.as_secs()
        )),
    }
}

/// One authentication round-trip, bounded by [`AUTH_ROUNDTRIP_TIMEOUT`]:
/// a server that accepted TCP and KEX but goes quiet mid-auth (throttling,
/// dead link) must not hang the auth task forever. Prompt waits through
/// the bridge are deliberately NOT bounded here — they wait for a human.
async fn bounded_auth<T>(
    fut: impl std::future::Future<Output = Result<T, russh::Error>>,
) -> Result<T, String> {
    match tokio::time::timeout(AUTH_ROUNDTRIP_TIMEOUT, fut).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => Err(format!("Auth error: {e}")),
        Err(_elapsed) => Err(
            "Authentication timed out: the server stopped responding during authentication."
                .to_string(),
        ),
    }
}

/// Authenticate an open transport:
/// 1. try the configured method (password / publickey);
/// 2. on failure, if the server advertises keyboard-interactive, fall
///    back to it (RFC 4256) — surfacing each prompt round to the user
///    through the bridge (2FA / OTP servers).
pub async fn authenticate(
    handle: &mut russh::client::Handle<SshClient>,
    username: &str,
    auth: &ResolvedAuth,
    bridge: &AuthPromptBridge,
) -> Result<(), String> {
    let result: russh::client::AuthResult = match auth {
        ResolvedAuth::Password { password } => {
            bounded_auth(handle.authenticate_password(username, password)).await?
        }
        ResolvedAuth::Key {
            key_content,
            passphrase,
        } => {
            let pw = passphrase.as_deref();

            let key_pair = if !key_content.is_empty() {
                russh::keys::decode_secret_key(key_content, pw)
                    .map_err(|e| format!("Key decode failed: {}", e))?
            } else {
                return Err("No key content available for authentication".to_string());
            };

            let rsa_hash = bounded_auth(handle.best_supported_rsa_hash())
                .await?
                .flatten();
            let key_with_hash =
                russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key_pair), rsa_hash);

            bounded_auth(handle.authenticate_publickey(username, key_with_hash)).await?
        }
        ResolvedAuth::Agent => {
            match super::agent::authenticate(handle, username).await {
                Ok(true) => return Ok(()),
                // Every offered key was rejected (or the agent has none):
                // fall back to keyboard-interactive so 2FA-only servers
                // stay reachable with an agent credential.
                Ok(false) => return keyboard_interactive(handle, username, bridge).await,
                Err(e) => return Err(e),
            }
        }
        ResolvedAuth::None => return Err("No authentication configured".to_string()),
    };

    match result {
        russh::client::AuthResult::Success => Ok(()),
        russh::client::AuthResult::Failure {
            remaining_methods, ..
        } => {
            // Rejections are Ok(Failure), not Err — Err means transport.
            if remaining_methods.contains(&russh::MethodKind::KeyboardInteractive) {
                keyboard_interactive(handle, username, bridge).await
            } else {
                Err("Authentication failed".to_string())
            }
        }
    }
}

/// RFC 4256 keyboard-interactive loop. Info-only rounds (0 prompts) are
/// auto-answered without pausing for the user; prompt rounds go through
/// the bridge. Capped at [`MAX_KBDINT_ROUNDS`].
async fn keyboard_interactive(
    handle: &mut russh::client::Handle<SshClient>,
    username: &str,
    bridge: &AuthPromptBridge,
) -> Result<(), String> {
    // Note: submethods must be None::<String> — a bare `None` (or `&str`)
    // cannot satisfy russh's `S: Into<Option<String>>` bound.
    let mut resp = bounded_auth(
        handle.authenticate_keyboard_interactive_start(username.to_string(), None::<String>),
    )
    .await?;

    for _round in 0..MAX_KBDINT_ROUNDS {
        match resp {
            russh::client::KeyboardInteractiveAuthResponse::Success => return Ok(()),
            russh::client::KeyboardInteractiveAuthResponse::Failure {
                remaining_methods,
                partial_success,
            } => {
                log::info!(
                    "keyboard-interactive rejected (partial_success={partial_success}, remaining={remaining_methods:?})"
                );
                return Err("Authentication failed".to_string());
            }
            russh::client::KeyboardInteractiveAuthResponse::InfoRequest {
                name,
                instructions,
                prompts,
            } => {
                let answers = if prompts.is_empty() {
                    // Info-only round (banner): answer empty, no UI pause.
                    Vec::new()
                } else {
                    let fields = prompts
                        .into_iter()
                        .map(|p| AuthPromptField {
                            prompt: p.prompt,
                            echo: p.echo,
                        })
                        .collect();
                    match bridge.ask(name, instructions, fields).await {
                        Ok(answers) => answers,
                        Err(PromptError::Cancelled) => {
                            return Err("Authentication cancelled".to_string())
                        }
                        Err(PromptError::Declined) => {
                            return Err("Server requires interactive two-factor authentication; \
                                 open a terminal session to connect"
                                .to_string())
                        }
                    }
                };
                resp =
                    bounded_auth(handle.authenticate_keyboard_interactive_respond(answers)).await?;
            }
        }
    }
    Err("Too many authentication rounds".to_string())
}

// ssh-agent authentication lives in [`super::agent`]: per-OS transports
// (unix socket / Windows OpenSSH pipe + Pageant) behind one shared loop.

/// Connect and authenticate an SSH session, returning the handle.
/// Shared by SshSession, test_connection, and SFTP.
#[allow(clippy::too_many_arguments)]
pub async fn connect_and_authenticate(
    host: &str,
    port: u16,
    username: &str,
    auth: &ResolvedAuth,
    keepalive_interval: u32,
    _agent_forwarding: bool,
    bridge: &AuthPromptBridge,
    remote_forwards: Arc<Mutex<Vec<PortForwardConfig>>>,
    proxy: Option<&crate::config::ResolvedProxy>,
) -> Result<russh::client::Handle<SshClient>, String> {
    // Honor the configured keepalive interval (0 = off). The probe budget is
    // 3 missed keepalives before russh declares the connection dead.
    let keepalive = if keepalive_interval > 0 {
        Some((Duration::from_secs(keepalive_interval as u64), 3))
    } else {
        None
    };
    let mut handle = open_ssh_connection(
        host,
        port,
        HostKeyPolicy::Learn,
        keepalive,
        remote_forwards,
        proxy,
    )
    .await?;

    authenticate(&mut handle, username, auth, bridge).await?;

    Ok(handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The transport config always opts out of Nagle (interactive-session
    /// keystroke latency) and maps the keepalive tuple onto russh's fields.
    #[test]
    fn client_config_sets_nodelay_and_maps_keepalive() {
        let plain = client_config(None);
        assert!(plain.nodelay, "TCP_NODELAY must be on for every transport");
        assert!(plain.keepalive_interval.is_none());

        let kept = client_config(Some((Duration::from_secs(15), 30)));
        assert!(kept.nodelay);
        assert_eq!(kept.keepalive_interval, Some(Duration::from_secs(15)));
        assert_eq!(kept.keepalive_max, 30);
    }
}
