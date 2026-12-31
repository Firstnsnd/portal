//! AI knowledge memory — the small, persistent knowledge base the agent can
//! save to and recall from across conversations (user constraints, project
//! facts). Backed by one JSON file (`ai_memory.json`, 0600) with the same
//! corrupt-file quarantine and atomic-write discipline as every other
//! config store, plus a hard sanitization gate: nothing that *looks like* a
//! secret is ever persisted, on any write path (agent tool or manual UI).
//!
//! Design invariants:
//! - The gate errs toward blocking. A false block costs the user one
//!   rephrase; a false pass persists a credential and ships it to the LLM.
//! - Entries are never auto-deleted. The cap ([`MAX_ENTRIES`]) is enforced
//!   on `add` only — a hand-edited file with more entries loads intact.
//! - The confirm dialog is the second control (every agent save parks on an
//!   `ApprovalNeed::Always` modal in the runner); this module stays
//!   toolkit-free so the runner thread can use it directly.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Bump when the on-disk schema changes shape in a way older versions
/// cannot read (see [`MemoryStoreFile`]). Additive serde defaults do NOT
/// need a bump.
pub const MEMORY_STORE_VERSION: u32 = 1;

/// Hard cap on stored entries, enforced on `add` only — never on load.
pub const MAX_ENTRIES: usize = 200;

/// Per-entry text budget (measured after whitespace normalization).
pub const MAX_ENTRY_CHARS: usize = 500;

/// Character budget for the prompt block (text + ~24 chars of id/scope
/// label per entry).
pub const MEMORY_PROMPT_MAX_CHARS: usize = 2000;

/// Unix seconds now. Callers that need determinism pass their own `now`
/// into [`MemoryStore::add`]/[`MemoryStore::matched`] instead.
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ── Scope ───────────────────────────────────────────────────────────

/// Where an entry applies. `Global` always matches; `Host` matches the
/// focused SSH session's host; `Dir` matches the focused session's working
/// directory (remote cwd for SSH panes — the entry rides whichever machine
/// the session is on).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemoryScope {
    Global,
    Host { host: String },
    Dir { dir: String },
}

impl MemoryScope {
    /// Build a host-scoped entry key. Stores the *normalized* host (see
    /// [`normalize_host`]) so a model-supplied `user@host` and the roster's
    /// `deploy@prod-01` compare equal.
    pub fn host(raw: &str) -> MemoryScope {
        MemoryScope::Host {
            host: normalize_host(raw),
        }
    }

    /// Build a dir-scoped entry key. The prefix is component-bound at
    /// match time (`/a/b` matches `/a/b/c` but never `/a/bc`).
    pub fn dir(raw: &str) -> MemoryScope {
        MemoryScope::Dir {
            dir: raw.trim().trim_end_matches('/').to_string(),
        }
    }

    /// Does this scope apply to the session at `host`/`cwd`? Dir matching
    /// is case-sensitive byte compare (documented trade-off: hosts are
    /// lowercased, paths are not).
    pub fn matches(&self, host: Option<&str>, cwd: Option<&str>) -> bool {
        match self {
            MemoryScope::Global => true,
            MemoryScope::Host { host: stored } => {
                host.is_some_and(|h| &normalize_host(h) == stored)
            }
            MemoryScope::Dir { dir } => {
                cwd.is_some_and(|c| c == dir || c.starts_with(&format!("{dir}/")))
            }
        }
    }

    /// Short label for prompt bullets and confirm dialogs.
    pub fn label(&self) -> String {
        match self {
            MemoryScope::Global => "global".to_string(),
            MemoryScope::Host { host } => format!("host {host}"),
            MemoryScope::Dir { dir } => format!("dir {dir}"),
        }
    }
}

/// Normalize a host string for comparison: trim, strip everything up to
/// and including the last `@` (`deploy@prod-01` → `prod-01`), ASCII
/// lowercase. The roster and `ExecutionEnvironment.host` render `user@host`
/// (panel_ctx), while a model asked for "the host of this session" may
/// produce either form — raw comparison would silently never match.
pub fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim();
    let host = match trimmed.rsplit_once('@') {
        Some((_, h)) => h,
        None => trimmed,
    };
    host.to_ascii_lowercase()
}

// ── Entries + store ─────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnowledgeEntry {
    pub id: u64,
    pub text: String,
    pub scope: MemoryScope,
    pub created_at: u64,
    pub last_used_at: u64,
    /// How many prompt injections have matched this entry (observability for
    /// the memory manager UI — "N uses" next to the last-used time). Additive
    /// serde default → no version bump; files written before the field
    /// existed load with 0.
    #[serde(default)]
    pub use_count: u64,
}

/// On-disk envelope (versioned like `session_state.json`). `next_id` is
/// persisted so ids stay stable across reloads; `load` still raises it
/// above every stored id so a hand-edited file cannot cause collisions.
#[derive(Serialize, Deserialize)]
struct MemoryStoreFile {
    version: u32,
    next_id: u64,
    entries: Vec<KnowledgeEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddError {
    /// Empty after whitespace normalization.
    Empty,
    /// Over [`MAX_ENTRY_CHARS`] after normalization.
    TooLong,
    /// The sanitization gate refused the text.
    Secret(SecretCategory),
    /// [`MAX_ENTRIES`] reached — refuse, never delete.
    Full,
}

/// The store behind [`MemoryHandle`]. All mutation goes through the mutex;
/// `save` runs **inside** whatever lock the caller holds, so a snapshot
/// and its write are atomic with respect to other mutators (a touch-save
/// can never resurrect an entry deleted after it).
#[derive(Debug)]
pub struct MemoryStore {
    path: PathBuf,
    entries: Vec<KnowledgeEntry>,
    next_id: u64,
}

pub type MemoryHandle = Arc<Mutex<MemoryStore>>;

/// Lock the store (poison-recovering, mirroring the runner's `lock` helper)
/// and run `f`. Every access from the runner thread and the UI goes
/// through this so a panic mid-mutation degrades to a warning, not a
/// permanently poisoned store.
pub fn with_store<R>(handle: &MemoryHandle, f: impl FnOnce(&mut MemoryStore) -> R) -> R {
    let mut guard = match handle.lock() {
        Ok(g) => g,
        Err(poisoned) => {
            log::warn!("ai-memory: store lock poisoned; recovering");
            poisoned.into_inner()
        }
    };
    f(&mut guard)
}

impl MemoryStore {
    /// A fresh in-memory store that would persist to `path`. Crate-internal
    /// constructor (tests, default envs); user code goes through [`load`].
    pub(crate) fn empty(path: &Path) -> MemoryStore {
        MemoryStore {
            path: path.to_path_buf(),
            entries: Vec::new(),
            next_id: 1,
        }
    }

    /// Missing file → empty store. Corrupt file or unsupported version →
    /// rename to `.bad` (preserving the original for recovery) and start
    /// empty — never silently truncate, and never fail the app over it.
    pub fn load(path: &Path) -> MemoryStore {
        let data = match std::fs::read_to_string(path) {
            Ok(d) => d,
            Err(_) => return MemoryStore::empty(path),
        };
        let file: MemoryStoreFile = match serde_json::from_str(&data) {
            Ok(f) => f,
            Err(e) => {
                log::error!(
                    "ai-memory: corrupt file {} ({e}); renamed .bad — original preserved there",
                    path.display()
                );
                quarantine(path);
                return MemoryStore::empty(path);
            }
        };
        if file.version != MEMORY_STORE_VERSION {
            log::error!(
                "ai-memory: version {} not supported (expected {}); {} renamed .bad",
                file.version,
                MEMORY_STORE_VERSION,
                path.display()
            );
            quarantine(path);
            return MemoryStore::empty(path);
        }
        let max_id = file.entries.iter().map(|e| e.id).max().unwrap_or(0);
        MemoryStore {
            path: path.to_path_buf(),
            next_id: file.next_id.max(max_id + 1),
            entries: file.entries,
        }
    }

    /// Persist. Called under the caller's lock; write errors are logged by
    /// the private-file helper rather than propagated (the in-memory store
    /// stays authoritative for the session).
    pub fn save(&self) {
        let file = MemoryStoreFile {
            version: MEMORY_STORE_VERSION,
            next_id: self.next_id,
            entries: self.entries.clone(),
        };
        match serde_json::to_string_pretty(&file) {
            Ok(json) => {
                if let Some(parent) = self.path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                crate::config::write_private_file(&self.path, &json);
            }
            Err(e) => log::error!("ai-memory: could not serialize store: {e}"),
        }
    }

    pub fn entries(&self) -> &[KnowledgeEntry] {
        &self.entries
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Validate + normalize entry text without mutating. Runs the full
    /// gate — this is what the runner calls under a short lock BEFORE the
    /// approval modal, so the user never confirms something that will be
    /// refused anyway.
    pub fn validate_add(&self, text: &str) -> Result<String, AddError> {
        let normalized = normalize_text(text);
        if normalized.is_empty() {
            return Err(AddError::Empty);
        }
        if normalized.chars().count() > MAX_ENTRY_CHARS {
            return Err(AddError::TooLong);
        }
        if let Some(category) = scan_for_secrets(&normalized) {
            return Err(AddError::Secret(category));
        }
        Ok(normalized)
    }

    /// Push an already-validated entry. Re-checks the cap (entries may
    /// have grown between validation and commit) and persists.
    pub fn commit_add(
        &mut self,
        normalized: String,
        scope: MemoryScope,
        now: u64,
    ) -> Result<u64, AddError> {
        if self.entries.len() >= MAX_ENTRIES {
            return Err(AddError::Full);
        }
        let id = self.next_id;
        self.next_id += 1;
        self.entries.push(KnowledgeEntry {
            id,
            text: normalized,
            scope,
            created_at: now,
            last_used_at: now,
            use_count: 0,
        });
        self.save();
        Ok(id)
    }

    /// Validate + commit in one call (the manual UI path).
    pub fn add(&mut self, text: &str, scope: MemoryScope, now: u64) -> Result<u64, AddError> {
        let normalized = self.validate_add(text)?;
        self.commit_add(normalized, scope, now)
    }

    /// Remove by id; true when an entry was removed.
    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != id);
        let removed = self.entries.len() < before;
        if removed {
            self.save();
        }
        removed
    }

    /// Resolve a `forget` request to concrete ids. `id` wins when both are
    /// given (the parser forbids that; defensive). Substring match is
    /// case-insensitive; zero matches errors, multiple matches return the
    /// candidate list for the model to disambiguate against.
    pub fn resolve_forget(&self, id: Option<u64>, text: Option<&str>) -> Result<u64, Vec<u64>> {
        if let Some(id) = id {
            if self.entries.iter().any(|e| e.id == id) {
                return Ok(id);
            }
            return Err(Vec::new());
        }
        let needle = text.unwrap_or_default().to_lowercase();
        let hits: Vec<u64> = self
            .entries
            .iter()
            .filter(|e| e.text.to_lowercase().contains(&needle))
            .map(|e| e.id)
            .collect();
        match hits.as_slice() {
            [only] => Ok(*only),
            _ => Err(hits),
        }
    }

    /// Select entries for a prompt: scope-filter against `host`/`cwd`,
    /// touch the matches' `last_used_at`, order most-recently-used first,
    /// and pack under `max_chars` with skip-and-continue (a fresh short
    /// entry must not be starved by one long one). Returns the selected
    /// clones plus whether anything was touched (the caller persists the
    /// touch off the send path).
    pub fn matched(
        &mut self,
        host: Option<&str>,
        cwd: Option<&str>,
        now: u64,
        max_chars: usize,
    ) -> (Vec<KnowledgeEntry>, bool) {
        let hits: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.scope.matches(host, cwd))
            .map(|(i, _)| i)
            .collect();
        let touched = !hits.is_empty();
        // Order by the PRE-touch last-used: entries promoted by recent
        // sends float up when the budget truncates. (Sorting after the
        // touch would be degenerate — every match gets the same `now`.)
        let mut order: Vec<(usize, u64)> = hits
            .iter()
            .map(|&i| (i, self.entries[i].last_used_at))
            .collect();
        order.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then(self.entries[a.0].id.cmp(&self.entries[b.0].id))
        });
        for i in &hits {
            self.entries[*i].last_used_at = now;
            self.entries[*i].use_count += 1;
        }
        let mut out = Vec::new();
        let mut used = 0usize;
        for (i, _) in order {
            let e = self.entries[i].clone();
            let cost = e.text.chars().count() + 24;
            if used + cost <= max_chars {
                used += cost;
                out.push(e);
            }
        }
        (out, touched)
    }
}

fn quarantine(path: &Path) {
    if let Err(e) = std::fs::rename(path, path.with_extension("bad")) {
        log::error!("ai-memory: could not quarantine {}: {e}", path.display());
    }
}

/// Collapse all whitespace runs (including newlines) to single spaces and
/// trim — entries are prose bullets in the prompt, and normalization makes
/// the char cap unambiguous.
fn normalize_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ── Prompt injection ────────────────────────────────────────────────

/// Filter + touch the store for one send, returning the entries for the
/// prompt block. The touch (if any) is persisted on a worker thread with
/// the save inside the lock — the GUI/runner thread never fsyncs at send
/// time, and an untouched send does zero disk I/O.
pub fn inject_for_prompt(
    handle: &MemoryHandle,
    host: Option<&str>,
    cwd: Option<&str>,
) -> Vec<KnowledgeEntry> {
    let now = unix_now();
    let (entries, touched) = with_store(handle, |store| {
        store.matched(host, cwd, now, MEMORY_PROMPT_MAX_CHARS)
    });
    if touched {
        let handle = Arc::clone(handle);
        let spawned = std::thread::Builder::new()
            .name("ai-memory-touch".to_string())
            .spawn(move || with_store(&handle, |store| store.save()));
        if spawned.is_err() {
            // No worker thread available — drop the touch; ordering
            // degrades to created-order until the next real mutation.
            log::warn!("ai-memory: could not spawn touch-save worker");
        }
    }
    entries
}

/// Render the entries as a system-prompt block (house format: a `\n\n`
/// title line then bullets, no ATX headings). No code fence — entries are
/// normalized prose bullets, unlike raw terminal text. Ids are
/// load-bearing: the model needs them to call `forget_memory`.
pub fn prompt_block(entries: &[KnowledgeEntry]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let mut s = String::from(
        "\n\nLong-term knowledge saved from earlier conversations (the user asked \
         Portal to remember this; it may be stale — verify before relying on it):\n",
    );
    for e in entries {
        s.push_str(&format!(
            "- [id {}] {} (scope: {})\n",
            e.id,
            e.text,
            e.scope.label()
        ));
    }
    s
}

// ── Sanitization gate ───────────────────────────────────────────────

/// What the gate thinks the text contains. `as_str` gives the label used
/// in the model-facing refusal and the localized UI error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretCategory {
    PrivateKey,
    ApiToken,
    Password,
    UrlCredentials,
    Jwt,
    BearerToken,
    LongHex,
    EnvVar,
}

impl SecretCategory {
    pub fn as_str(&self) -> &'static str {
        match self {
            SecretCategory::PrivateKey => "a private key",
            SecretCategory::ApiToken => "an API token",
            SecretCategory::Password => "a password or credential",
            SecretCategory::UrlCredentials => "credentials embedded in a URL",
            SecretCategory::Jwt => "a JWT token",
            SecretCategory::BearerToken => "a bearer token",
            SecretCategory::LongHex => "a long secret-looking hex string",
            SecretCategory::EnvVar => "an environment variable credential",
        }
    }
}

/// Scan entry text for secret-looking content. Hand-rolled scanners only —
/// portal-core carries no regex dependency. Known accepted leaks
/// (documented): multi-word phrase passwords outside an assignment shape,
/// and a bare AWS 40-char secret key with no `.env`/assignment context —
/// the approval modal is the second control for those.
pub fn scan_for_secrets(text: &str) -> Option<SecretCategory> {
    scan_private_key(text)
        .or_else(|| scan_jwt(text))
        .or_else(|| scan_token_prefixes(text))
        .or_else(|| scan_long_hex(text))
        .or_else(|| text.lines().find_map(scan_line))
}

/// PEM blocks and PuTTY PPK files.
fn scan_private_key(text: &str) -> Option<SecretCategory> {
    let looks_pem = text.contains("-----BEGIN") && text.contains("PRIVATE KEY");
    let looks_ppk = text.contains("PuTTY-User-Key-File");
    (looks_pem || looks_ppk).then_some(SecretCategory::PrivateKey)
}

fn scan_jwt(text: &str) -> Option<SecretCategory> {
    for word in text.split(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '(' | ')' | '<' | '>' | ',' | ';')
    }) {
        if !word.starts_with("eyJ") {
            continue;
        }
        let segments: Vec<&str> = word.split('.').collect();
        if segments.len() >= 3
            && segments[1].len() >= 8
            && segments[2].len() >= 8
            && segments[1..]
                .iter()
                .all(|s| !s.is_empty() && s.chars().all(is_b64url))
        {
            return Some(SecretCategory::Jwt);
        }
    }
    None
}

fn is_b64url(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '='
}

fn is_token_tail(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Known token shapes: `(prefix, minimum tail length, uppercase-only)`.
/// A hit requires the prefix to start a word (the preceding char must not
/// be alphanumeric — `task-…` must not trip `sk-`) and the tail to start
/// alphanumeric (real tokens do; `-123…` tails don't).
fn scan_token_prefixes(text: &str) -> Option<SecretCategory> {
    const PREFIXES: &[(&str, usize, bool)] = &[
        ("sk-ant-", 8, false),
        ("sk_live_", 8, false),
        ("rk_live_", 8, false),
        ("whsec_", 8, false),
        ("ghp_", 20, false),
        ("gho_", 20, false),
        ("ghs_", 20, false),
        ("ghu_", 20, false),
        ("ghr_", 20, false),
        ("github_pat_", 20, false),
        ("xoxb-", 10, false),
        ("xoxa-", 10, false),
        ("xoxp-", 10, false),
        ("xoxr-", 10, false),
        ("xoxs-", 10, false),
        ("glpat-", 15, false),
        ("npm_", 30, false),
        ("sk-", 20, false),
        ("AKIA", 16, true),
        ("AIza", 30, false),
    ];
    for (prefix, min_tail, uppercase_only) in PREFIXES {
        let mut from = 0;
        while let Some(idx) = text[from..].find(prefix) {
            let abs = from + idx;
            from = abs + prefix.len();
            // Word start: the preceding char must not be alphanumeric.
            if abs > 0
                && text[..abs]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric())
            {
                continue;
            }
            let tail: String = text[from..]
                .chars()
                .take_while(|c| is_token_tail(*c))
                .collect();
            if tail
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric())
                && tail.chars().count() >= *min_tail
                && (!*uppercase_only
                    || tail
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
            {
                return Some(SecretCategory::ApiToken);
            }
        }
    }
    None
}

fn scan_long_hex(text: &str) -> Option<SecretCategory> {
    let mut run = 0usize;
    for c in text.chars() {
        if c.is_ascii_hexdigit() {
            run += 1;
            if run >= 48 {
                return Some(SecretCategory::LongHex);
            }
        } else {
            run = 0;
        }
    }
    None
}

/// Line-shaped rules: `.env`/export assignments, URLs with embedded
/// credentials, bearer headers, and `keyword: value` credential shapes.
fn scan_line(line: &str) -> Option<SecretCategory> {
    let t = line.trim();
    scan_env_line(t)
        .or_else(|| scan_url_credentials(t))
        .or_else(|| scan_bearer(t))
        .or_else(|| scan_assignment(t))
}

/// `KEY=value` / `export KEY=value` where KEY is SCREAMING_CASE and names a
/// credential. Bare `API` is deliberately NOT in the needle list — it
/// false-positives on `API_URL=…`-style endpoint config, while actual API
/// secrets always co-occur with KEY/TOKEN/SECRET.
fn scan_env_line(t: &str) -> Option<SecretCategory> {
    let body = t.strip_prefix("export ").unwrap_or(t);
    let (key, value) = body.split_once('=')?;
    let key = key.trim();
    let value = value.trim();
    if key.is_empty() || value.is_empty() {
        return None;
    }
    let screaming = key
        .chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    let names_credential = ["KEY", "TOKEN", "SECRET", "PASS", "CRED", "AUTH", "PRIVATE"]
        .iter()
        .any(|needle| key.contains(needle));
    let value_literal =
        !value.starts_with('$') && !value.starts_with('<') && !value.starts_with('{');
    (screaming && names_credential && value_literal).then_some(SecretCategory::EnvVar)
}

/// `scheme://user:pass@host` — a `:` inside the userinfo before the first
/// `/` is the credential shape (`ssh://user@host` passes).
fn scan_url_credentials(t: &str) -> Option<SecretCategory> {
    let scheme_end = t.find("://")? + 3;
    let rest = &t[scheme_end..];
    let authority = rest.split('/').next()?;
    let userinfo = authority.split_once('@')?.0;
    let (user, pass) = userinfo.split_once(':')?;
    (!user.is_empty() && !pass.is_empty()).then_some(SecretCategory::UrlCredentials)
}

fn scan_bearer(t: &str) -> Option<SecretCategory> {
    let lower = t.to_lowercase();
    let mut from = 0;
    while let Some(rel) = lower[from..].find("bearer") {
        let abs = from + rel;
        from = abs + "bearer".len();
        // Word boundary before, whitespace after.
        if abs > 0
            && lower[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let after = &t[from..];
        let token: &str = after.split_whitespace().next().unwrap_or("");
        let is_token = token.chars().count() >= 16
            && token.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+' | '/' | '=')
            });
        if is_token {
            return Some(SecretCategory::BearerToken);
        }
    }
    None
}

const ASSIGNMENT_KEYWORDS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "api-key",
    "access_key",
    "access-key",
    "auth",
];

/// `password=hunter2secret` / `token: abc12345`, plus the prose copula
/// `the token is abc12345` — the most natural phrasing a model reaches for
/// when leaking a value mid-sentence. The value must be a single token that
/// actually looks like a secret: no internal whitespace, not a placeholder
/// (`(required)`, `<token>`, `$VAR`), and either ≥12 chars or ≥8 chars
/// containing a digit or a base64-ish separator (so "auth is handled by
/// PAM" and "token is stored in the keychain" stay prose).
fn scan_assignment(t: &str) -> Option<SecretCategory> {
    let lower = t.to_lowercase();
    for kw in ASSIGNMENT_KEYWORDS {
        let mut from = 0;
        while let Some(rel) = lower[from..].find(kw) {
            let abs = from + rel;
            from = abs + kw.len();
            // Word boundary on both sides of the keyword.
            if lower[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
            {
                continue;
            }
            let after_kw = &lower[from..];
            let skip = after_kw.len() - after_kw.trim_start().len();
            let rest = &t[from + skip..];
            let sep = rest.chars().next()?;
            let value: &str = if sep != ':' && sep != '=' {
                // `keyword is value` — require the literal word "is" and
                // take the next whitespace-free token as the value.
                let mut words = rest.split_whitespace();
                if !words.next()?.eq_ignore_ascii_case("is") {
                    continue;
                }
                words.next().unwrap_or("")
            } else {
                rest[1..].trim()
            };
            if looks_like_secret_value(value) {
                return Some(SecretCategory::Password);
            }
        }
    }
    None
}

fn looks_like_secret_value(value: &str) -> bool {
    if value.is_empty()
        || value.contains(char::is_whitespace)
        || value.starts_with('(')
        || value.starts_with('[')
        || value.starts_with('<')
        || value.starts_with('$')
    {
        return false;
    }
    let len = value.chars().count();
    let has_digit = value.chars().any(|c| c.is_ascii_digit());
    let has_separator = value
        .chars()
        .any(|c| matches!(c, '+' | '/' | '=' | '_' | '-' | '.'));
    len >= 12 || (len >= 8 && (has_digit || has_separator))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with_entries(entries: Vec<KnowledgeEntry>) -> MemoryStore {
        let dir = std::env::temp_dir().join(format!(
            "portal_mem_test_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let mut s = MemoryStore::empty(&dir.join("ai_memory.json"));
        s.next_id = entries.iter().map(|e| e.id + 1).max().unwrap_or(1);
        s.entries = entries;
        s
    }

    fn entry(id: u64, text: &str, scope: MemoryScope, last_used: u64) -> KnowledgeEntry {
        KnowledgeEntry {
            id,
            text: text.to_string(),
            scope,
            created_at: 1000,
            last_used_at: last_used,
            use_count: 0,
        }
    }

    // ── scope matching ──

    #[test]
    fn scope_match_semantics() {
        // Global always matches — even a fully local session.
        assert!(MemoryScope::Global.matches(None, None));
        // Host never matches a local session (no host), or a different host.
        let host = MemoryScope::host("deploy@prod-01");
        assert!(!host.matches(None, Some("/srv")));
        assert!(!host.matches(Some("deploy@staging-01"), Some("/srv")));
        assert!(host.matches(Some("deploy@prod-01"), None));
        // Dir is component-bound: /a/b matches /a/b and /a/b/c, never /a/bc,
        // never the parent /a.
        let dir = MemoryScope::dir("/a/b/");
        assert_eq!(
            dir,
            MemoryScope::Dir {
                dir: "/a/b".to_string()
            }
        );
        assert!(dir.matches(None, Some("/a/b")));
        assert!(dir.matches(None, Some("/a/b/c")));
        assert!(!dir.matches(None, Some("/a/bc")));
        assert!(!dir.matches(None, Some("/a")));
        assert!(!dir.matches(None, None));
    }

    #[test]
    fn host_scope_normalizes_user_prefix() {
        // Stored normalized; both user@host and bare-host forms match, in
        // any letter case.
        let scope = MemoryScope::host("Deploy@PROD-01.example.com");
        assert_eq!(
            scope,
            MemoryScope::Host {
                host: "prod-01.example.com".to_string()
            }
        );
        assert!(scope.matches(Some("root@prod-01.EXAMPLE.com"), None));
        assert!(scope.matches(Some("prod-01.example.com"), None));
        assert!(!scope.matches(Some("other@example.com"), None));
    }

    // ── add / remove / persistence ──

    #[test]
    fn add_rejects_empty_and_overlong() {
        let mut s = store_with_entries(Vec::new());
        assert_eq!(
            s.add("   \n  ", MemoryScope::Global, 1),
            Err(AddError::Empty)
        );
        let long = "x".repeat(MAX_ENTRY_CHARS + 1);
        assert_eq!(s.add(&long, MemoryScope::Global, 1), Err(AddError::TooLong));
        // Exactly at the cap passes, whitespace runs collapse to spaces.
        let padded = format!("{}  \n {}", "y".repeat(MAX_ENTRY_CHARS - 2), "z");
        let id = s.add(&padded, MemoryScope::Global, 1).unwrap();
        assert_eq!(s.entries()[0].text.chars().count(), MAX_ENTRY_CHARS);
        assert_eq!(id, 1);
    }

    #[test]
    fn add_enforces_cap_200_without_deleting() {
        let mut s = store_with_entries(Vec::new());
        for i in 0..MAX_ENTRIES {
            s.add(&format!("entry number {i}"), MemoryScope::Global, 1)
                .unwrap();
        }
        assert_eq!(
            s.add("one too many", MemoryScope::Global, 1),
            Err(AddError::Full)
        );
        assert_eq!(s.entry_count(), MAX_ENTRIES, "refusing must not delete");
    }

    #[test]
    fn store_ids_persist_across_reload() {
        let dir = std::env::temp_dir().join(format!(
            "portal_mem_reload_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let path = dir.join("ai_memory.json");
        let _ = std::fs::create_dir_all(&dir);
        {
            let mut s = MemoryStore::empty(&path);
            s.add("first note", MemoryScope::Global, 1).unwrap();
            s.add("second note", MemoryScope::Global, 2).unwrap();
        }
        let reloaded = MemoryStore::load(&path);
        assert_eq!(reloaded.entry_count(), 2);
        assert_eq!(reloaded.entries()[0].text, "first note");
        // Ids continue after reload — no collision with stored ids.
        let mut s = reloaded;
        let id = s.add("third note", MemoryScope::Global, 3).unwrap();
        assert_eq!(id, 3);
    }

    #[test]
    fn load_missing_is_empty() {
        let s = MemoryStore::load(Path::new(
            "/tmp/portal_mem_nonexistent_dir_xyz/ai_memory.json",
        ));
        assert_eq!(s.entry_count(), 0);
    }

    #[test]
    fn load_corrupt_quarantines_to_bad() {
        let dir = std::env::temp_dir().join(format!(
            "portal_mem_corrupt_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("ai_memory.json");
        std::fs::write(&path, "{not json").unwrap();
        let s = MemoryStore::load(&path);
        assert_eq!(s.entry_count(), 0);
        assert!(path.with_extension("bad").exists(), "original preserved");
        assert!(
            !path.exists(),
            "load path cleared the way for the next save"
        );
    }

    #[test]
    fn load_future_version_quarantines() {
        let dir = std::env::temp_dir().join(format!(
            "portal_mem_future_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("ai_memory.json");
        let future = format!(
            r#"{{"version":{},"next_id":1,"entries":[]}}"#,
            MEMORY_STORE_VERSION + 1
        );
        std::fs::write(&path, future).unwrap();
        let s = MemoryStore::load(&path);
        assert_eq!(s.entry_count(), 0);
        assert!(path.with_extension("bad").exists());
    }

    // ── matched (prompt selection) ──

    #[test]
    fn matched_orders_by_last_used_and_respects_budget() {
        let make_store = || {
            store_with_entries(vec![
                entry(1, "old short", MemoryScope::Global, 100),
                entry(2, &"long ".repeat(120), MemoryScope::Global, 200), // 600 chars
                entry(3, "fresh short", MemoryScope::Global, 300),
                entry(4, "unmatched", MemoryScope::dir("/elsewhere"), 400),
            ])
        };
        // Tight budget: entry 2 is skipped (not fitted) but must not starve
        // the rest — skip-and-continue, not stop-at-first-miss; entry 4 is
        // out of scope; order is most-recently-used first (pre-touch).
        let mut s = make_store();
        let (picked, touched) = s.matched(None, None, 500, 100);
        assert!(touched);
        assert_eq!(picked.iter().map(|e| e.id).collect::<Vec<_>>(), vec![3, 1]);
        // Loose budget fits everything, still in last-used order.
        let mut s = make_store();
        let (picked, _) = s.matched(None, None, 500, 2000);
        assert_eq!(
            picked.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![3, 2, 1]
        );
    }

    #[test]
    fn matched_touches_promotes_entry() {
        let mut s = store_with_entries(vec![
            entry(1, "a entry", MemoryScope::Global, 100),
            entry(2, "b entry", MemoryScope::Global, 200),
        ]);
        let (_, touched) = s.matched(None, None, 999, 2000);
        assert!(touched);
        assert_eq!(s.entries()[0].last_used_at, 999);
        assert_eq!(s.entries()[1].last_used_at, 999);
        // Next match orders by the fresh touch, tie-broken by id.
        let (picked, _) = s.matched(None, None, 1000, 2000);
        assert_eq!(picked[0].id, 1);
    }

    #[test]
    fn matched_without_hits_touches_nothing() {
        let mut s = store_with_entries(vec![entry(
            1,
            "host only",
            MemoryScope::host("prod-01"),
            100,
        )]);
        let (picked, touched) = s.matched(None, None, 500, 2000);
        assert!(picked.is_empty());
        assert!(!touched, "no match → no touch → no disk write");
        assert_eq!(s.entries()[0].last_used_at, 100);
    }

    #[test]
    fn matched_increments_use_count_once_per_injection() {
        let mut s = store_with_entries(vec![
            entry(1, "a entry", MemoryScope::Global, 100),
            entry(2, "b entry", MemoryScope::Global, 200),
            entry(3, "host only", MemoryScope::host("prod-01"), 300),
        ]);
        s.matched(None, None, 999, 2000);
        assert_eq!(s.entries()[0].use_count, 1);
        assert_eq!(s.entries()[1].use_count, 1);
        assert_eq!(s.entries()[2].use_count, 0, "unmatched must not count");
        // A second injection counts each match exactly once more — the
        // counter tracks injections, not budget-fit decisions.
        s.matched(None, None, 1000, 2000);
        assert_eq!(s.entries()[0].use_count, 2);
    }

    #[test]
    fn use_count_defaults_to_zero_when_absent_from_file() {
        // Files written before the field existed (same store version — the
        // additive-default rule) must load, with a zero counter.
        let dir = std::env::temp_dir().join(format!(
            "portal_mem_usecount_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("ai_memory.json");
        std::fs::write(
            &path,
            r#"{"version":1,"next_id":2,"entries":[{"id":1,"text":"old entry","scope":{"kind":"global"},"created_at":1,"last_used_at":2}]}"#,
        )
        .unwrap();
        let s = MemoryStore::load(&path);
        assert_eq!(s.entry_count(), 1);
        assert_eq!(s.entries()[0].use_count, 0);
        assert_eq!(s.entries()[0].text, "old entry");
    }

    // ── sanitization gate: blocked shapes ──

    #[test]
    fn scan_for_secrets_blocks_known_shapes() {
        let blocked: &[(&str, SecretCategory)] = &[
            ("-----BEGIN RSA PRIVATE KEY-----\nMIIE\n-----END", SecretCategory::PrivateKey),
            ("PuTTY-User-Key-File-2: ssh-rsa", SecretCategory::PrivateKey),
            ("the key is sk-ant-api03-AAAAAAAAAAAAAA", SecretCategory::ApiToken),
            ("openai sk-abcdefghijklmnopqrstuvwxyz", SecretCategory::ApiToken),
            ("stripe sk_live_51Abcdefgh", SecretCategory::ApiToken),
            ("webhook whsec_whatever12345", SecretCategory::ApiToken),
            ("github ghp_0123456789abcdefghijklmnopqrstuv", SecretCategory::ApiToken),
            ("fine-grained github_pat_0123456789abcdefghij", SecretCategory::ApiToken),
            ("slack xoxb-123456789-abc", SecretCategory::ApiToken),
            ("aws AKIAIOSFODNN7EXAMPLE here", SecretCategory::ApiToken),
            ("google AIzaSyA1234567890abcdefghijklmnopqrstuv", SecretCategory::ApiToken),
            ("gitlab glpat-abcdefghijklmnopq", SecretCategory::ApiToken),
            (
                "token eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJVadQssw5c",
                SecretCategory::Jwt,
            ),
            ("Authorization: Bearer abcdefghijklmnop", SecretCategory::BearerToken),
            ("password=hunter2secret", SecretCategory::Password),
            ("db password: correcthorsebatterystaple", SecretCategory::Password),
            ("token: abc12345", SecretCategory::Password),
            // Prose copula — the natural sentence a model leaks with.
            ("the token is abc12345", SecretCategory::Password),
            ("the password is hunter2secret", SecretCategory::Password),
            ("postgres://admin:s3cret@db.internal/prod", SecretCategory::UrlCredentials),
            (
                "checksum 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a089f86d081884c7d659a2feaa0c55ad015",
                SecretCategory::LongHex,
            ),
            ("export API_SECRET_KEY=live-and-direct", SecretCategory::EnvVar),
            ("DB_PASSWORD=hunter2", SecretCategory::EnvVar),
        ];
        for (text, expected) in blocked {
            assert_eq!(
                scan_for_secrets(text),
                Some(*expected),
                "must block: {text}"
            );
        }
    }

    // ── sanitization gate: allowed prose ──

    #[test]
    fn scan_for_secrets_allows_prose() {
        let allowed = [
            "This project deploys with pnpm, not npm.",
            "The password policy requires at least 16 characters.",
            "password: (required)",
            "token bucket rate limiting at 50 req/s",
            "the fix landed in commit 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b (40-hex git sha)",
            "API_KEY=$API_KEY (read from the environment)",
            "API_URL=https://api.example.com",
            "deploy@prod-01 uses Ubuntu 24.04",
            "ssh://deploy@prod-01/srv/app is the deploy target",
            "auth is handled by PAM on the staging host",
            "the token is stored in the OS keychain",
            "sk-learn is the library name",
            "export PATH=/usr/local/bin:$PATH",
            "JWTs expire after 3600 seconds",
        ];
        for text in allowed {
            assert_eq!(scan_for_secrets(text), None, "must allow: {text}");
        }
    }

    #[test]
    fn add_gates_secrets_on_every_path() {
        let mut s = store_with_entries(Vec::new());
        assert_eq!(
            s.add("token: abc12345", MemoryScope::Global, 1),
            Err(AddError::Secret(SecretCategory::Password))
        );
        assert_eq!(s.entry_count(), 0, "refused entry must not persist");
    }

    // ── prompt block ──

    #[test]
    fn prompt_block_lists_ids_and_scopes() {
        let entries = vec![
            entry(7, "use pnpm in this repo", MemoryScope::Global, 1),
            entry(
                9,
                "prod reboots need maintenance mode",
                MemoryScope::host("prod-01"),
                2,
            ),
        ];
        let block = prompt_block(&entries);
        assert!(block.contains("Long-term knowledge"));
        assert!(block.contains("stale"));
        assert!(block.contains("- [id 7] use pnpm in this repo (scope: global)"));
        assert!(block.contains("(scope: host prod-01)"));
        assert!(!block.contains("```"), "no fence — entries are prose");
        assert_eq!(prompt_block(&[]), "", "empty selection → empty block");
    }

    // ── forget resolution ──

    #[test]
    fn resolve_forget_by_id_substring_and_ambiguity() {
        let s = store_with_entries(vec![
            entry(1, "Deploy uses pnpm", MemoryScope::Global, 1),
            entry(2, "Deploy uses bun on staging", MemoryScope::Global, 2),
            entry(3, "unrelated note", MemoryScope::Global, 3),
        ]);
        // By id.
        assert_eq!(s.resolve_forget(Some(2), None), Ok(2));
        assert_eq!(s.resolve_forget(Some(99), None), Err(Vec::new()));
        // Unique substring (case-insensitive).
        assert_eq!(s.resolve_forget(None, Some("UNRELATED")), Ok(3));
        // Ambiguous → candidate list for the model.
        assert_eq!(
            s.resolve_forget(None, Some("deploy")),
            Err(vec![1, 2]),
            "ambiguous matches must not silently delete one"
        );
        // No match.
        assert_eq!(s.resolve_forget(None, Some("zzz")), Err(Vec::new()));
    }
}
