//! # File-based skills (markdown instruction files)
//!
//! The heavier sibling of [`crate::agent::skills`]: one markdown file per
//! skill, an optional `---` frontmatter carrying `name`/`description`, and
//! a free-form instruction body (multi-step workflows included). Skills are
//! gathered from a global library directory plus a project layer that
//! follows the focused session's machine (`<cwd>/.portal/skills`, local or
//! remote).
//!
//! Disclosure is progressive: the system prompt carries only the roster
//! (name + description + source path); the model pulls the full body in
//! with the `load_skill` tool, which parks on the command-approval dialog
//! every time. This module owns parsing, scanning, the roster block and
//! name resolution — the tool wiring lives in [`crate::agent::tools`] and
//! [`crate::agent::runner`].
//!
//! Parsing is hand-rolled on purpose (see the note in `memory.rs`):
//! portal-core carries no regex/YAML/markdown dependencies, and the
//! frontmatter we accept is deliberately tiny (`key: value` lines).

use crate::agent::store::FileStore;
use crate::agent::types::Scope;

/// Cap on how many skill files the scan keeps (mirrors `skills.rs`).
pub const MAX_SKILL_FILES: usize = 40;
/// Hard char budget for the rendered roster block.
pub const MAX_ROSTER_CHARS: usize = 4_000;
/// Per-skill cap on the rendered description.
pub const MAX_DESCRIPTION_CHARS: usize = 200;
/// Cap on the body preview shown in the approval dialog.
pub const APPROVAL_PREVIEW_CHARS: usize = 2_000;
/// Skill files are markdown.
pub const SKILL_EXT: &str = "md";

/// Which layer a skill file came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillSource {
    /// The global library (`config::skills_dir()`).
    Global,
    /// `<cwd>/.portal/skills` on the focused session's machine.
    Project,
}

impl SkillSource {
    pub fn as_str(self) -> &'static str {
        match self {
            SkillSource::Global => "global",
            SkillSource::Project => "project",
        }
    }
}

/// One scanned skill file. `path` doubles as the approval-dialog label and
/// the path `load_skill` re-reads (through the store for `scope`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFile {
    pub name: String,
    pub description: String,
    pub source: SkillSource,
    pub path: String,
    /// Which machine `path` lives on → which [`FileStore`] reads it.
    pub scope: Scope,
}

/// The directories a run's file skills are scanned from. Frozen by the UI
/// send paths (zero I/O there); the actual scan happens on the runner
/// thread before turn 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDirs {
    /// Global library on the machine Portal runs on.
    pub global_dir: String,
    /// Project layer on the focused session's machine. `None` when the cwd
    /// is unknown or the remote side was not ready at send time.
    pub project_dir: Option<String>,
    pub project_scope: Scope,
}

impl SkillDirs {
    /// Fold used by both UI send paths. `remote_ready` is the send-time
    /// `ExecEnvStatus::Ready` snapshot: a not-ready remote skips the
    /// project layer so the runner's scan cannot stall the turn's start.
    pub fn for_session(default_scope: Scope, cwd: &str, remote_ready: bool) -> Self {
        let global_dir = crate::config::skills_dir().to_string_lossy().into_owned();
        let cwd = cwd.trim();
        let project_dir = match default_scope {
            Scope::Local => {
                if cwd.is_empty() {
                    None
                } else {
                    Some(
                        std::path::Path::new(cwd)
                            .join(".portal")
                            .join("skills")
                            .to_string_lossy()
                            .into_owned(),
                    )
                }
            }
            Scope::Remote => {
                if !remote_ready {
                    None
                } else {
                    let dir = cwd.trim_end_matches('/');
                    if dir.is_empty() {
                        None
                    } else {
                        Some(format!("{dir}/.portal/skills"))
                    }
                }
            }
        };
        Self {
            global_dir,
            project_dir,
            project_scope: default_scope,
        }
    }

    /// Test constructor with injected dirs (no config/env coupling).
    #[cfg(test)]
    pub fn for_test(global_dir: &str, project_dir: Option<&str>, project_scope: Scope) -> Self {
        Self {
            global_dir: global_dir.to_string(),
            project_dir: project_dir.map(str::to_string),
            project_scope,
        }
    }
}

/// Result of parsing one skill file's frontmatter + body. Never fails:
/// a file with no frontmatter parses as `name: None` + whole content.
pub struct ParsedSkillDoc {
    /// Frontmatter `name`, already validated — `None` → caller falls back
    /// to the file stem.
    pub name: Option<String>,
    pub description: String,
    pub body: String,
}

/// Parse a skill file. Frontmatter opens with a line that is exactly `---`
/// (trailing blanks tolerated) and closes at the next `---` line; entries
/// are `key: value` split on the FIRST `:`, keys matched case-insensitively,
/// one optional pair of surrounding quotes stripped from values. Unknown
/// keys are ignored. No frontmatter → the whole content is the body.
pub fn parse_skill_doc(file_stem: &str, content: &str) -> ParsedSkillDoc {
    let _ = file_stem; // unused here; kept for signature symmetry with callers
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut lines = content.lines();
    match lines.next() {
        Some(first) if first.trim() == "---" => {}
        _ => {
            return ParsedSkillDoc {
                name: None,
                description: String::new(),
                body: content.to_string(),
            };
        }
    }
    let mut name: Option<String> = None;
    let mut description = String::new();
    let mut body = String::new();
    let mut in_frontmatter = true;
    for raw in lines {
        if in_frontmatter {
            if raw.trim() == "---" {
                in_frontmatter = false;
                continue;
            }
            let Some((key, value)) = raw.split_once(':') else {
                continue;
            };
            let value = strip_quotes(value.trim());
            match key.trim().to_ascii_lowercase().as_str() {
                "name" => name = sanitize_skill_name(&value),
                "description" => description = value,
                _ => {}
            }
        } else {
            body.push_str(raw);
            body.push('\n');
        }
    }
    ParsedSkillDoc {
        name,
        description,
        body,
    }
}

/// Validate a skill name: non-empty, at most 64 chars, no control
/// characters. CJK is fine — names are match keys only, never executed and
/// never used as paths (file stems cannot contain `/`).
pub fn sanitize_skill_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 64 {
        return None;
    }
    if trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_string())
}

fn strip_quotes(value: &str) -> String {
    let bytes = value.as_bytes();
    if value.len() >= 2
        && ((bytes[0] == b'"' && bytes[value.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[value.len() - 1] == b'\''))
    {
        value[1..value.len() - 1].to_string()
    } else {
        value.to_string()
    }
}

/// Scan both layers and merge, project shadowing global on the resolved
/// name (case-insensitive). Per-file problems are skip-and-log — a broken
/// skill file must never break the roster or the send. A missing/unreadable
/// directory is simply an empty layer.
pub fn scan_dirs(
    dirs: &SkillDirs,
    local: &dyn FileStore,
    remote: Option<&dyn FileStore>,
) -> Vec<SkillFile> {
    let mut files = Vec::new();
    read_layer(
        local,
        &dirs.global_dir,
        SkillSource::Global,
        Scope::Local,
        &mut files,
    );
    if let Some(project_dir) = &dirs.project_dir {
        match dirs.project_scope {
            Scope::Local => read_layer(
                local,
                project_dir,
                SkillSource::Project,
                Scope::Local,
                &mut files,
            ),
            Scope::Remote => match remote {
                Some(store) => read_layer(
                    store,
                    project_dir,
                    SkillSource::Project,
                    Scope::Remote,
                    &mut files,
                ),
                None => log::warn!("ai-skills: remote project dir set but no remote store"),
            },
        }
    }
    // Project shadows global: drop every global entry whose resolved name
    // collides with a project entry.
    let project_names: Vec<String> = files
        .iter()
        .filter(|f| f.source == SkillSource::Project)
        .map(|f| f.name.to_lowercase())
        .collect();
    files.retain(|f| {
        f.source != SkillSource::Global || !project_names.contains(&f.name.to_lowercase())
    });
    files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    if files.len() > MAX_SKILL_FILES {
        log::warn!(
            "ai-skills: {} skill files found, keeping the first {MAX_SKILL_FILES}",
            files.len()
        );
        files.truncate(MAX_SKILL_FILES);
    }
    files
}

fn read_layer(
    store: &dyn FileStore,
    dir: &str,
    source: SkillSource,
    scope: Scope,
    out: &mut Vec<SkillFile>,
) {
    let entries = match store.list(dir) {
        Ok(entries) => entries,
        Err(e) => {
            // Missing dir is the normal case (the global library is never
            // created for the user); anything else is logged too.
            log::warn!("ai-skills: skipping skill dir {dir}: {e}");
            return;
        }
    };
    for entry in entries {
        if entry.is_dir || !is_skill_file(&entry.name) {
            continue;
        }
        let path = join_path(dir, &entry.name);
        let content = match store.read(&path) {
            Ok(content) => content,
            Err(e) => {
                log::warn!("ai-skills: skipping {}: {e}", path);
                continue;
            }
        };
        let stem = file_stem(&entry.name);
        let doc = parse_skill_doc(&stem, &content);
        if doc.body.trim().is_empty() {
            log::warn!(
                "ai-skills: skipping {} (no closing --- or empty body)",
                path
            );
            continue;
        }
        let name = match doc.name.or_else(|| sanitize_skill_name(&stem)) {
            Some(name) => name,
            None => {
                log::warn!("ai-skills: skipping {} (unusable name)", path);
                continue;
            }
        };
        out.push(SkillFile {
            name,
            description: doc.description.trim().to_string(),
            source,
            path,
            scope,
        });
    }
}

fn is_skill_file(file_name: &str) -> bool {
    file_name
        .rsplit('.')
        .next()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(SKILL_EXT))
        && file_name.contains('.')
}

fn file_stem(file_name: &str) -> String {
    match file_name.rsplit_once('.') {
        Some((stem, _)) => stem.to_string(),
        None => file_name.to_string(),
    }
}

/// Local dirs join via `PathBuf` (Windows-correct); remote paths are always
/// `/`-separated (OSC 7 / SFTP convention — same as `MemoryScope::Dir`).
fn join_path(dir: &str, file_name: &str) -> String {
    if dir.starts_with('/') {
        format!("{}/{}", dir.trim_end_matches('/'), file_name)
    } else {
        std::path::Path::new(dir)
            .join(file_name)
            .to_string_lossy()
            .into_owned()
    }
}

/// Render the File-skills roster block: one bullet per skill with the name
/// the model addresses, its layer + path and the optional description.
/// Empty slice → empty string (no roster, and the runner strips the tool).
pub fn roster_block(files: &[SkillFile]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let mut s = String::from(
        "\n\nFile skills (markdown instruction files the user keeps on disk). To use one, \
         call `load_skill` with its name — do NOT read the file with read_file; the user \
         confirms every load, and the instructions arrive as the tool result. Commands \
         suggested inside a skill still go through `run_command` and ask for approval \
         separately:\n",
    );
    for file in files.iter().take(MAX_SKILL_FILES) {
        if s.len() > MAX_ROSTER_CHARS {
            break;
        }
        s.push_str(&format!("- name: {}\n", file.name));
        s.push_str(&format!(
            "  source: {} ({})\n",
            file.source.as_str(),
            file.path
        ));
        let description = one_line(&file.description);
        if !description.is_empty() {
            s.push_str(&format!("  description: {description}\n"));
        }
    }
    if files.len() > MAX_SKILL_FILES {
        s.push_str(&format!(
            "- … ({} more skill files not listed; ask the user)\n",
            files.len() - MAX_SKILL_FILES
        ));
    }
    // Selection policy (three-priority order): the user's current request
    // decides what kind of capability is needed, the memory section below
    // disambiguates/filters/parameterizes, and an explicit name wins over
    // any guessing. The memory section follows in the prompt tail, so
    // "below" is accurate in the assembled prompt.
    s.push_str(
        "\nChoosing: follow the user's current request first; use the memory section \
         below to disambiguate, filter and parameterize the choice. If the user \
         explicitly names a skill, load it immediately instead of guessing among \
         similar names.\n",
    );
    s
}

fn one_line(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > MAX_DESCRIPTION_CHARS {
        let truncated: String = collapsed.chars().take(MAX_DESCRIPTION_CHARS).collect();
        format!("{truncated} …")
    } else {
        collapsed
    }
}

/// Unicode case-insensitive equality — the ONE folding every skill-name
/// comparison uses ([`resolve_skill_file`], [`slash_matches`]' exact pick,
/// and [`slash_dispatch_split`], matching the popup filter's
/// `to_lowercase` `contains`). Full Unicode folding is what keeps an
/// accented name ("Ähm") behaving identically in the popup and at
/// dispatch; folding the popup one way and the dispatch another let the
/// popup offer a match the dispatch silently dropped.
fn ci_eq(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Resolve a skill file by name: exact match, then a single
/// case-insensitive match. Ambiguous or unknown names list candidates
/// (same shape as [`crate::config::resolve_snippet_command`]).
pub fn resolve_skill_file<'a>(files: &'a [SkillFile], name: &str) -> Result<&'a SkillFile, String> {
    let wanted = name.trim();
    if let Some(file) = files.iter().find(|f| f.name == wanted) {
        return Ok(file);
    }
    let matches: Vec<&SkillFile> = files.iter().filter(|f| ci_eq(&f.name, wanted)).collect();
    match matches.as_slice() {
        [one] => Ok(one),
        [] => Err(format!(
            "unknown skill \"{wanted}\"; available skills: {}",
            list_names(&files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>())
        )),
        many => Err(format!(
            "ambiguous skill name \"{wanted}\"; candidates: {}",
            list_names(&many.iter().map(|f| f.name.as_str()).collect::<Vec<_>>())
        )),
    }
}

fn list_names(names: &[&str]) -> String {
    const MAX_NAMES: usize = 8;
    let mut out = names
        .iter()
        .take(MAX_NAMES)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > MAX_NAMES {
        out.push_str(&format!(" … ({} more)", names.len() - MAX_NAMES));
    }
    out
}

// ── slash dispatch (`/name args` in the composer) ───────────────────
//
// The composer's popup and the runner's client-side expansion share these
// parsers so both sides split a draft identically. The invocation is
// user-typed and explicit, so the expansion needs no approval dialog — the
// commands the skill suggests still go through `run_command` and its own
// approval, exactly like a model-initiated `load_skill` would.

/// Byte length of a leading slash on a draft: the ASCII `/` (1) or the
/// full-width solidus `／` (3, U+FF0F — what CJK IMEs emit in punctuation
/// mode). `None` = the draft does not start with either. Every slash-prefix
/// decision (token, dispatch split, the runner's dispatch gate, the
/// composer's library gate) funnels through this one helper so the two
/// spellings can never drift apart again.
pub fn slash_prefix_len(text: &str) -> Option<usize> {
    if text.starts_with('/') {
        Some(1)
    } else if text.starts_with('／') {
        Some('／'.len_utf8())
    } else {
        None
    }
}

/// The leading slash token of a draft, if any: `Some(token)` when `text`
/// starts with a slash (ASCII `/` or full-width `／` — see
/// [`slash_prefix_len`]) followed by at least one non-whitespace char. The
/// token includes the slash and stops at the first whitespace
/// (`"/deploy prod"` → `Some("/deploy")`, `"/"` → `Some("/")`,
/// `"hello /dep"` → `None`).
pub fn slash_token(text: &str) -> Option<&str> {
    let prefix = slash_prefix_len(text)?;
    let rest = &text[prefix..];
    let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
    // `"/"` alone (or `"/ "` — nothing typed yet) is not a token.
    if end == 0 {
        return None;
    }
    Some(&text[..prefix + end])
}

/// The candidate rows for the composer's popup: name ci-substring matches
/// in scan order plus the single ci-exact match, if there is exactly one.
/// `total` is the pre-cap row count (the popup's "… N more" footer).
pub struct SlashMatches<'a> {
    pub rows: Vec<&'a SkillFile>,
    pub total: usize,
    pub exact: Option<&'a SkillFile>,
}

/// Filter a `/filter` token against a scanned library. An empty filter
/// lists everything (capped).
pub fn slash_matches<'a>(files: &'a [SkillFile], filter: &str, cap: usize) -> SlashMatches<'a> {
    let wanted = filter.to_lowercase();
    let matched: Vec<&SkillFile> = files
        .iter()
        .filter(|f| f.name.to_lowercase().contains(&wanted))
        .collect();
    let exact = if matched.iter().filter(|f| ci_eq(&f.name, filter)).count() == 1 {
        matched.iter().find(|f| ci_eq(&f.name, filter)).copied()
    } else {
        None
    };
    let total = matched.len();
    let rows = matched.into_iter().take(cap).collect();
    SlashMatches { rows, total, exact }
}

/// Split a draft into the skill it invokes and the argument text that
/// follows the invocation, if the draft is a `/name…` dispatch (ASCII `/`
/// or full-width `／`). The name match is the longest skill name that is a
/// case-insensitive ([`ci_eq`]) prefix of the text after the slash and
/// ends at whitespace or end-of-text — so a name that itself contains
/// spaces (`deploy prod`) still resolves when the user completed it from
/// the popup. Ambiguity is decided *after* the whole scan: a strictly
/// longer match clears an earlier same-length collision, but two
/// same-length collisions with nothing longer (two names differing only by
/// case, a duplicate) resolve to nothing, mirroring
/// [`resolve_skill_file`]. Deciding early instead would let a collision
/// pair mask a longer unique name sorted after it.
pub fn slash_dispatch_split<'a, 't>(
    files: &'a [SkillFile],
    text: &'t str,
) -> Option<(&'a SkillFile, &'t str)> {
    let prefix = slash_prefix_len(text)?;
    let rest = &text[prefix..];
    // Longest name (in bytes — names are compared case-insensitively, and
    // a multi-byte char never equals an ASCII byte) wins.
    let mut best: Option<(&SkillFile, usize)> = None;
    let mut ambiguous = false;
    for file in files {
        let len = file.name.len();
        if len == 0 || !rest.is_char_boundary(len) {
            continue;
        }
        let (head, tail) = rest.split_at(len);
        let boundary = tail.is_empty() || tail.starts_with(|c: char| c.is_whitespace());
        if boundary && ci_eq(head, &file.name) {
            match best.map(|(_, best_len)| best_len) {
                Some(best_len) if len > best_len => {
                    // Strictly longer: this is unambiguously the better
                    // match, and it retroactively settles any earlier
                    // same-length collision.
                    best = Some((file, len));
                    ambiguous = false;
                }
                Some(best_len) if len == best_len => {
                    // Same-length ci collision (e.g. "Lint" vs "lint"):
                    // remember it, but keep scanning — a strictly longer
                    // match further down the list still wins.
                    ambiguous = true;
                }
                None => best = Some((file, len)),
                _ => {}
            }
        }
    }
    if ambiguous {
        return None;
    }
    let (file, len) = best?;
    Some((file, &rest[len..]))
}

/// The save_memory write-back nudge an approved `load_skill` result and an
/// expanded slash dispatch both append. One copy of the wording: the two
/// invocation paths must not drift. Callers gate it on the skill file
/// actually being able to write memory — the nudge names a tool that must
/// be advertised this run.
pub fn memory_nudge(skill_name: &str) -> String {
    format!(
        " When the workflow finishes, use save_memory (it asks for approval \
         like every other write) to record what is worth reusing — root \
         causes, fixes, gotchas, any steps \"{}\" got wrong — and mention \
         the skill name so future runs surface it; matching memories appear \
         automatically in later prompts.",
        skill_name
    )
}

/// The prompt that replaces a leading `/name args` dispatch on the wire:
/// the typed line verbatim first (it is what the user said and what the
/// skill-stats trigger records), then a bracketed note telling the model
/// the skill was explicitly user-invoked so its instructions arrive
/// expanded instead of through `load_skill`, then the body. `memory_on`
/// appends the same save_memory nudge an approved `load_skill` result
/// carries (only meaningful when memory tools are advertised this run).
pub fn expand_slash_prompt(file: &SkillFile, typed: &str, body: &str, memory_on: bool) -> String {
    let guidance = if memory_on {
        memory_nudge(&file.name)
    } else {
        String::new()
    };
    format!(
        "{typed}\n\
         [Portal: the user explicitly invoked the file skill \"{}\" ({} layer, {}) \
         with the slash command above, so its instructions are expanded here instead of \
         arriving through load_skill — a skill the user picked themselves needs no \
         approval dialog. The text below is guidance only — nothing has been executed; \
         every command it suggests still goes through run_command and needs the user's \
         approval.{}]\n\n{}",
        file.name,
        file.source.as_str(),
        file.path,
        guidance,
        body
    )
}

/// The body preview shown in the approval dialog: first
/// [`APPROVAL_PREVIEW_CHARS`] chars plus a truncation note.
pub fn approval_preview(body: &str) -> String {
    if body.chars().count() <= APPROVAL_PREVIEW_CHARS {
        return body.to_string();
    }
    let head: String = body.chars().take(APPROVAL_PREVIEW_CHARS).collect();
    format!("{head}\n\n[… preview truncated — the full text loads on approval …]")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// In-memory store standing in for the remote side in scan tests.
    struct FakeStore {
        files: std::collections::BTreeMap<String, String>,
    }
    impl FakeStore {
        fn new(files: &[(&str, &str)]) -> Self {
            Self {
                files: files
                    .iter()
                    .map(|(p, c)| (p.to_string(), c.to_string()))
                    .collect(),
            }
        }
    }
    impl FileStore for FakeStore {
        fn list(&self, path: &str) -> Result<Vec<crate::agent::store::ListingEntry>, String> {
            let mut names: Vec<String> = self
                .files
                .keys()
                .filter(|p| {
                    let parent = p.rsplit_once('/').map(|(a, _)| a).unwrap_or("");
                    parent == path.trim_end_matches('/')
                })
                .cloned()
                .collect();
            if names.is_empty() {
                return Err(format!("not a directory: {path}"));
            }
            names.sort();
            Ok(names
                .into_iter()
                .map(|full| crate::agent::store::ListingEntry {
                    // Stores list BARE names within the dir, not full paths.
                    name: full
                        .rsplit_once('/')
                        .map(|(_, b)| b)
                        .unwrap_or(&full)
                        .to_string(),
                    is_dir: false,
                    size: None,
                })
                .collect())
        }
        fn read(&self, path: &str) -> Result<String, String> {
            self.files
                .get(path)
                .cloned()
                .ok_or_else(|| format!("cannot read {path}"))
        }
        fn write(&self, _path: &str, _content: &str) -> Result<(), String> {
            Ok(())
        }
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "portal_skill_files_{}_{}",
            std::process::id(),
            label
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_file(dir: &Path, name: &str, content: &str) {
        std::fs::write(dir.join(name), content).unwrap();
    }

    // ── parse_skill_doc ─────────────────────────────────────────────

    #[test]
    fn frontmatter_name_description_and_body_parse() {
        let doc = parse_skill_doc(
            "deploy",
            "---\nname: deploy\ndescription: Ships the app\n---\nStep one.\nStep two.\n",
        );
        assert_eq!(doc.name.as_deref(), Some("deploy"));
        assert_eq!(doc.description, "Ships the app");
        assert_eq!(doc.body, "Step one.\nStep two.\n");
    }

    #[test]
    fn no_frontmatter_uses_stem_and_whole_body() {
        let doc = parse_skill_doc("deploy", "# Deploy\nRun the script.\n");
        assert_eq!(doc.name, None);
        assert_eq!(doc.description, "");
        assert_eq!(doc.body, "# Deploy\nRun the script.\n");
    }

    #[test]
    fn unknown_frontmatter_keys_are_ignored() {
        let doc = parse_skill_doc(
            "x",
            "---\nname: x\nauthor: someone\nversion: 2\n---\nbody here\n",
        );
        assert_eq!(doc.name.as_deref(), Some("x"));
        assert_eq!(doc.body, "body here\n");
    }

    #[test]
    fn missing_or_invalid_name_falls_back_to_stem() {
        // Name present but invalid (control char) → None → stem fallback
        // happens in the scan; here we assert the parse result.
        let doc = parse_skill_doc("s", "---\nname: bad\tname\n---\nbody\n");
        assert_eq!(doc.name, None);
        let doc = parse_skill_doc("s", "---\ndescription: only\n---\nbody\n");
        assert_eq!(doc.name, None);
    }

    #[test]
    fn quoted_values_are_unwrapped() {
        let doc = parse_skill_doc(
            "q",
            "---\nname: \"quoted\"\ndescription: 'single'\n---\nbody\n",
        );
        assert_eq!(doc.name.as_deref(), Some("quoted"));
        assert_eq!(doc.description, "single");
    }

    #[test]
    fn unterminated_frontmatter_yields_empty_body() {
        let doc = parse_skill_doc("u", "---\nname: u\ndescription: no close\n");
        assert_eq!(doc.name.as_deref(), Some("u"));
        assert_eq!(doc.body, "");
    }

    #[test]
    fn name_gate_rejects_empty_control_chars_and_overlong() {
        assert_eq!(sanitize_skill_name("   "), None);
        assert_eq!(sanitize_skill_name("bad\u{7}name"), None);
        assert_eq!(sanitize_skill_name(&"x".repeat(65)), None);
        assert_eq!(
            sanitize_skill_name(&"x".repeat(64)).map(|s| s.len()),
            Some(64)
        );
        // CJK is fine — names are match keys, never executed.
        assert_eq!(sanitize_skill_name("部署"), Some("部署".to_string()));
    }

    // ── scan_dirs ───────────────────────────────────────────────────

    #[test]
    fn scan_merges_layers_with_project_shadowing() {
        let global = temp_dir("global");
        write_file(
            &global,
            "deploy.md",
            "---\nname: deploy\ndescription: global\n---\nglobal body\n",
        );
        write_file(
            &global,
            "lint.md",
            "---\nname: lint\ndescription: lint it\n---\nlint body\n",
        );
        let project = temp_dir("project");
        write_file(
            &project,
            "deploy.md",
            "---\nname: deploy\ndescription: project wins\n---\nproject body\n",
        );
        let dirs = SkillDirs::for_test(
            global.to_str().unwrap(),
            Some(project.to_str().unwrap()),
            Scope::Local,
        );
        let files = scan_dirs(&dirs, &crate::agent::store::LocalStore, None);
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["deploy", "lint"]);
        let deploy = files.iter().find(|f| f.name == "deploy").unwrap();
        assert_eq!(deploy.source, SkillSource::Project);
        assert_eq!(deploy.description, "project wins");
    }

    #[test]
    fn scan_skips_broken_files_and_non_markdown() {
        let global = temp_dir("broken");
        write_file(&global, "bad.md", "---\nname: bad\nno closing marker\n");
        write_file(&global, "notes.txt", "not a skill\n");
        write_file(&global, "ok.md", "---\nname: ok\n---\nreal body\n");
        let dirs = SkillDirs::for_test(global.to_str().unwrap(), None, Scope::Local);
        let files = scan_dirs(&dirs, &crate::agent::store::LocalStore, None);
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["ok"]);
    }

    #[test]
    fn scan_handles_missing_dirs_and_caps_at_max() {
        let dirs = SkillDirs::for_test("/nonexistent/portal-skills", None, Scope::Local);
        let files = scan_dirs(&dirs, &crate::agent::store::LocalStore, None);
        assert!(files.is_empty());

        let global = temp_dir("cap");
        for i in 0..(MAX_SKILL_FILES + 5) {
            write_file(
                &global,
                &format!("s{i:03}.md"),
                &format!("---\nname: s{i:03}\n---\nbody {i}\n"),
            );
        }
        let dirs = SkillDirs::for_test(global.to_str().unwrap(), None, Scope::Local);
        let files = scan_dirs(&dirs, &crate::agent::store::LocalStore, None);
        assert_eq!(files.len(), MAX_SKILL_FILES);
    }

    #[test]
    fn scan_remote_layer_uses_the_remote_store_only_when_present() {
        let remote_files = "/srv/proj/.portal/skills/remote-skill.md";
        let remote = FakeStore::new(&[(
            remote_files,
            "---\nname: remote-skill\ndescription: on the host\n---\nremote body\n",
        )]);
        let mut dirs = SkillDirs::for_test(
            "/nonexistent",
            Some("/srv/proj/.portal/skills"),
            Scope::Remote,
        );
        // No remote store → project layer skipped.
        let files = scan_dirs(&dirs, &crate::agent::store::LocalStore, None);
        assert!(files.is_empty());
        // Remote store present → scanned with Remote scope.
        dirs.project_scope = Scope::Remote;
        let files = scan_dirs(&dirs, &crate::agent::store::LocalStore, Some(&remote));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].scope, Scope::Remote);
        assert_eq!(files[0].source, SkillSource::Project);
        assert_eq!(files[0].path, remote_files);
    }

    #[test]
    fn for_session_local_and_remote_variants() {
        let dirs = SkillDirs::for_session(Scope::Local, "/home/u/proj", false);
        assert!(dirs.project_dir.is_some());
        assert!(dirs.project_dir.unwrap().ends_with("skills"));
        let dirs = SkillDirs::for_session(Scope::Remote, "/srv/proj/", true);
        assert_eq!(
            dirs.project_dir.as_deref(),
            Some("/srv/proj/.portal/skills")
        );
        // Not-ready remote → no project layer.
        let dirs = SkillDirs::for_session(Scope::Remote, "/srv/proj", false);
        assert_eq!(dirs.project_dir, None);
        // Unknown cwd → no project layer, global stays.
        let dirs = SkillDirs::for_session(Scope::Local, "  ", true);
        assert_eq!(dirs.project_dir, None);
        assert!(!dirs.global_dir.is_empty());
    }

    #[test]
    fn local_paths_join_via_pathbuf_remote_via_forward_slashes() {
        // Remote paths always use '/', local Windows-style dirs go through
        // PathBuf. We can only assert the remote shape portably.
        assert_eq!(join_path("/srv/proj", "a.md"), "/srv/proj/a.md");
        assert_eq!(join_path("/srv/proj/", "a.md"), "/srv/proj/a.md");
    }

    // ── roster_block ────────────────────────────────────────────────

    fn skill(name: &str, description: &str, source: SkillSource, path: &str) -> SkillFile {
        SkillFile {
            name: name.to_string(),
            description: description.to_string(),
            source,
            path: path.to_string(),
            scope: Scope::Local,
        }
    }

    #[test]
    fn roster_lists_name_source_and_description() {
        let files = vec![
            skill(
                "deploy",
                "Ships the app",
                SkillSource::Project,
                "/p/.portal/skills/deploy.md",
            ),
            skill("lint", "", SkillSource::Global, "/g/skills/lint.md"),
        ];
        let block = roster_block(&files);
        assert!(block.contains("load_skill"));
        assert!(block.contains("- name: deploy"));
        assert!(block.contains("source: project (/p/.portal/skills/deploy.md)"));
        assert!(block.contains("description: Ships the app"));
        assert!(block.contains("- name: lint"));
        assert!(block.contains("source: global (/g/skills/lint.md)"));
        // Selection policy rides at the tail of every roster.
        assert!(block.contains("explicitly names a skill"));
        // Empty description → no description line for lint (it belongs to
        // deploy's block).
        let lint_part = block.split("- name: lint").nth(1).unwrap();
        assert!(!lint_part.contains("description:"));
    }

    #[test]
    fn roster_empty_when_no_files() {
        assert_eq!(roster_block(&[]), "");
    }

    #[test]
    fn roster_caps_count_and_char_budget() {
        let files: Vec<SkillFile> = (0..MAX_SKILL_FILES + 5)
            .map(|i| skill(&format!("s{i:03}"), "d", SkillSource::Global, "/p"))
            .collect();
        let block = roster_block(&files);
        assert!(block.contains("more skill files not listed"));
        assert!(block.len() < MAX_ROSTER_CHARS + 600);

        let long: Vec<SkillFile> = (0..MAX_SKILL_FILES)
            .map(|i| {
                skill(
                    &format!("s{i:03}"),
                    &"x".repeat(2000),
                    SkillSource::Global,
                    "/p",
                )
            })
            .collect();
        assert!(roster_block(&long).len() < MAX_ROSTER_CHARS + 2000);
    }

    #[test]
    fn roster_descriptions_are_capped_and_single_line() {
        let files = vec![skill(
            "multi",
            "line one\nline two\ttabbed",
            SkillSource::Global,
            "/p",
        )];
        let block = roster_block(&files);
        assert!(block.contains("description: line one line two tabbed"));
        let files = vec![skill("cap", &"y".repeat(500), SkillSource::Global, "/p")];
        let block = roster_block(&files);
        assert!(block.contains(&format!("{} …", "y".repeat(MAX_DESCRIPTION_CHARS))));
        assert!(!block.contains(&"y".repeat(300)));
    }

    // ── resolve_skill_file ──────────────────────────────────────────

    #[test]
    fn resolve_exact_then_single_case_insensitive_match() {
        let files = vec![skill("deploy", "", SkillSource::Global, "/p")];
        assert_eq!(resolve_skill_file(&files, "deploy").unwrap().name, "deploy");
        assert_eq!(
            resolve_skill_file(&files, "  deploy  ").unwrap().name,
            "deploy"
        );
        let files = vec![skill("Deploy", "", SkillSource::Global, "/p")];
        assert_eq!(resolve_skill_file(&files, "deploy").unwrap().name, "Deploy");
    }

    #[test]
    fn resolve_unknown_and_ambiguous_list_candidates() {
        // Ambiguity only triggers on the case-insensitive path (like
        // resolve_snippet_command): two names differing only by case.
        let files = vec![
            skill("Lint", "", SkillSource::Global, "/p"),
            skill("lint", "", SkillSource::Global, "/p"),
        ];
        let err = resolve_skill_file(&files, "LINT").unwrap_err();
        assert!(err.contains("ambiguous") && err.contains("Lint") && err.contains("lint"));
        let err = resolve_skill_file(&files, "nope").unwrap_err();
        assert!(err.contains("unknown skill") && err.contains("Lint"));
    }

    // ── approval_preview ────────────────────────────────────────────

    #[test]
    fn approval_preview_caps_with_a_truncation_note() {
        let short = "short body";
        assert_eq!(approval_preview(short), short);
        let long = "x".repeat(APPROVAL_PREVIEW_CHARS + 100);
        let preview = approval_preview(&long);
        assert!(preview.contains("preview truncated"));
        assert!(preview.chars().count() < APPROVAL_PREVIEW_CHARS + 100);
        // Char-boundary safe on multi-byte input.
        let unicode = "部署".repeat(APPROVAL_PREVIEW_CHARS / 2 + 10);
        assert!(approval_preview(&unicode).contains("preview truncated"));
    }

    // ── slash dispatch ──────────────────────────────────────────────

    #[test]
    fn slash_token_takes_leading_slash_run_and_stops_at_whitespace() {
        assert_eq!(slash_token("/deploy prod"), Some("/deploy"));
        assert_eq!(slash_token("/deploy"), Some("/deploy"));
        assert_eq!(slash_token("/"), None);
        assert_eq!(slash_token("/ deploy"), None);
        assert_eq!(slash_token("hello /dep"), None);
        assert_eq!(slash_token(""), None);
        // CJK token: stops at whitespace, bytes stay intact.
        assert_eq!(slash_token("/部署 上线"), Some("/部署"));
    }

    #[test]
    fn slash_matches_filters_ci_substring_in_scan_order() {
        let files = vec![
            skill("Deploy", "", SkillSource::Global, "/p1"),
            skill("lint", "", SkillSource::Global, "/p2"),
            skill("deploy prod", "", SkillSource::Global, "/p3"),
        ];
        let m = slash_matches(&files, "DEP", 8);
        assert_eq!(m.total, 2);
        assert_eq!(
            m.rows.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            ["/p1", "/p3"],
            "scan order, ci-substring on the name"
        );
        assert!(m.exact.is_none(), "DEP is not an exact name");
    }

    #[test]
    fn slash_matches_empty_filter_lists_all_and_cap_applies() {
        let files: Vec<SkillFile> = (0..5)
            .map(|i| skill(&format!("s{i}"), "", SkillSource::Global, "/p"))
            .collect();
        let m = slash_matches(&files, "", 8);
        assert_eq!(m.total, 5);
        assert_eq!(m.rows.len(), 5);
        let capped = slash_matches(&files, "", 3);
        assert_eq!(capped.total, 5);
        assert_eq!(capped.rows.len(), 3);
    }

    #[test]
    fn slash_matches_reports_single_ci_exact_only() {
        let files = vec![
            skill("deploy", "", SkillSource::Global, "/p1"),
            skill("deploy prod", "", SkillSource::Global, "/p2"),
        ];
        // "/deploy" as a draft token: filter "deploy" exactly matches one.
        let m = slash_matches(&files, "deploy", 8);
        assert_eq!(m.exact.map(|f| f.path.as_str()), Some("/p1"));
        // Two filters matching the same name ci-wise (here only one
        // exists) or a prefix of several → no exact.
        let m = slash_matches(&files, "DEPLOY", 8);
        assert_eq!(m.exact.map(|f| f.path.as_str()), Some("/p1"));
        let m = slash_matches(&files, "dep", 8);
        assert!(m.exact.is_none());
    }

    #[test]
    fn slash_dispatch_split_prefers_the_longest_name_and_keeps_the_rest() {
        let files = vec![
            skill("deploy", "", SkillSource::Global, "/p1"),
            skill("deploy prod", "", SkillSource::Global, "/p2"),
        ];
        // Spaceless name with args (the spaced name cannot match here:
        // "/deploy x" is shorter than "deploy prod").
        let (f, rest) = slash_dispatch_split(&files, "/deploy x").unwrap();
        assert_eq!(f.path, "/p1");
        assert_eq!(rest, " x");
        // Spaced name completed from the popup wins over its prefix.
        let (f, rest) = slash_dispatch_split(&files, "/deploy prod run").unwrap();
        assert_eq!(f.path, "/p2");
        assert_eq!(rest, " run");
        let (f, rest) = slash_dispatch_split(&files, "/deploy prod").unwrap();
        assert_eq!(f.path, "/p2");
        assert_eq!(rest, "");
        // Non-dispatch drafts.
        assert!(slash_dispatch_split(&files, "deploy prod").is_none());
        assert!(slash_dispatch_split(&files, "/nope").is_none());
        // Same-length ci collision (deploy vs Deploy) resolves to nothing.
        let dup = vec![
            skill("Deploy", "", SkillSource::Global, "/p1"),
            skill("deploy", "", SkillSource::Global, "/p2"),
        ];
        assert!(slash_dispatch_split(&dup, "/deploy x").is_none());
    }

    #[test]
    fn slash_dispatch_collision_does_not_mask_a_longer_match() {
        // Scan order puts the collision pair ("Deploy"/"deploy") before the
        // longer "deploy x" (ci sort). The greedy split used to bail on the
        // collision and silently send "/deploy x run" as chat text.
        let files = vec![
            skill("Deploy", "", SkillSource::Global, "/p1"),
            skill("deploy", "", SkillSource::Global, "/p2"),
            skill("deploy x", "", SkillSource::Global, "/p3"),
        ];
        // The longer unique name clears the earlier collision.
        let (f, rest) = slash_dispatch_split(&files, "/deploy x run").unwrap();
        assert_eq!(f.path, "/p3");
        assert_eq!(rest, " run");
        let (f, rest) = slash_dispatch_split(&files, "/deploy x").unwrap();
        assert_eq!(f.path, "/p3");
        assert_eq!(rest, "");
        // Without the longer match the collision still resolves to nothing.
        assert!(slash_dispatch_split(&files, "/deploy run").is_none());
    }

    #[test]
    fn slash_name_folding_is_unicode_everywhere() {
        // The popup filter folds with full `to_lowercase`; dispatch, exact
        // pick, and resolve used ASCII-only folding — an accented name was
        // offered by the popup yet silently sent as chat on Enter.
        let files = vec![skill("Ähm", "", SkillSource::Global, "/p1")];
        let (f, rest) = slash_dispatch_split(&files, "/ähm deploy now").unwrap();
        assert_eq!(f.path, "/p1");
        assert_eq!(rest, " deploy now");
        assert_eq!(
            resolve_skill_file(&files, "ähm").map(|f| f.path.as_str()),
            Ok("/p1"),
        );
        let m = slash_matches(&files, "ähm", 8);
        assert_eq!(m.exact.map(|f| f.path.as_str()), Some("/p1"));
    }

    #[test]
    fn full_width_solidus_dispatches_like_ascii() {
        assert_eq!(slash_prefix_len("/deploy"), Some(1));
        assert_eq!(slash_prefix_len("／deploy"), Some('／'.len_utf8()));
        assert_eq!(slash_prefix_len("x/deploy"), None);
        assert_eq!(slash_prefix_len(""), None);
        // Dispatch, token, and the gates treat ／ exactly like /.
        let files = vec![skill("deploy", "", SkillSource::Global, "/p1")];
        let (f, rest) = slash_dispatch_split(&files, "／deploy run").unwrap();
        assert_eq!(f.path, "/p1");
        assert_eq!(rest, " run");
        assert_eq!(slash_token("／deploy prod"), Some("／deploy"));
        assert_eq!(slash_token("／部署 上线"), Some("／部署"));
        assert_eq!(slash_token("／"), None);
        assert_eq!(slash_token("／ deploy"), None);
        // Bare ASCII behaviour untouched.
        assert_eq!(slash_token("/deploy"), Some("/deploy"));
    }

    #[test]
    fn expand_slash_prompt_leads_with_the_typed_line_and_embeds_the_body() {
        let f = skill(
            "deploy",
            "",
            SkillSource::Project,
            "/p/.portal/skills/deploy.md",
        );
        let prompt = expand_slash_prompt(&f, "/deploy prod", "## Steps\nrun it", false);
        assert!(
            prompt.starts_with("/deploy prod\n"),
            "typed line verbatim first"
        );
        assert!(
            prompt.contains("## Steps\nrun it"),
            "body embedded verbatim"
        );
        // The expansion note rides between typed line and body.
        let body_pos = prompt.find("## Steps").unwrap();
        let note_pos = prompt.find("[Portal:").unwrap();
        assert!(note_pos >= "/deploy prod\n".len() && note_pos < body_pos);
    }

    #[test]
    fn expand_slash_prompt_names_layer_path_and_approval_rule() {
        let f = skill("deploy", "", SkillSource::Global, "/g/skills/deploy.md");
        let prompt = expand_slash_prompt(&f, "/deploy", "body", false);
        assert!(prompt.contains("file skill \"deploy\""));
        assert!(prompt.contains("global layer"));
        assert!(prompt.contains("/g/skills/deploy.md"));
        assert!(prompt.contains("instead of arriving through load_skill"));
        assert!(prompt.contains("guidance only — nothing has been executed"));
        assert!(prompt.contains("run_command"));
        assert!(!prompt.contains("save_memory"), "memory off → no nudge");
    }

    #[test]
    fn expand_slash_prompt_appends_the_memory_nudge_only_when_enabled() {
        let f = skill("deploy", "", SkillSource::Global, "/p");
        let with = expand_slash_prompt(&f, "/deploy", "body", true);
        assert!(with.contains("save_memory"));
        assert!(with.contains("\"deploy\" got wrong"));
        let without = expand_slash_prompt(&f, "/deploy", "body", false);
        assert!(!without.contains("save_memory"));
    }
}
