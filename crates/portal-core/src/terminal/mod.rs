//! Terminal PTY abstraction layer

pub mod ai_capture;
pub mod cast;
mod color;
pub mod digest;
pub mod draw;
mod grid;
pub mod jobs;
pub mod metrics;
mod search_index;
mod session;
mod types;
pub mod url;
mod vte;

// ZMODEM bridge — cross-platform facade (types + routing); the rzsz engine
// lives in zmodem/unix.rs, Windows gets inert no-ops (zmodem/windows.rs).
pub mod zmodem;

#[cfg(unix)]
mod unix_pty;
#[cfg(windows)]
mod windows_pty;

// Re-export core types for external use
pub use color::DEFAULT_BG;
pub use grid::TerminalGrid;
pub(crate) use session::feed_chunk;
pub use session::RealPtySession;
pub use types::{CellAttrs, TerminalCell};
pub use vte::VteHandler;

// PTY abstraction types
use std::process::ExitStatus;

/// PTY size in rows and columns
#[derive(Debug, Clone, Copy)]
pub struct PtySize {
    pub rows: u16,
    pub cols: u16,
    pub xpixel: u16,
    pub ypixel: u16,
}

/// Platform default shell for new local terminals. Unix honors `$SHELL`
/// (falling back to /bin/zsh); Windows prefers PowerShell 7 (pwsh) when it
/// is on PATH and falls back to Windows PowerShell 5.1, which ships with
/// every Windows install.
pub fn default_shell_path() -> String {
    #[cfg(windows)]
    {
        default_shell_windows()
    }
    #[cfg(not(windows))]
    {
        default_shell_unix()
    }
}

/// Windows: pwsh (PowerShell 7) from PATH, else Windows PowerShell 5.1,
/// which ships with every Windows install.
#[cfg(windows)]
fn default_shell_windows() -> String {
    const FALLBACK: &str = "%SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe";
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    let fallback = FALLBACK.replace("%SystemRoot%", &system_root);
    let pwsh = "pwsh.exe";
    let on_path = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .any(|dir| dir.join(pwsh).is_file());
    if on_path {
        pwsh.to_string()
    } else {
        fallback
    }
}

/// Unix: the user's login shell, else zsh.
#[cfg(not(windows))]
fn default_shell_unix() -> String {
    std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_string())
}

impl PtySize {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            rows,
            cols,
            xpixel: 0,
            ypixel: 0,
        }
    }
}

/// PTY error types
///
/// The allow covers the bin build, where `Pty::write` is never dispatched
/// (sessions write through `write_all_pty` directly), so `WriteFailed` has no
/// reachable construction site there; the lib's integration tests do.
#[derive(Debug)]
#[allow(dead_code)]
pub enum Error {
    SpawnFailed(String),
    WriteFailed(String),
    ReadFailed(String),
    ResizeFailed(String),
    AlreadyClosed,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::SpawnFailed(s) => write!(f, "Failed to spawn PTY: {}", s),
            Error::WriteFailed(s) => write!(f, "Failed to write to PTY: {}", s),
            Error::ReadFailed(s) => write!(f, "Failed to read from PTY: {}", s),
            Error::ResizeFailed(s) => write!(f, "Failed to resize PTY: {}", s),
            Error::AlreadyClosed => write!(f, "PTY is already closed"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// PTY trait for platform-specific implementations
///
/// Transports are `Send`: the session hands each PTY to its background
/// reader thread (Windows carries raw handles and asserts `Send` itself,
/// mirroring ConPTY handle semantics).
#[allow(dead_code)]
pub trait Pty: Send {
    /// Spawn a new PTY with the given command and arguments
    fn spawn(command: &str, args: &[&str], size: PtySize) -> Result<Self>
    where
        Self: Sized;

    /// Spawn a new PTY with an explicit working directory for the child.
    /// `None` means the platform default ($HOME). Implementations that cannot
    /// honor `cwd` may ignore it.
    fn spawn_in(command: &str, args: &[&str], size: PtySize, cwd: Option<&str>) -> Result<Self>
    where
        Self: Sized,
    {
        let _ = cwd;
        Self::spawn(command, args, size)
    }

    /// Write data to the PTY
    fn write(&mut self, data: &[u8]) -> Result<()>;

    /// Try to read data from the PTY (non-blocking)
    fn try_read(&mut self) -> Result<Vec<u8>>;

    /// Resize the PTY
    fn resize(&mut self, size: PtySize) -> Result<()>;

    /// Check if the PTY is still alive
    fn is_alive(&self) -> bool;

    /// Try to wait for the child process to exit
    fn try_wait(&mut self) -> Result<Option<ExitStatus>>;

    /// Kill the child process
    fn kill(&mut self) -> Result<()>;

    /// Get the current shell process name (e.g., "bash", "zsh", "fish")
    /// Returns None if unable to determine the shell name
    fn get_shell_name(&self) -> Option<String> {
        None
    }

    /// Raw descriptor of the PTY master side, when the transport exposes one
    /// (unix). The session reader polls it for readability (zero-CPU idle)
    /// and dups it for a private write handle. Transports without one
    /// (Windows ConPTY) return `None`; their readers poll [`Pty::try_read`]
    /// on a short interval instead.
    fn poll_descriptor(&self) -> Option<i32> {
        None
    }

    /// OS process id of the spawned child shell, when known. Lets the
    /// session's background shell-name detection grab the pid under a brief
    /// lock and then run its process scan unlocked (unix `ps`/`pgrep`,
    /// Windows toolhelp snapshot), so the scan never stalls PTY writes.
    /// `None` where the transport has no such handle.
    fn child_pid(&self) -> Option<u32> {
        None
    }
}

/// Interactive shells that count as "the shell the user is actually in"
/// when one is exec'd on top of the PTY's login shell. One unioned table
/// for both platform scans (unix `ps`/`pgrep`, Windows toolhelp snapshot);
/// matched against the process image stem, case-insensitively. The Windows
/// entries double as correct unix detections (`pwsh`, `nu` run there too).
pub(crate) const NESTED_SHELLS: &[&str] = &[
    "bash",
    "zsh",
    "fish",
    "ksh",
    "csh",
    "tcsh",
    "dash", // unix login shells
    "pwsh",
    "powershell",
    "cmd",
    "wsl",
    "nu", // Windows (+ portable shells)
];

/// Pick the nested interactive shell the user exec'd on top of the PTY's
/// direct child: the newest direct child whose image stem is a known shell
/// and not just the direct child itself. Pure, so both platform detectors
/// share the policy and it tests without spawning anything. `None` = no
/// nested shell — callers keep the direct name.
pub(crate) fn pick_nested_shell(
    direct_name: Option<&str>,
    children: &[(u32, String)],
) -> Option<String> {
    // Windows image names carry ".exe" and arbitrary casing; unix comms are
    // already lowercase. Stem + fold both sides so one policy serves both.
    let direct = direct_name.map(|d| d.to_ascii_lowercase());
    children
        .iter()
        .filter_map(|(pid, name)| {
            let stem = std::path::Path::new(name)
                .file_stem()?
                .to_string_lossy()
                .to_ascii_lowercase();
            NESTED_SHELLS
                .contains(&stem.as_str())
                .then_some((*pid, stem))
        })
        .filter(|(_, stem)| Some(stem.as_str()) != direct.as_deref())
        .max_by_key(|(pid, _)| *pid)
        .map(|(_, name)| name)
}

// Export platform-specific PTY implementation
/// Signal-time cleanup: SIGKILL exactly the PTY children we spawned.
#[cfg(unix)]
pub use unix_pty::kill_registered_children;
#[cfg(unix)]
pub use unix_pty::UnixPty;

#[cfg(windows)]
pub use windows_pty::WindowsPty;

#[cfg(test)]
mod tests {
    include!("tests.rs");
}
