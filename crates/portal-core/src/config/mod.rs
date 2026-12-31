//! # Configuration Management
//!
//! This module handles all configuration-related functionality including:
//! - **Host Management**: SSH host entries with credentials
//! - **Credential Storage**: Secure system keychain integration (macOS Keychain)
//! - **Configuration Persistence**: JSON-based host configuration
//! - **Keychain Operations**: Store/load passwords, keys, and passphrases
//!
//! ## Security Architecture
//!
//! ### Credential Storage Strategy
//!
//! Portal uses a **host-based keychain scheme** for secure credential storage:
//!
//! ```text
//! macOS Keychain Entry:
//! - Service: "Portal <host-name>" (for passwords)
//! - Service: "Portal Credential: <credential-id>" (for credentials)
//! - Account: "password:<host>:22:username" or "credential:<id>:kind"
//! - Secret: Actual password/passphrase/key (encrypted by system keychain)
//! ```
//!
//! ### Separation of Concerns
//!
//! 1. **hosts.json** (~/Library/Application Support/portal/hosts.json):
//!    - Contains host metadata (name, host, port, group, tags)
//!    - References credentials by ID (credential_id)
//!    - **NO secrets** - passwords, keys, passphrases never stored in JSON
//!
//! 2. **System Keychain** (macOS Keychain):
//!    - Stores all secrets (passwords, private keys, passphrases)
//!    - Encrypted at rest with system-level encryption
//!    - Requires user/password to access
//!
//! ## Migration Path
//!
//! The old scheme stored everything inline in hosts.json (LEGACY AuthMethod).
//! The new scheme separates credentials into reusable Credential entities.
//!
//! ## Key Functions
//!
//! ### Host Operations
//! - `load_hosts()` - Load all host entries from JSON
//! - `save_hosts()` - Persist host entries to JSON
//! - `delete_host()` - Remove a host and its keychain entries
//!
//! ### Credential Operations
//! - `store_credential_secret()` - Save password/key/passphrase to keychain
//! - `load_credential_secret()` - Retrieve secret from keychain
//! - `delete_credential()` - Remove credential and its secrets
//!
//! ### Authentication Resolution
//! - `classify_auth()` / `resolve_deferred_auth()` - Convert AuthMethod (or a
//!   Credential) to ResolvedAuth with actual secrets
//! - Loads secrets from keychain for SSH/SFTP connections (in the connect
//!   task, never on the UI thread)
//!
//! ## Data Structures
//!
//! ### HostEntry
//!
//! Represents a saved SSH host configuration:
//! ```json
//! {
//!   "name": "My Server",
//!   "host": "example.com",
//!   "port": 22,
//!   "username": "user",
//!   "group": "Production",
//!   "tags": ["web", "linux"],
//!   "credential_id": "cred-123",
//!   "startup_commands": ["tmux attach"]
//! }
//! ```
//!
//! ### Credential
//!
//! Reusable credential stored in keychain:
//! ```json
//! {
//!   "id": "cred-123",
//!   "name": "My SSH Key",
//!   "credential_type": "ssh_key",
//!   "created_at": 1234567890
//! }
//! ```
//!
//! ### ResolvedAuth
//!
//! Transient in-memory authentication data with secrets loaded:
//! ```rust
//! # use portal::config::ResolvedAuth;
//! ResolvedAuth::Password { password: "secret".to_string() }
//! # ;
//! ResolvedAuth::Key {
//!   key_content: "-----BEGIN RSA...".to_string(),
//!   passphrase: Some("keypassphrase".to_string())
//! }
//! # ;
//! ```

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::llm::types::LlmConfig;

pub mod session_state;

// ── Port Forward Config Types ─────────────────────────────────────
// Defined here so both config and ssh modules can use them without circular deps.

/// Forward direction
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ForwardKind {
    /// -L: listen locally, forward to remote
    Local,
    /// -R: listen on remote, forward to local
    Remote,
    /// -D: listen locally as a SOCKS5 proxy; each client connection picks
    /// its own destination. Only local_host/local_port are used.
    Dynamic,
}

impl std::fmt::Display for ForwardKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ForwardKind::Local => write!(f, "L"),
            ForwardKind::Remote => write!(f, "R"),
            ForwardKind::Dynamic => write!(f, "D"),
        }
    }
}

/// Persistent configuration for one port forward rule
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortForwardConfig {
    pub kind: ForwardKind,
    pub local_host: String,
    pub local_port: u16,
    pub remote_host: String,
    pub remote_port: u16,
}

impl std::fmt::Display for PortForwardConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            ForwardKind::Local => write!(
                f,
                "-L {}:{}:{}:{}",
                self.local_host, self.local_port, self.remote_host, self.remote_port
            ),
            ForwardKind::Remote => write!(
                f,
                "-R {}:{}:{}:{}",
                self.remote_host, self.remote_port, self.local_host, self.local_port
            ),
            ForwardKind::Dynamic => {
                write!(f, "-D {}:{} (SOCKS5)", self.local_host, self.local_port)
            }
        }
    }
}
use uuid::Uuid;

/// Authentication method for SSH connections (LEGACY — kept for migration/fallback)
#[derive(Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(tag = "type")]
pub enum AuthMethod {
    #[default]
    #[serde(rename = "none")]
    None,
    #[serde(rename = "password")]
    Password { password: String },
    #[serde(rename = "key")]
    Key {
        #[serde(default)]
        key_path: String,
        #[serde(default)]
        key_content: String,
        #[serde(default)]
        passphrase: String,
        #[serde(default)]
        key_in_keychain: bool,
    },
    /// Delegate authentication to the local ssh-agent (SSH_AUTH_SOCK).
    #[serde(rename = "agent")]
    Agent,
}

// AuthMethod is the LEGACY scheme but can still carry a plaintext password /
// key / passphrase (restored from the keychain during load_hosts, before the
// migration re-keys it). Its Debug must never print those, since HostEntry
// (which derives Debug) embeds AuthMethod.
impl std::fmt::Debug for AuthMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthMethod::None => f.write_str("None"),
            AuthMethod::Password { .. } => f.write_str("Password(<redacted>)"),
            AuthMethod::Key { .. } => f.write_str("Key(<redacted>)"),
            AuthMethod::Agent => f.write_str("Agent"),
        }
    }
}

// ── Credential (first-class entity) ─────────────────────────────────

/// A reusable credential stored in credentials.json.
/// Secrets (password, private key, passphrase) are NEVER in JSON — only in macOS keychain.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Credential {
    pub id: String,
    pub name: String,
    pub credential_type: CredentialType,
    #[serde(default)]
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum CredentialType {
    #[serde(rename = "password")]
    Password { username: String },
    #[serde(rename = "ssh_key")]
    SshKey {
        #[serde(default)]
        key_path: String,
        #[serde(default)]
        key_in_keychain: bool,
        #[serde(default)]
        has_passphrase: bool,
    },
    /// Delegate authentication to the local ssh-agent. No secret is stored —
    /// the agent holds the keys. `username` is informational (the effective
    /// SSH username still comes from the host entry).
    #[serde(rename = "agent")]
    Agent {
        #[serde(default)]
        username: String,
    },
}

impl Credential {
    pub fn new_password(name: String, username: String) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            name,
            credential_type: CredentialType::Password { username },
            created_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        }
    }

    pub fn new_ssh_key(
        name: String,
        key_path: String,
        key_in_keychain: bool,
        has_passphrase: bool,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            name,
            credential_type: CredentialType::SshKey {
                key_path,
                key_in_keychain,
                has_passphrase,
            },
            created_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        }
    }

    pub fn new_agent(name: String, username: String) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            name,
            credential_type: CredentialType::Agent { username },
            created_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        }
    }
}

/// Resolved authentication data (transient, in-memory only).
/// Built on-demand by `resolve_deferred_auth` — loads secrets from keychain.
#[derive(Clone)]
pub enum ResolvedAuth {
    None,
    Password {
        password: String,
    },
    Key {
        key_content: String,
        passphrase: Option<String>,
    },
    /// Try the keys held by the local ssh-agent (SSH_AUTH_SOCK).
    Agent,
}

// ResolvedAuth carries a live password / private key / passphrase. Any
// `{:?}`/`dbg!`/`unwrap`-panic must not print those to logs or stderr.
impl std::fmt::Debug for ResolvedAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResolvedAuth::None => f.write_str("None"),
            ResolvedAuth::Password { .. } => f.write_str("Password(<redacted>)"),
            ResolvedAuth::Key { .. } => f.write_str("Key(<redacted>)"),
            ResolvedAuth::Agent => f.write_str("Agent"),
        }
    }
}

// ── Proxy (per-host outbound connection path) ───────────────────────

/// Protocol spoken by the proxy.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(tag = "type")]
pub enum ProxyKind {
    /// HTTP CONNECT tunnel.
    #[default]
    #[serde(rename = "http")]
    Http,
    /// SOCKS5 (RFC 1928), with optional user/pass auth (RFC 1929).
    #[serde(rename = "socks5")]
    Socks5,
}

/// Proxy used to reach a host. Stored inline in HostEntry; the password
/// never lives in JSON — only in the keychain under kind "proxy_password".
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ProxyConfig {
    pub kind: ProxyKind,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    /// True when the password is in the keychain (kind "proxy_password").
    #[serde(default)]
    pub password_in_keychain: bool,
}

/// A proxy with secrets resolved (transient, in-memory only) — what the
/// transport layer actually dials through.
#[derive(Clone)]
pub struct ResolvedProxy {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

// ResolvedProxy holds a resolved proxy password; Debug prints the non-secret
// fields and redacts the password.
impl std::fmt::Debug for ResolvedProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedProxy")
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// A saved host/connection entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostEntry {
    pub name: String,
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub is_local: bool,
    #[serde(default)]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub auth: AuthMethod,
    #[serde(default)]
    pub startup_commands: Vec<String>,
    #[serde(default)]
    pub agent_forwarding: bool,
    /// Record this host's sessions as asciicast from their first byte.
    #[serde(default)]
    pub auto_record: bool,
    #[serde(default)]
    pub jump_host: Option<String>,
    #[serde(default)]
    pub port_forwards: Vec<PortForwardConfig>,
    /// Connect to this host through a proxy (None = direct).
    #[serde(default)]
    pub proxy: Option<ProxyConfig>,
    /// Connecting, editing, or viewing this host requires verifying the
    /// local computer owner (Touch ID on macOS, account password elsewhere).
    #[serde(default)]
    pub protected: bool,
}

fn default_port() -> u16 {
    22
}

impl HostEntry {
    pub fn new_local() -> Self {
        Self {
            name: "Localhost".into(),
            host: "localhost".into(),
            port: 0,
            username: String::new(),
            group: String::new(),
            tags: Vec::new(),
            is_local: true,
            credential_id: None,
            auth: AuthMethod::None,
            startup_commands: Vec::new(),
            agent_forwarding: false,
            auto_record: false,
            jump_host: None,
            port_forwards: Vec::new(),
            proxy: None,
            protected: false,
        }
    }

    pub fn new_ssh(
        name: String,
        host: String,
        port: u16,
        username: String,
        group: String,
        credential_id: Option<String>,
        startup_commands: Vec<String>,
    ) -> Self {
        Self {
            name,
            host,
            port,
            username,
            group,
            tags: Vec::new(),
            is_local: false,
            credential_id,
            auth: AuthMethod::None,
            startup_commands,
            agent_forwarding: false,
            auto_record: false,
            jump_host: None,
            port_forwards: Vec::new(),
            proxy: None,
            protected: false,
        }
    }
}

// ── Keychain (system secret store) ─────────────────────────────────
//
// Thin facade over the `secret_store` module: this file owns the naming
// scheme (which service/account strings stand for which entity); each OS's
// implementation lives in its own module there (macOS `security` CLI,
// Windows Credential Manager, Linux Secret Service). macOS additionally
// keeps a legacy "portal-ssh" service for entries written before the
// per-host service scheme existed.

const KEYRING_SERVICE_LEGACY: &str = "portal-ssh";

/// Build a per-host service name shown in Keychain Access.
fn keyring_service(display_name: &str) -> String {
    format!("Portal: {display_name}")
}

/// Build the keychain account key: "{host}:{port}:{username}:{kind}"
fn keyring_key(host: &str, port: u16, username: &str, kind: &str) -> String {
    format!("{host}:{port}:{username}:{kind}")
}

/// Store via the platform backend, mapping errors to the bool API + a warn.
fn secret_set(service: &str, account: &str, secret: &str, what: &str) -> bool {
    let store = crate::secret_store::platform_store();
    match store.set(service, account, secret) {
        Ok(()) => true,
        Err(e) => {
            log::warn!("[{}] Failed to store {what}: {e}", store.name());
            false
        }
    }
}

/// Read via the platform backend; backend failures degrade to `None` + a warn.
fn secret_get(service: &str, account: &str) -> Option<String> {
    let store = crate::secret_store::platform_store();
    match store.get(service, account) {
        Ok(secret) => secret,
        Err(e) => {
            log::warn!("[{}] Failed to read {service}/{account}: {e}", store.name());
            None
        }
    }
}

/// Delete via the platform backend; failures are logged, never propagated
/// (an absent entry is not an error on any backend).
fn secret_delete(service: &str, account: &str) {
    if let Err(e) = crate::secret_store::platform_store().delete(service, account) {
        log::warn!("Failed to delete {service}/{account} from keychain: {e}");
    }
}

/// Store a host-keyed credential in the system keychain.
fn store_host_credential(
    host: &str,
    port: u16,
    username: &str,
    kind: &str,
    secret: &str,
    display_name: &str,
) -> bool {
    let account = keyring_key(host, port, username, kind);
    let service = keyring_service(display_name);

    let ok = secret_set(&service, &account, secret, "host credential");
    if ok {
        // Clean up the legacy entry if one exists (pre-per-host-service scheme)
        secret_delete(KEYRING_SERVICE_LEGACY, &account);
    }
    ok
}

/// Load a credential from the system keychain (host-based key scheme).
/// Tries new per-host service first, then falls back to legacy "portal-ssh"
/// (that service only ever holds entries on macOS, but the lookup is
/// harmless everywhere).
pub fn load_host_credential(
    host: &str,
    port: u16,
    username: &str,
    kind: &str,
    display_name: &str,
) -> Option<String> {
    let account = keyring_key(host, port, username, kind);

    // Try per-host service first
    let service = keyring_service(display_name);
    if let Some(secret) = secret_get(&service, &account) {
        return Some(secret);
    }

    // Fall back to legacy service
    if let Some(secret) = secret_get(KEYRING_SERVICE_LEGACY, &account) {
        return Some(secret);
    }

    log::warn!("Credential not found in keychain: kind={kind}, host={host}:{port}, display_name={display_name}");
    Option::None
}

/// Delete a host-based credential from the system keychain (both new and legacy service).
pub fn delete_host_credential(
    host: &str,
    port: u16,
    username: &str,
    kind: &str,
    display_name: &str,
) {
    let account = keyring_key(host, port, username, kind);
    secret_delete(&keyring_service(display_name), &account);
    secret_delete(KEYRING_SERVICE_LEGACY, &account);
}

/// Delete all keychain entries associated with a host entry (legacy scheme).
pub fn delete_host_credentials(host: &HostEntry) {
    match &host.auth {
        AuthMethod::Password { .. } => {
            delete_host_credential(
                &host.host,
                host.port,
                &host.username,
                "password",
                &host.name,
            );
        }
        AuthMethod::Key { .. } => {
            delete_host_credential(
                &host.host,
                host.port,
                &host.username,
                "passphrase",
                &host.name,
            );
            delete_host_credential(
                &host.host,
                host.port,
                &host.username,
                "privatekey",
                &host.name,
            );
        }
        AuthMethod::Agent | AuthMethod::None => {}
    }

    // The proxy password outlives auth changes — clean it only with the host.
    if host.proxy.is_some() {
        delete_proxy_password(host);
    }
}

// ── Credential-based keychain functions (new scheme) ─────────────

/// Build the keychain service name for a credential entity.
fn credential_keyring_service(cred_name: &str) -> String {
    format!("Portal Credential: {cred_name}")
}

/// Build the keychain account key for a credential entity.
fn credential_keyring_key(cred_id: &str, kind: &str) -> String {
    format!("credential:{cred_id}:{kind}")
}

/// Store a secret for a Credential entity in the system keychain.
pub fn store_credential_secret(cred_id: &str, cred_name: &str, kind: &str, secret: &str) -> bool {
    let account = credential_keyring_key(cred_id, kind);
    let service = credential_keyring_service(cred_name);
    secret_set(&service, &account, secret, "credential secret")
}

/// Load a secret for a Credential entity from the system keychain.
pub fn load_credential_secret(cred_id: &str, cred_name: &str, kind: &str) -> Option<String> {
    let account = credential_keyring_key(cred_id, kind);
    let service = credential_keyring_service(cred_name);
    secret_get(&service, &account)
}

/// Delete all keychain secrets for a Credential entity.
pub fn delete_credential_secrets(cred_id: &str, cred_name: &str) {
    for kind in &["password", "privatekey", "passphrase"] {
        let account = credential_keyring_key(cred_id, kind);
        let service = credential_keyring_service(cred_name);
        secret_delete(&service, &account);
    }
}

// ── LLM API key (keychain) ──────────────────────────────────────────
//
// The LLM API key is a secret and never lives in settings.json. It is stored
// per-backend in the system keychain, mirroring the credential-secret scheme
// above.

const LLM_KEYCHAIN_SERVICE: &str = "Portal: LLM API Key";

fn llm_keychain_account(backend: &str) -> String {
    format!("llm:{backend}")
}

/// Store the LLM API key for the given `backend` (`"openai"` / `"anthropic"`)
/// in the system keychain. Returns `true` on success.
pub fn store_llm_api_key(backend: &str, key: &str) -> bool {
    secret_set(
        LLM_KEYCHAIN_SERVICE,
        &llm_keychain_account(backend),
        key,
        "LLM API key",
    )
}

/// Load the LLM API key for the given `backend`, if one is stored.
pub fn load_llm_api_key(backend: &str) -> Option<String> {
    secret_get(LLM_KEYCHAIN_SERVICE, &llm_keychain_account(backend))
}

/// Remove the LLM API key for the given `backend` from the keychain.
pub fn delete_llm_api_key(backend: &str) {
    secret_delete(LLM_KEYCHAIN_SERVICE, &llm_keychain_account(backend))
}

// ── resolve_auth ────────────────────────────────────────────────────
// (Superseded by classify_auth + resolve_deferred_auth above: production
// code classifies on the UI thread and loads secrets in the connect task.)

/// Expand a leading `~/` in a key path to the user's home directory.
/// (A bare `~` without the slash is left untouched.)
pub fn expand_key_path(path: &str) -> std::path::PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    std::path::PathBuf::from(path)
}

/// Resolve a Credential to ResolvedAuth by loading secrets from keychain.
pub fn resolve_credential(cred: &Credential) -> ResolvedAuth {
    match &cred.credential_type {
        CredentialType::Password { .. } => {
            if let Some(pw) = load_credential_secret(&cred.id, &cred.name, "password") {
                ResolvedAuth::Password { password: pw }
            } else {
                ResolvedAuth::None
            }
        }
        CredentialType::SshKey {
            key_path,
            key_in_keychain,
            has_passphrase,
        } => {
            let key_content = if *key_in_keychain {
                load_credential_secret(&cred.id, &cred.name, "privatekey").unwrap_or_default()
            } else if !key_path.is_empty() {
                // Key stored by file path: read it at resolve time.
                std::fs::read_to_string(expand_key_path(key_path)).unwrap_or_default()
            } else {
                String::new()
            };
            let passphrase = if *has_passphrase {
                load_credential_secret(&cred.id, &cred.name, "passphrase")
            } else {
                None
            };
            if key_content.is_empty() && passphrase.is_none() {
                ResolvedAuth::None
            } else {
                ResolvedAuth::Key {
                    key_content,
                    passphrase,
                }
            }
        }
        // Nothing to resolve — the agent holds the keys at connect time.
        CredentialType::Agent { .. } => ResolvedAuth::Agent,
    }
}

/// Resolve legacy AuthMethod from host-based keychain scheme.
fn resolve_legacy_auth(host: &HostEntry) -> ResolvedAuth {
    match &host.auth {
        AuthMethod::None => ResolvedAuth::None,
        AuthMethod::Password { password } => {
            let pw = if password.is_empty() {
                load_host_credential(
                    &host.host,
                    host.port,
                    &host.username,
                    "password",
                    &host.name,
                )
                .unwrap_or_default()
            } else {
                password.clone()
            };
            if pw.is_empty() {
                ResolvedAuth::None
            } else {
                ResolvedAuth::Password { password: pw }
            }
        }
        AuthMethod::Key {
            key_path,
            key_content,
            passphrase,
            key_in_keychain,
        } => {
            let key_data = if *key_in_keychain {
                load_host_credential(
                    &host.host,
                    host.port,
                    &host.username,
                    "privatekey",
                    &host.name,
                )
                .unwrap_or_default()
            } else if !key_content.is_empty() {
                key_content.clone()
            } else if !key_path.is_empty() {
                std::fs::read_to_string(expand_key_path(key_path)).unwrap_or_default()
            } else {
                String::new()
            };

            let pp = if passphrase.is_empty() {
                load_host_credential(
                    &host.host,
                    host.port,
                    &host.username,
                    "passphrase",
                    &host.name,
                )
            } else {
                Some(passphrase.clone())
            };

            ResolvedAuth::Key {
                key_content: key_data,
                passphrase: pp,
            }
        }
        AuthMethod::Agent => ResolvedAuth::Agent,
    }
}

// ── Deferred auth / proxy resolution ────────────────────────────────
//
// Classifying how a host authenticates is cheap and safe on the UI
// thread, but the secret loading it stands for — keychain spawns and
// key-file reads — is not. `classify_*` runs while rendering; the
// matching `resolve_deferred_*` runs inside the connect task.

/// Auth whose secrets are not loaded yet.
#[derive(Clone, Debug)]
pub enum DeferredAuth {
    /// Use as-is — no secrets to load (tests, pre-resolved auth).
    Ready(ResolvedAuth),
    /// Load the stored credential's secrets (password / key / passphrase).
    Credential(Arc<Credential>),
    /// Resolve the legacy host-embedded AuthMethod (host keychain scheme).
    Legacy(Arc<HostEntry>),
}

/// Classify how `host` authenticates without touching the keychain.
pub fn classify_auth(host: &HostEntry, credentials: &[Credential]) -> DeferredAuth {
    if let Some(ref cred_id) = host.credential_id {
        if let Some(cred) = credentials.iter().find(|c| c.id == *cred_id) {
            return DeferredAuth::Credential(Arc::new(cred.clone()));
        }
        log::warn!("Credential id {} not found for host {}", cred_id, host.name);
    }
    DeferredAuth::Legacy(Arc::new(host.clone()))
}

impl From<ResolvedAuth> for DeferredAuth {
    fn from(auth: ResolvedAuth) -> Self {
        DeferredAuth::Ready(auth)
    }
}

/// Load whatever secrets `deferred` stands for. Blocking — keychain spawns
/// and key-file reads — so it must run off the UI thread.
pub fn resolve_deferred_auth(deferred: &DeferredAuth) -> ResolvedAuth {
    match deferred {
        DeferredAuth::Ready(auth) => auth.clone(),
        DeferredAuth::Credential(cred) => resolve_credential(cred),
        DeferredAuth::Legacy(host) => resolve_legacy_auth(host),
    }
}

/// Proxy whose keychain password is not loaded yet.
#[derive(Clone, Debug)]
pub enum DeferredProxy {
    /// No proxy, or one that needs no secret — already final.
    Ready(Option<ResolvedProxy>),
    /// Resolve the full proxy (incl. keychain password) off the UI thread.
    FromHost(Arc<HostEntry>),
}

/// Split `resolve_proxy` into its cheap part (no keychain work when the
/// proxy needs no password) and its deferred part.
pub fn classify_proxy(host: &HostEntry) -> DeferredProxy {
    let needs_secret = host
        .proxy
        .as_ref()
        .is_some_and(|cfg| !cfg.host.is_empty() && cfg.port != 0 && cfg.password_in_keychain);
    if needs_secret {
        DeferredProxy::FromHost(Arc::new(host.clone()))
    } else {
        // Cheap: pure struct building, never spawns a keychain read.
        DeferredProxy::Ready(resolve_proxy(host))
    }
}

/// Load a deferred proxy's password (if any). Blocking — off the UI thread.
pub fn resolve_deferred_proxy(deferred: &DeferredProxy) -> Option<ResolvedProxy> {
    match deferred {
        DeferredProxy::Ready(p) => p.clone(),
        DeferredProxy::FromHost(host) => resolve_proxy(host),
    }
}

// ── Proxy resolution ────────────────────────────────────────────────

/// Keychain kind used for the proxy password (host-keyed scheme, "proxy"
/// takes the username slot of the keyring account so it never collides
/// with SSH credential kinds).
pub const PROXY_KEYCHAIN_KIND: &str = "proxy_password";

/// Build a `ResolvedProxy` for a host by loading the proxy password from
/// the keychain. Returns None when the host has no usable proxy config
/// (unset, or host/port left empty).
pub fn resolve_proxy(host: &HostEntry) -> Option<ResolvedProxy> {
    let cfg = host.proxy.as_ref()?;
    if cfg.host.is_empty() || cfg.port == 0 {
        return None;
    }
    let password = if cfg.password_in_keychain {
        load_host_credential(
            &host.host,
            host.port,
            "proxy",
            PROXY_KEYCHAIN_KIND,
            &host.name,
        )
    } else {
        None
    };
    Some(ResolvedProxy {
        kind: cfg.kind,
        host: cfg.host.clone(),
        port: cfg.port,
        username: if cfg.username.is_empty() {
            None
        } else {
            Some(cfg.username.clone())
        },
        password,
    })
}

/// Store the proxy password for a host in the keychain.
pub fn store_proxy_password(host: &HostEntry, password: &str) -> bool {
    store_host_credential(
        &host.host,
        host.port,
        "proxy",
        PROXY_KEYCHAIN_KIND,
        password,
        &host.name,
    )
}

/// Delete the proxy password of a host from the keychain.
pub fn delete_proxy_password(host: &HostEntry) {
    delete_host_credential(
        &host.host,
        host.port,
        "proxy",
        PROXY_KEYCHAIN_KIND,
        &host.name,
    );
}

// ── Credentials persistence ─────────────────────────────────────────

/// Get the credentials file path
pub fn credentials_file_path() -> PathBuf {
    config_dir().join("credentials.json")
}

/// Load credentials from JSON file. A missing file is empty; a corrupt file
/// is quarantined as `.bad` (preserving the original) and loads as empty.
pub fn load_credentials(path: &Path) -> Vec<Credential> {
    match std::fs::read_to_string(path) {
        Ok(data) => match serde_json::from_str(&data) {
            Ok(credentials) => credentials,
            Err(e) => {
                quarantine_corrupt_file(path, "credentials", &e);
                Vec::new()
            }
        },
        Err(_) => Vec::new(),
    }
}

/// Save credentials to JSON file.
pub fn save_credentials(path: &Path, credentials: &[Credential]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(credentials) {
        write_private_file(path, &json);
    }
}

// ── Migration ───────────────────────────────────────────────────────

/// Migrate hosts with embedded AuthMethod to credential-based references.
/// Creates Credential entities, re-keys keychain entries from old→new scheme,
/// and sets `credential_id` on each host. Idempotent (skips already-migrated
/// hosts). Returns whether anything changed, so callers can skip the save on
/// the normal already-migrated path.
pub fn migrate_hosts_to_credentials(
    hosts: &mut [HostEntry],
    credentials: &mut Vec<Credential>,
) -> bool {
    let mut changed = false;

    for host in hosts.iter_mut() {
        if host.is_local || host.credential_id.is_some() || host.auth == AuthMethod::None {
            continue;
        }

        match &host.auth {
            AuthMethod::Password { .. } => {
                let cred = Credential::new_password(
                    format!("{} (password)", host.name),
                    host.username.clone(),
                );

                // Re-key: load from old scheme, store to new scheme
                if let Some(pw) = load_host_credential(
                    &host.host,
                    host.port,
                    &host.username,
                    "password",
                    &host.name,
                ) {
                    store_credential_secret(&cred.id, &cred.name, "password", &pw);
                }

                host.credential_id = Some(cred.id.clone());
                credentials.push(cred);
                changed = true;
            }
            AuthMethod::Key {
                key_path,
                key_in_keychain,
                passphrase,
                ..
            } => {
                let has_passphrase = !passphrase.is_empty()
                    || load_host_credential(
                        &host.host,
                        host.port,
                        &host.username,
                        "passphrase",
                        &host.name,
                    )
                    .is_some();

                let cred = Credential::new_ssh_key(
                    format!("{} (key)", host.name),
                    key_path.clone(),
                    *key_in_keychain,
                    has_passphrase,
                );

                // Re-key private key
                if *key_in_keychain {
                    if let Some(key_data) = load_host_credential(
                        &host.host,
                        host.port,
                        &host.username,
                        "privatekey",
                        &host.name,
                    ) {
                        store_credential_secret(&cred.id, &cred.name, "privatekey", &key_data);
                    }
                }

                // Re-key passphrase
                if has_passphrase {
                    if let Some(pp) = load_host_credential(
                        &host.host,
                        host.port,
                        &host.username,
                        "passphrase",
                        &host.name,
                    ) {
                        store_credential_secret(&cred.id, &cred.name, "passphrase", &pp);
                    }
                }

                host.credential_id = Some(cred.id.clone());
                credentials.push(cred);
                changed = true;
            }
            // No stored secret to migrate — an agent credential is created
            // on save from the keychain UI, not from a legacy host.
            AuthMethod::Agent | AuthMethod::None => {}
        }
    }

    if changed {
        log::info!(
            "Migrated {} host(s) to credential-based auth",
            credentials.len()
        );
    }
    changed
}

// ── Config directory ────────────────────────────────────────────────

/// Get the config directory path (~/.config/portal/)
pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("portal")
}

/// Get the hosts file path
pub fn hosts_file_path() -> PathBuf {
    config_dir().join("hosts.json")
}

// ── Command Snippets ────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snippet {
    pub id: String, // UUID
    pub name: String,
    pub command: String,
    pub group: String, // Category group
    /// Optional human/AI-facing description of what the snippet does.
    /// `#[serde(default)]` keeps older snippets.json files loadable.
    #[serde(default)]
    pub description: String,
}

impl Snippet {
    /// Parameter names declared via `{{name}}` placeholders in the command,
    /// in first-occurrence order, deduplicated.
    ///
    /// A placeholder only counts when its token is non-empty and every
    /// character is alphanumeric, `_` or `-`. Anything else — `{{}}`,
    /// `{{a b}}`, dotted Go/Helm template expressions like `{{.Values.x}}` —
    /// is left verbatim so templated commands stay inert. `{{` always opens a
    /// scan; an unclosed `{{` makes the rest of the string literal.
    pub fn param_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        let mut rest = self.command.as_str();
        while let Some(start) = rest.find("{{") {
            let after = &rest[start + 2..];
            let Some(end) = after.find("}}") else {
                break; // unclosed opener: rest of the string is literal
            };
            let token = after[..end].trim();
            if is_param_token(token) && !names.iter().any(|n| n == token) {
                names.push(token.to_string());
            }
            rest = &after[end + 2..];
        }
        names
    }

    /// True when the command declares at least one `{{name}}` parameter.
    pub fn requires_params(&self) -> bool {
        !self.param_names().is_empty()
    }

    /// Substitute every declared parameter with the given value. Missing
    /// values error out naming the first missing parameter; extra entries in
    /// `params` are ignored; tokens that are not valid parameter names pass
    /// through untouched.
    pub fn expand(
        &self,
        params: &std::collections::BTreeMap<String, String>,
    ) -> Result<String, String> {
        let mut out = String::with_capacity(self.command.len());
        let mut rest = self.command.as_str();
        while let Some(start) = rest.find("{{") {
            let after = &rest[start + 2..];
            let Some(end) = after.find("}}") else {
                break;
            };
            let token = after[..end].trim();
            out.push_str(&rest[..start]);
            if is_param_token(token) {
                match params.get(token) {
                    Some(value) => out.push_str(value),
                    None => return Err(format!("missing value for parameter \"{token}\"")),
                }
            } else {
                // Not a valid parameter name: keep the placeholder verbatim.
                out.push_str("{{");
                out.push_str(&after[..end]);
                out.push_str("}}");
            }
            rest = &after[end + 2..];
        }
        out.push_str(rest);
        Ok(out)
    }
}

/// A token is a valid parameter name when non-empty and made only of
/// alphanumeric characters, `_` or `-` (dots are excluded on purpose).
fn is_param_token(token: &str) -> bool {
    !token.is_empty()
        && token
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
}

/// Resolve a skill by name and expand its parameters in one step.
///
/// Lookup is by exact name first, then by a single ASCII-case-insensitive
/// match; several case-insensitive hits are ambiguous and zero hits are
/// unknown — both errors list candidates so the caller (the model or the
/// fill-params modal) can self-correct.
pub fn resolve_snippet_command(
    snippets: &[Snippet],
    name: &str,
    params: &std::collections::BTreeMap<String, String>,
) -> Result<String, String> {
    let requested = name.trim();
    let matches: Vec<&Snippet> = snippets
        .iter()
        .filter(|s| s.name.trim() == requested)
        .collect();
    if matches.len() > 1 {
        return Err(format!(
            "ambiguous skill name \"{requested}\"; candidates: {}",
            list_names(&matches)
        ));
    }
    let resolved = match matches.first() {
        Some(s) => *s,
        None => {
            let ci: Vec<&Snippet> = snippets
                .iter()
                .filter(|s| s.name.trim().eq_ignore_ascii_case(requested))
                .collect();
            match ci.len() {
                1 => ci[0],
                0 => {
                    return Err(format!(
                        "unknown skill \"{requested}\"; available skills: {}",
                        list_names(&snippets.iter().collect::<Vec<_>>())
                    ));
                }
                _ => {
                    return Err(format!(
                        "ambiguous skill name \"{requested}\"; candidates: {}",
                        list_names(&ci)
                    ));
                }
            }
        }
    };
    resolved.expand(params)
}

/// Comma-joined snippet names, capped so an error message cannot balloon.
fn list_names(snippets: &[&Snippet]) -> String {
    const MAX_NAMES: usize = 8;
    let names: Vec<&str> = snippets.iter().map(|s| s.name.trim()).collect();
    let mut listed: Vec<String> = names
        .iter()
        .take(MAX_NAMES)
        .map(|s| (*s).to_string())
        .collect();
    if names.len() > MAX_NAMES {
        listed.push(format!("… ({} more)", names.len() - MAX_NAMES));
    }
    listed.join(", ")
}

/// Get the snippets file path
pub fn snippets_file_path() -> PathBuf {
    config_dir().join("snippets.json")
}

/// Get the AI file-skill library directory (`<config_dir>/skills`). Never
/// created by Portal — the skills scanner treats a missing dir as empty and
/// the UI teaches the path in its empty state.
pub fn skills_dir() -> PathBuf {
    config_dir().join("skills")
}

/// Load snippets from JSON file. A missing file is empty; a corrupt file is
/// quarantined as `.bad` (preserving the original) and loads as empty.
pub fn load_snippets(path: &Path) -> Vec<Snippet> {
    match std::fs::read_to_string(path) {
        Ok(data) => match serde_json::from_str(&data) {
            Ok(snippets) => snippets,
            Err(e) => {
                quarantine_corrupt_file(path, "snippets", &e);
                Vec::new()
            }
        },
        Err(_) => Vec::new(),
    }
}

/// Save snippets to JSON file.
pub fn save_snippets(path: &Path, snippets: &[Snippet]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(snippets) {
        write_private_file(path, &json);
    }
}

// ── AI Knowledge Memory ─────────────────────────────────────────────

/// Get the AI memory file path (`agent/memory.rs` owns the format).
pub fn ai_memory_file_path() -> PathBuf {
    config_dir().join("ai_memory.json")
}

/// Get the AI file-skill usage-stats file path (`agent/skill_stats.rs` owns
/// the format).
pub fn ai_skill_stats_file_path() -> PathBuf {
    config_dir().join("ai_skill_stats.json")
}

// ── Connection History ──────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionRecord {
    pub host_name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub timestamp: u64,
    pub success: bool,
}

pub fn history_file_path() -> PathBuf {
    config_dir().join("history.json")
}

pub fn load_history() -> Vec<ConnectionRecord> {
    let path = history_file_path();
    match std::fs::read_to_string(&path) {
        Ok(data) => match serde_json::from_str(&data) {
            Ok(records) => records,
            Err(e) => {
                quarantine_corrupt_file(&path, "history", &e);
                Vec::new()
            }
        },
        Err(_) => Vec::new(),
    }
}

pub fn save_history(records: &[ConnectionRecord]) {
    let path = history_file_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(records) {
        write_private_file(&path, &json);
    }
}

/// Serializes background history appends so two rapid connects can't race
/// their read-modify-write cycles (lost update).
static HISTORY_APPEND_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Append a connection record and persist the capped history. The whole
/// read-modify-write (including the fsync of the atomic save) runs on a
/// worker thread — a connect click must not wait on disk I/O; the record is
/// dispensible, so a lost write on crash costs nothing. In-memory UI state
/// updates itself via [`ConnectionRecord`] pushes instead of re-reading the
/// file this thread is about to write.
pub fn append_history(record: ConnectionRecord) {
    // Clone for the worker; the original stays for the spawn-failure fallback.
    let record_for_thread = record.clone();
    let spawned = std::thread::Builder::new()
        .name("history-append".into())
        .spawn(move || {
            let _guard = HISTORY_APPEND_LOCK.lock();
            let mut records = load_history();
            records.push(record_for_thread);
            if records.len() > 200 {
                let drain_count = records.len() - 200;
                records.drain(..drain_count);
            }
            save_history(&records);
        })
        .is_ok();
    if !spawned {
        // No thread available (extremely unlikely): fall back to inline so
        // the record is not silently dropped.
        let mut records = load_history();
        records.push(record);
        if records.len() > 200 {
            let drain_count = records.len() - 200;
            records.drain(..drain_count);
        }
        save_history(&records);
    }
}

/// Get the settings file path
pub fn settings_file_path() -> PathBuf {
    config_dir().join("settings.json")
}

// ── Keyboard Shortcuts ──────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ShortcutAction {
    SplitHorizontal,
    SplitVertical,
    NewTab,
    CloseTab,
    ClosePane,
    NextTab,
    PrevTab,
    ToggleBroadcast,
    Search,
    Copy,
    Paste,
    SelectAll,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyBinding {
    pub action: ShortcutAction,
    pub key: String,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub command: bool,
}

pub fn default_shortcuts() -> Vec<KeyBinding> {
    vec![
        KeyBinding {
            action: ShortcutAction::SplitHorizontal,
            key: "D".into(),
            ctrl: false,
            alt: false,
            shift: false,
            command: true,
        },
        KeyBinding {
            action: ShortcutAction::SplitVertical,
            key: "D".into(),
            ctrl: false,
            alt: false,
            shift: true,
            command: true,
        },
        KeyBinding {
            action: ShortcutAction::NewTab,
            key: "T".into(),
            ctrl: false,
            alt: false,
            shift: false,
            command: true,
        },
        KeyBinding {
            action: ShortcutAction::CloseTab,
            key: "W".into(),
            ctrl: false,
            alt: false,
            shift: false,
            command: true,
        },
        KeyBinding {
            action: ShortcutAction::ClosePane,
            key: "P".into(),
            ctrl: false,
            alt: false,
            shift: true,
            command: true,
        },
        KeyBinding {
            action: ShortcutAction::NextTab,
            key: "RightBracket".into(),
            ctrl: false,
            alt: false,
            shift: true,
            command: true,
        },
        KeyBinding {
            action: ShortcutAction::PrevTab,
            key: "LeftBracket".into(),
            ctrl: false,
            alt: false,
            shift: true,
            command: true,
        },
        KeyBinding {
            action: ShortcutAction::ToggleBroadcast,
            key: "I".into(),
            ctrl: false,
            alt: false,
            shift: true,
            command: true,
        },
        KeyBinding {
            action: ShortcutAction::Search,
            key: "F".into(),
            ctrl: false,
            alt: false,
            shift: false,
            command: true,
        },
        KeyBinding {
            action: ShortcutAction::Copy,
            key: "C".into(),
            ctrl: false,
            alt: false,
            shift: false,
            command: true,
        },
        KeyBinding {
            action: ShortcutAction::Paste,
            key: "V".into(),
            ctrl: false,
            alt: false,
            shift: false,
            command: true,
        },
        KeyBinding {
            action: ShortcutAction::SelectAll,
            key: "A".into(),
            ctrl: false,
            alt: false,
            shift: false,
            command: true,
        },
    ]
}

// ── Portal Settings ────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PortalSettings {
    pub font_size: f32,
    pub custom_font_path: Option<String>,
    pub language: String,
    /// Scrollback buffer limit in MB (default: 100MB)
    pub scrollback_limit_mb: u64,
    #[serde(default = "default_keepalive_interval")]
    pub ssh_keepalive_interval: u32,
    #[serde(default = "default_shortcuts")]
    pub keyboard_shortcuts: Vec<KeyBinding>,
    /// Whether to check GitHub for newer Portal versions (launch + daily).
    #[serde(default = "default_check_for_updates")]
    pub check_for_updates: bool,
    /// Last version the user dismissed, so the prompt is not re-shown for it.
    #[serde(default)]
    pub last_dismissed_update_version: Option<String>,
    /// LLM backend configuration (non-secret; the API key lives in keychain).
    #[serde(default)]
    pub llm: LlmConfig,
    /// Auto-record every new session (local + SSH) as asciicast from its
    /// first byte. Mid-session recording via the context menu still works
    /// when this is off.
    #[serde(default)]
    pub auto_record_sessions: bool,
    /// Recording retention: delete recordings older than this many days
    /// (0 = keep forever). The safety net for auto-record, which otherwise
    /// accumulates files forever.
    #[serde(default)]
    pub recordings_retention_days: u32,
    /// Recording storage budget: prune oldest recordings first once the
    /// recordings directory exceeds this many MB (0 = unlimited).
    #[serde(default)]
    pub recordings_max_total_mb: u32,
    /// Reopen the previous session's tabs on launch (session restore).
    #[serde(default = "default_true")]
    pub restore_sessions: bool,
    /// Directory ZMODEM downloads land in. Empty/None → ~/Downloads.
    #[serde(default)]
    pub zmodem_download_dir: Option<String>,
    /// Absolute path of the image painted behind terminal panes (None = off).
    #[serde(default)]
    pub terminal_background_image: Option<String>,
    /// Opacity of the terminal background image, 0.0–1.0.
    #[serde(default = "default_terminal_background_opacity")]
    pub terminal_background_opacity: f32,
    /// Announce ≥10 s command completions (OSC 133 jobs) via OS
    /// notifications and in-app toasts. Turning it on asks macOS for
    /// notification authorization (idempotent); Windows/Linux deliver
    /// without a grant.
    #[serde(default = "default_true")]
    pub job_notifications: bool,
    /// Per-source switches under [`Self::job_notifications`], all defaulting
    /// to on. Each gates delivery only — the scans keep running (see
    /// `app::job_notify`), so switching a source back on never replays the
    /// events that finished while it was off.
    /// Agent approvals and run results (waiting-for-approval pings and
    /// completion/failure).
    #[serde(default = "default_true")]
    pub job_notifications_agent: bool,
    /// File transfers: SFTP completions and ZMODEM transfers.
    #[serde(default = "default_true")]
    pub job_notifications_transfers: bool,
    /// Terminal long-command completions (OSC 133 shell integration).
    #[serde(default = "default_true")]
    pub job_notifications_terminal: bool,
    /// Include a snapshot of the focused terminal (screen text, the
    /// scrollback just above it, recently finished long jobs) in the AI
    /// system prompt at send time. Privacy gate: the terminal is only ever
    /// read for the message being sent — nothing is stored — but the
    /// screen can contain text you typed (passwords, tokens), so it can be
    /// switched off entirely.
    #[serde(default = "default_true")]
    pub ai_terminal_context: bool,
    /// Let the AI save and recall cross-conversation knowledge (the
    /// `save_memory`/`forget_memory` tools and prompt injection). Every
    /// save passes the sanitization gate and a confirm dialog either way;
    /// this switch only governs AI access — the settings-page manager
    /// stays usable while off.
    #[serde(default = "default_true")]
    pub ai_memory_enabled: bool,
    /// Let the AI see saved snippets and run them via the `run_skill` tool.
    /// Every run parks on the same command-approval dialog as `run_command`;
    /// this switch removes both the skills prompt block and the tool.
    #[serde(default = "default_true")]
    pub ai_skills_enabled: bool,
}

fn default_true() -> bool {
    true
}

fn default_keepalive_interval() -> u32 {
    30
}

fn default_check_for_updates() -> bool {
    true
}

fn default_terminal_background_opacity() -> f32 {
    0.35
}

impl Default for PortalSettings {
    fn default() -> Self {
        Self {
            font_size: 14.0,
            custom_font_path: None,
            language: "en".to_string(),
            scrollback_limit_mb: 100,
            ssh_keepalive_interval: default_keepalive_interval(),
            keyboard_shortcuts: default_shortcuts(),
            check_for_updates: true,
            last_dismissed_update_version: None,
            llm: LlmConfig::default(),
            auto_record_sessions: false,
            recordings_retention_days: 0,
            recordings_max_total_mb: 0,
            restore_sessions: true,
            zmodem_download_dir: None,
            terminal_background_image: None,
            terminal_background_opacity: default_terminal_background_opacity(),
            job_notifications: true,
            job_notifications_agent: true,
            job_notifications_transfers: true,
            job_notifications_terminal: true,
            ai_terminal_context: true,
            ai_memory_enabled: true,
            ai_skills_enabled: true,
        }
    }
}

/// Directory ZMODEM downloads land in: the setting override when set, else
/// the platform downloads directory, else `~/Downloads`, else `.`.
pub fn zmodem_download_dir() -> std::path::PathBuf {
    if let Some(dir) = load_settings()
        .zmodem_download_dir
        .filter(|s| !s.trim().is_empty())
    {
        return std::path::PathBuf::from(dir);
    }
    dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

/// mtime-guarded settings cache. `load_settings` is a full read+parse of
/// settings.json, and session constructors call it once per tab/connect on
/// the UI thread; the mtime check turns the steady state into one
/// `metadata()` syscall while still seeing every writer (ours or an external
/// editor's). Our saves go through atomic rename, which always yields a fresh
/// mtime, so no explicit invalidation is needed.
static SETTINGS_CACHE: std::sync::Mutex<Option<(Option<SystemTime>, Option<PortalSettings>)>> =
    std::sync::Mutex::new(None);

pub fn load_settings() -> PortalSettings {
    let path = settings_file_path();
    let mtime = std::fs::metadata(&path)
        .ok()
        .and_then(|m| m.modified().ok());
    if let Ok(guard) = SETTINGS_CACHE.lock() {
        if let Some((cached_mtime, cached_settings)) = guard.as_ref() {
            if *cached_mtime == mtime {
                if let Some(settings) = cached_settings {
                    return settings.clone();
                }
            }
        }
    }
    let settings = match std::fs::read_to_string(&path) {
        Ok(data) => match serde_json::from_str(&data) {
            Ok(settings) => settings,
            Err(e) => {
                quarantine_corrupt_file(&path, "settings", &e);
                PortalSettings::default()
            }
        },
        Err(_) => PortalSettings::default(),
    };
    if let Ok(mut guard) = SETTINGS_CACHE.lock() {
        *guard = Some((mtime, Some(settings.clone())));
    }
    settings
}

pub fn save_settings(settings: &PortalSettings) {
    let path = settings_file_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(settings) {
        write_private_file(&path, &json);
    }
}

/// Load hosts from JSON file. A missing file yields just the local entry; a
/// corrupt file is quarantined as `.bad` (preserving the original) and yields
/// just the local entry — the empty list the user then sees is the visible
/// symptom of the corruption, not a silent discard.
///
/// After loading, credentials are restored from the system keychain.
/// If plaintext passwords are found in the JSON (legacy), they are
/// automatically migrated to the keychain and the file is re-saved.
pub fn load_hosts(path: &Path) -> Vec<HostEntry> {
    let mut hosts = if let Ok(data) = std::fs::read_to_string(path) {
        match serde_json::from_str::<Vec<HostEntry>>(&data) {
            Ok(hosts) => {
                let has_local = hosts.iter().any(|h| h.is_local);
                if has_local {
                    hosts
                } else {
                    let mut result = vec![HostEntry::new_local()];
                    result.extend(hosts);
                    result
                }
            }
            Err(e) => {
                quarantine_corrupt_file(path, "hosts", &e);
                vec![HostEntry::new_local()]
            }
        }
    } else {
        return vec![HostEntry::new_local()];
    };

    // Migrate plaintext passwords to keychain & restore from keychain
    let mut needs_resave = false;
    for host in &mut hosts {
        if host.is_local {
            continue;
        }
        // Hosts migrated to a keychain credential never authenticate through
        // the legacy embedded `auth` again (`classify_auth` prefers
        // `credential_id`), so restoring its secret here was 1-2 `security`
        // CLI spawns per host on every boot for nothing. The only consumer
        // was the missing-credential fallback — and silently resurrecting a
        // stale legacy secret for a credential the user deleted is worse than
        // failing that login with the existing "Credential id not found"
        // warning.
        if host.credential_id.is_some() {
            continue;
        }
        match &mut host.auth {
            AuthMethod::Password { password } => {
                if !password.is_empty() {
                    // Plaintext password in JSON — migrate to keychain
                    if store_host_credential(
                        &host.host,
                        host.port,
                        &host.username,
                        "password",
                        password,
                        &host.name,
                    ) {
                        password.clear();
                        needs_resave = true;
                    }
                } else {
                    // Empty password in JSON — restore from keychain
                    if let Some(secret) = load_host_credential(
                        &host.host,
                        host.port,
                        &host.username,
                        "password",
                        &host.name,
                    ) {
                        *password = secret;
                    }
                }
            }
            AuthMethod::Key { passphrase, .. } => {
                if !passphrase.is_empty() {
                    // Plaintext passphrase in JSON — migrate to keychain
                    if store_host_credential(
                        &host.host,
                        host.port,
                        &host.username,
                        "passphrase",
                        passphrase,
                        &host.name,
                    ) {
                        passphrase.clear();
                        needs_resave = true;
                    }
                } else {
                    // Empty passphrase in JSON — restore from keychain
                    if let Some(secret) = load_host_credential(
                        &host.host,
                        host.port,
                        &host.username,
                        "passphrase",
                        &host.name,
                    ) {
                        *passphrase = secret;
                    }
                }
            }
            AuthMethod::Agent | AuthMethod::None => {}
        }
    }

    if needs_resave {
        // Re-save with passwords stripped from JSON
        save_hosts(path, &hosts);
        log::info!("Migrated plaintext credentials to system keychain");
    }

    hosts
}

/// Serialize-agnostic write for every on-disk config file, restricted to
/// owner-only permissions (0600). Config JSON can carry secrets when a
/// keychain store fails (e.g. no `security` CLI on Linux keeps passwords as
/// a documented fallback), and session recordings may contain echoed output —
/// neither must be world-readable. Write errors are logged once instead of
/// being silently swallowed.
pub(crate) fn write_private_file(path: &Path, contents: &str) {
    if let Err(e) = atomic_write_private_file(path, contents.as_bytes()) {
        log::warn!("Failed to write {}: {}", path.display(), e);
    }
}

/// Write sensitive state through a same-directory temporary file and replace
/// the destination only after the complete contents are flushed to disk.
pub(crate) fn atomic_write_private_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    atomic_write_with(path, contents, PermissionPolicy::OwnerOnly)
}

/// Quarantine a config file that failed to parse: rename it to `<name>.bad`
/// and log the error. The rename is the point — the load path returns a
/// default and the app keeps running, so without it the next save would
/// silently overwrite the corrupt-but-recoverable original and destroy the
/// user's data for good.
fn quarantine_corrupt_file(path: &Path, context: &str, error: &serde_json::Error) {
    log::error!(
        "{}: corrupt file {} ({}); renamed .bad — original preserved there for recovery",
        context,
        path.display(),
        error
    );
    if let Err(e) = std::fs::rename(path, path.with_extension("bad")) {
        log::error!(
            "{}: could not quarantine {}: {}",
            context,
            path.display(),
            e
        );
    }
}

/// Atomic write for user files edited in Portal (the SFTP local editor):
/// the same temp + fsync + rename as [`atomic_write_private_file`], but the
/// replacement keeps the destination's existing permissions instead of
/// forcing owner-only — saving an executable script must not drop +x.
pub fn atomic_write_file_preserving_mode(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    atomic_write_with(path, contents, PermissionPolicy::PreserveExisting)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PermissionPolicy {
    /// New file is restricted to its owner (config/session data).
    OwnerOnly,
    /// New file inherits the destination's mode (user files being edited).
    PreserveExisting,
}

fn atomic_write_with(
    path: &Path,
    contents: &[u8],
    policy: PermissionPolicy,
) -> std::io::Result<()> {
    use std::io::Write;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let temp = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("portal"),
        uuid::Uuid::new_v4()
    ));
    let result = (|| {
        let mut file = std::fs::File::create(&temp)?;
        match policy {
            PermissionPolicy::OwnerOnly => crate::file_security::restrict_to_owner(&file),
            PermissionPolicy::PreserveExisting => {
                crate::file_security::preserve_existing_mode(&file, path)
            }
        }
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        if let Err(rename_error) = std::fs::rename(&temp, path) {
            // Windows refuses to replace an existing file with rename. This
            // fallback is intentionally narrow and only targets `path`.
            if path.exists() {
                std::fs::remove_file(path)?;
                std::fs::rename(&temp, path)?;
            } else {
                return Err(rename_error);
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Save hosts to JSON file. Creates parent directories if needed.
///
/// Passwords are stored in the system keychain; the JSON file only
/// contains empty password/passphrase fields.
pub fn save_hosts(path: &Path, hosts: &[HostEntry]) {
    // Build a version of hosts with secrets moved to keychain
    let cleaned: Vec<HostEntry> = hosts
        .iter()
        .map(|h| {
            if h.is_local {
                return h.clone();
            }
            let mut entry = h.clone();
            match &mut entry.auth {
                AuthMethod::Password { password } => {
                    if !password.is_empty()
                        && store_host_credential(
                            &h.host,
                            h.port,
                            &h.username,
                            "password",
                            password,
                            &h.name,
                        )
                    {
                        password.clear();
                    }
                    // If keychain store failed, keep plaintext as fallback
                }
                AuthMethod::Key {
                    key_path,
                    key_content,
                    passphrase,
                    key_in_keychain,
                } => {
                    // Import private key content into keychain (from file or pasted content)
                    if !*key_in_keychain {
                        let key_data = if !key_content.is_empty() {
                            // Use pasted key content
                            key_content.clone()
                        } else if !key_path.is_empty() {
                            // Read from local file
                            let expanded = if key_path.starts_with('~') {
                                if let Some(home) = dirs::home_dir() {
                                    home.join(&key_path[2..]).to_string_lossy().to_string()
                                } else {
                                    key_path.clone()
                                }
                            } else {
                                key_path.clone()
                            };
                            match std::fs::read_to_string(&expanded) {
                                Ok(content) => content,
                                Err(e) => {
                                    log::warn!("Failed to read key file {}: {}", expanded, e);
                                    String::new()
                                }
                            }
                        } else {
                            String::new()
                        };

                        if !key_data.is_empty()
                            && store_host_credential(
                                &h.host,
                                h.port,
                                &h.username,
                                "privatekey",
                                &key_data,
                                &h.name,
                            )
                        {
                            *key_in_keychain = true;
                            log::info!(
                                "Imported private key into keychain for {}@{}:{}",
                                h.username,
                                h.host,
                                h.port
                            );
                        }
                    }
                    if *key_in_keychain && !key_content.is_empty() {
                        // The PEM body now lives in the keychain — the JSON
                        // copy must go. This also scrubs stale in-memory key
                        // content on re-saves after the initial import (the
                        // import branch above is skipped once the flag is set).
                        key_content.clear();
                    }
                    if !passphrase.is_empty()
                        && store_host_credential(
                            &h.host,
                            h.port,
                            &h.username,
                            "passphrase",
                            passphrase,
                            &h.name,
                        )
                    {
                        passphrase.clear();
                    }
                }
                AuthMethod::Agent | AuthMethod::None => {}
            }
            entry
        })
        .collect();

    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(&cleaned) {
        write_private_file(path, &json);
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
}
