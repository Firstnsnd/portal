//! AI file-skill usage stats — the observability half of file skills: how
//! many times each skill was loaded and when it was last used. Backed by one
//! JSON file (`ai_skill_stats.json`, 0600) with the same corrupt-file
//! quarantine and atomic-write discipline as every other config store.
//!
//! Stats are keyed by the resolved skill NAME (trim + ASCII lowercase, the
//! same comparison `skill_files::resolve_skill_file` uses) — the project
//! layer shadows the global one, so one name is one effective skill per
//! turn, and a file moved between layers keeps its history. `last_path` is
//! display-only.
//!
//! Each record also carries attribution for the load that produced it: the
//! trigger (first line of the user query the run started from, clipped to
//! [`TRIGGER_MAX_CHARS`]) and the ids of the memory entries injected into
//! that turn's prompt (capped at [`MAX_RECORDED_MEMORY_IDS`]). Both fields
//! are additive serde defaults — files written before attribution load with
//! them empty. The trigger is stored locally only (the stats file is 0600).
//!
//! Design invariants (mirroring `memory.rs`):
//! - Stats are never auto-deleted except by the [`MAX_SKILL_STATS`] cap,
//!   which is enforced on `record` only — a hand-edited file with more
//!   entries loads intact.
//! - Recording is synchronous and cheap: it runs on the runner thread right
//!   after the user approved a load — off the send hot path — and the file
//!   is tiny. (Memory's off-thread touch-save precedent exists for the send
//!   path; this is not it.)
//! - Toolkit-free so both the runner thread and the UI can use it directly.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

/// Bump when the on-disk schema changes shape in a way older versions
/// cannot read. Additive serde defaults do NOT need a bump.
pub const SKILL_STATS_VERSION: u32 = 1;

/// Hard cap on tracked skills, enforced on `record` only — the oldest
/// entries (by last use) are dropped, never on load.
pub const MAX_SKILL_STATS: usize = 200;

/// A skill not loaded for this many days is flagged stale by the UIs.
pub const SKILL_STALE_DAYS: u64 = 30;

/// Attribution keeps at most this many characters of the triggering user
/// query (first line only) — a hint of intent, not a transcript.
pub const TRIGGER_MAX_CHARS: usize = 120;

/// Attribution keeps at most this many injected memory ids per load.
pub const MAX_RECORDED_MEMORY_IDS: usize = 10;

/// Shared handle used by the runner thread (records) and the UI (reads).
pub type SkillStatsHandle = Arc<Mutex<SkillStats>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillStat {
    /// Normalized skill name (the load key).
    pub name: String,
    /// How many times `load_skill` was approved for this skill.
    pub uses: u64,
    /// Unix seconds of the last approved load.
    pub last_used_at: u64,
    /// Path of the file the last load came from (display only).
    pub last_path: String,
    /// First line of the user query the last approved load was triggered by,
    /// clipped via [`clip_trigger`]. Empty = recorded before attribution.
    #[serde(default)]
    pub last_trigger: String,
    /// Ids of the memory entries injected into that turn's prompt, capped at
    /// [`MAX_RECORDED_MEMORY_IDS`]. An id that no longer resolves means the
    /// entry was deleted. Empty = recorded before attribution (or memory off).
    #[serde(default)]
    pub last_memory_ids: Vec<u64>,
}

/// On-disk envelope (versioned like `ai_memory.json`).
#[derive(Serialize, Deserialize)]
struct SkillStatsFile {
    version: u32,
    stats: Vec<SkillStat>,
}

#[derive(Debug)]
pub struct SkillStats {
    path: PathBuf,
    stats: Vec<SkillStat>,
}

/// Normalize a skill name into the stats key: trim + ASCII lowercase, the
/// same comparison `resolve_skill_file` falls back to.
pub fn normalize_key(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

/// A skill not loaded within [`SKILL_STALE_DAYS`] of `now` is stale.
/// Saturating, so a clock-skewed future timestamp reads as fresh.
pub fn is_stale(last_used_at: u64, now: u64) -> bool {
    now.saturating_sub(last_used_at) >= SKILL_STALE_DAYS * 86_400
}

/// The trigger snapshot for one load: the first non-empty line of the user
/// query, trimmed, clipped to [`TRIGGER_MAX_CHARS`] characters (CJK-safe —
/// `chars`, not bytes) with a trailing `…` when truncated.
pub fn clip_trigger(query: &str) -> String {
    let first_line = query.lines().map(str::trim).find(|l| !l.is_empty());
    let line = first_line.unwrap_or("");
    let count = line.chars().count();
    if count <= TRIGGER_MAX_CHARS {
        return line.to_string();
    }
    let clipped: String = line.chars().take(TRIGGER_MAX_CHARS).collect();
    format!("{clipped}…")
}

/// Lock the stats (poison-recovering, mirroring `memory::with_store`) and
/// run `f`.
pub fn with_stats<R>(handle: &SkillStatsHandle, f: impl FnOnce(&mut SkillStats) -> R) -> R {
    let mut guard = match handle.lock() {
        Ok(g) => g,
        Err(poisoned) => {
            log::warn!("ai-skill-stats: stats lock poisoned; recovering");
            poisoned.into_inner()
        }
    };
    f(&mut guard)
}

/// Record one approved load of `name` (from `path`) with its attribution —
/// the triggering query (`trigger`, clipped here via [`clip_trigger`]) and
/// the ids of the memory entries injected that turn (`memory_ids`, capped
/// here). Synchronous on purpose: this runs right after the approval modal
/// on the runner thread, not on the send path.
pub fn record_load(
    handle: &SkillStatsHandle,
    name: &str,
    path: &str,
    trigger: &str,
    memory_ids: &[u64],
) {
    let now = crate::agent::memory::unix_now();
    with_stats(handle, |stats| {
        stats.record(name, path, now, trigger, memory_ids);
        stats.save();
    });
}

impl SkillStats {
    /// A fresh in-memory store that would persist to `path`. Crate-internal
    /// constructor (tests, default envs); user code goes through [`load`].
    pub(crate) fn empty(path: &Path) -> SkillStats {
        SkillStats {
            path: path.to_path_buf(),
            stats: Vec::new(),
        }
    }

    /// Missing file → empty store. Corrupt file or unsupported version →
    /// rename to `.bad` (preserving the original for recovery) and start
    /// empty — never silently truncate, and never fail the app over it.
    pub fn load(path: &Path) -> SkillStats {
        let data = match std::fs::read_to_string(path) {
            Ok(d) => d,
            Err(_) => return SkillStats::empty(path),
        };
        let file: SkillStatsFile = match serde_json::from_str(&data) {
            Ok(f) => f,
            Err(e) => {
                log::error!(
                    "ai-skill-stats: corrupt file {} ({e}); renamed .bad — original preserved there",
                    path.display()
                );
                quarantine(path);
                return SkillStats::empty(path);
            }
        };
        if file.version != SKILL_STATS_VERSION {
            log::error!(
                "ai-skill-stats: version {} not supported (expected {}); {} renamed .bad",
                file.version,
                SKILL_STATS_VERSION,
                path.display()
            );
            quarantine(path);
            return SkillStats::empty(path);
        }
        SkillStats {
            path: path.to_path_buf(),
            stats: file.stats,
        }
    }

    /// Persist. Called under the caller's lock; write errors are logged by
    /// the private-file helper rather than propagated (the in-memory store
    /// stays authoritative for the session).
    pub fn save(&self) {
        let file = SkillStatsFile {
            version: SKILL_STATS_VERSION,
            stats: self.stats.clone(),
        };
        match serde_json::to_string_pretty(&file) {
            Ok(json) => {
                if let Some(parent) = self.path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                crate::config::write_private_file(&self.path, &json);
            }
            Err(e) => log::error!("ai-skill-stats: could not serialize stats: {e}"),
        }
    }

    pub fn stats(&self) -> &[SkillStat] {
        &self.stats
    }

    /// The stat for one skill, matched by the normalized key.
    pub fn lookup(&self, name: &str) -> Option<&SkillStat> {
        let key = normalize_key(name);
        self.stats.iter().find(|s| s.name == key)
    }

    /// Count one more use, refreshing the attribution (trigger + injected
    /// memory ids of the load that produced it). Enforces [`MAX_SKILL_STATS`]
    /// — over the cap the oldest (by last use, name as tiebreak) entries are
    /// dropped.
    pub fn record(&mut self, name: &str, path: &str, now: u64, trigger: &str, memory_ids: &[u64]) {
        let key = normalize_key(name);
        let trigger = clip_trigger(trigger);
        let memory_ids: Vec<u64> = memory_ids
            .iter()
            .take(MAX_RECORDED_MEMORY_IDS)
            .copied()
            .collect();
        if let Some(stat) = self.stats.iter_mut().find(|s| s.name == key) {
            stat.uses += 1;
            stat.last_used_at = now;
            stat.last_path = path.to_string();
            stat.last_trigger = trigger;
            stat.last_memory_ids = memory_ids;
        } else {
            self.stats.push(SkillStat {
                name: key,
                uses: 1,
                last_used_at: now,
                last_path: path.to_string(),
                last_trigger: trigger,
                last_memory_ids: memory_ids,
            });
        }
        if self.stats.len() > MAX_SKILL_STATS {
            self.stats.sort_by(|a, b| {
                a.last_used_at
                    .cmp(&b.last_used_at)
                    .then(a.name.cmp(&b.name))
            });
            let excess = self.stats.len() - MAX_SKILL_STATS;
            self.stats.drain(..excess);
        }
    }
}

fn quarantine(path: &Path) {
    if let Err(e) = std::fs::rename(path, path.with_extension("bad")) {
        log::error!(
            "ai-skill-stats: could not quarantine {}: {e}",
            path.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "portal_skill_stats_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::remove_file(dir.join(format!("{label}.json")));
        let _ = std::fs::remove_file(dir.join(format!("{label}.bad")));
        dir.join(format!("{label}.json"))
    }

    #[test]
    fn record_counts_up_and_updates_path_and_time() {
        let mut s = SkillStats::empty(&temp_path("counts"));
        s.record("deploy", "/g/skills/deploy.md", 100, "first", &[1]);
        s.record("deploy", "/p/.portal/skills/deploy.md", 200, "second", &[2]);
        let stat = s.lookup("deploy").unwrap();
        assert_eq!(stat.uses, 2);
        assert_eq!(stat.last_used_at, 200);
        assert_eq!(stat.last_path, "/p/.portal/skills/deploy.md");
        assert_eq!(stat.last_trigger, "second", "attribution follows last use");
        assert_eq!(stat.last_memory_ids, [2]);
        assert_eq!(s.stats().len(), 1, "same skill → one entry");
    }

    #[test]
    fn record_normalizes_the_key_case_and_trim() {
        let mut s = SkillStats::empty(&temp_path("norm"));
        s.record("  Deploy ", "/g/deploy.md", 100, "go", &[]);
        assert!(s.lookup("deploy").is_some());
        assert!(s.lookup("DEPLOY").is_some());
        assert!(s.lookup(" deploy ").is_some());
        assert!(s.lookup("other").is_none());
        // The stored key itself is normalized.
        assert_eq!(s.stats()[0].name, "deploy");
    }

    #[test]
    fn load_missing_is_empty() {
        let s = SkillStats::load(Path::new(
            "/tmp/portal_skill_stats_nonexistent_dir_xyz/stats.json",
        ));
        assert_eq!(s.stats().len(), 0);
    }

    #[test]
    fn load_corrupt_quarantines_to_bad() {
        let path = temp_path("corrupt");
        std::fs::write(&path, "{not json").unwrap();
        let s = SkillStats::load(&path);
        assert_eq!(s.stats().len(), 0);
        assert!(path.with_extension("bad").exists(), "original preserved");
        assert!(
            !path.exists(),
            "load path cleared the way for the next save"
        );
    }

    #[test]
    fn load_future_version_quarantines() {
        let path = temp_path("future");
        let future = format!(r#"{{"version":{},"stats":[]}}"#, SKILL_STATS_VERSION + 1);
        std::fs::write(&path, future).unwrap();
        let s = SkillStats::load(&path);
        assert_eq!(s.stats().len(), 0);
        assert!(path.with_extension("bad").exists());
    }

    #[test]
    fn record_trims_oldest_beyond_the_cap() {
        let mut s = SkillStats::empty(&temp_path("cap"));
        for i in 0..(MAX_SKILL_STATS + 5) {
            s.record(&format!("skill{i:03}"), "/p", 1000 + i as u64, "q", &[]);
        }
        assert_eq!(s.stats().len(), MAX_SKILL_STATS);
        // The five oldest (lowest last_used_at) were dropped.
        assert!(s.lookup("skill000").is_none());
        assert!(s.lookup("skill004").is_none());
        assert!(s.lookup("skill005").is_some());
        assert!(s
            .lookup(&format!("skill{:03}", MAX_SKILL_STATS + 4))
            .is_some());
    }

    #[test]
    fn is_stale_marks_thirty_days_and_beyond() {
        let day = 86_400u64;
        assert!(!is_stale(10 * day, 30 * day), "20 days → fresh");
        assert!(!is_stale(30 * day - 1, 30 * day), "1s under 30d → fresh");
        assert!(is_stale(0, 30 * day), "exactly 30d → stale");
        assert!(is_stale(0, 400 * day), "ancient → stale");
        assert!(!is_stale(50 * day, 30 * day), "future timestamp → fresh");
    }

    #[test]
    fn record_load_persists_and_reload_keeps_the_count() {
        let path = temp_path("persist");
        let handle: SkillStatsHandle = Arc::new(Mutex::new(SkillStats::empty(&path)));
        record_load(&handle, "deploy", "/g/deploy.md", "ship it", &[1, 2]);
        record_load(&handle, "deploy", "/g/deploy.md", "ship it again", &[3]);
        let reloaded = SkillStats::load(&path);
        let stat = reloaded.lookup("deploy").unwrap();
        assert_eq!(stat.uses, 2);
        assert_eq!(stat.last_trigger, "ship it again");
        assert_eq!(stat.last_memory_ids, [3]);
    }

    #[test]
    fn record_caps_memory_ids_at_ten_preserving_order() {
        let mut s = SkillStats::empty(&temp_path("idcap"));
        let ids: Vec<u64> = (1..=14).collect();
        s.record("deploy", "/g/deploy.md", 100, "q", &ids);
        let stat = s.lookup("deploy").unwrap();
        assert_eq!(stat.last_memory_ids.len(), MAX_RECORDED_MEMORY_IDS);
        assert_eq!(stat.last_memory_ids, (1..=10).collect::<Vec<u64>>());
    }

    #[test]
    fn clip_trigger_takes_first_nonempty_line_and_clips() {
        // First non-empty line wins; surrounding blank lines and padding go.
        assert_eq!(
            clip_trigger("deploy the app\nwith --flag"),
            "deploy the app"
        );
        assert_eq!(clip_trigger("\n\n  build the docs  "), "build the docs");
        // Over the cap → clipped, CJK-safe (chars, not bytes), ellipsis mark.
        let long = "x".repeat(300);
        let clipped = clip_trigger(&long);
        assert_eq!(clipped.chars().count(), TRIGGER_MAX_CHARS + 1);
        assert!(clipped.ends_with('…'));
        let cjk = "部".repeat(300);
        let clipped_cjk = clip_trigger(&cjk);
        assert_eq!(clipped_cjk.chars().count(), TRIGGER_MAX_CHARS + 1);
        assert!(clipped_cjk.ends_with('…'));
        // Whitespace-only and empty queries clip to empty.
        assert_eq!(clip_trigger("   \n\t\n"), "");
        assert_eq!(clip_trigger(""), "");
    }

    #[test]
    fn old_json_without_attribution_loads_and_round_trips() {
        let path = temp_path("legacy");
        let legacy = r#"{"version":1,"stats":[{"name":"deploy","uses":3,"last_used_at":10,"last_path":"/g/deploy.md"}]}"#;
        std::fs::write(&path, legacy).unwrap();
        let mut s = SkillStats::load(&path);
        let stat = s.lookup("deploy").unwrap();
        assert_eq!(stat.last_trigger, "", "pre-attribution file loads empty");
        assert!(stat.last_memory_ids.is_empty());
        // A new record fills the fields and the file round-trips them.
        s.record("deploy", "/p/deploy.md", 20, "ship it", &[7]);
        s.save();
        let reloaded = SkillStats::load(&path);
        let stat = reloaded.lookup("deploy").unwrap();
        assert_eq!(stat.uses, 4);
        assert_eq!(stat.last_trigger, "ship it");
        assert_eq!(stat.last_memory_ids, [7]);
    }
}
