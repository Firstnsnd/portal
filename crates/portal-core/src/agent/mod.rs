//! # AI agent (phase 1: direct file read/write)
//!
//! The agent loop lets the assistant act on files — list, read, create and
//! edit — on both the local machine and the connected remote host, via
//! native tool calling on both LLM backends. Every write requires a diff
//! preview approval unless the session-scoped auto-apply switch is on.
//!
//! Layout: [`types`] (transcript/approval state), [`tools`] (schemas +
//! parsing + planning), [`store`] (FileStore: local fs / remote SFTP),
//! [`diff`] (zero-dep line diff), [`memory`] (cross-conversation knowledge
//! with a secret gate), [`skills`] (user snippets as agent tools),
//! [`skill_files`] (markdown skill files on disk) and [`runner`] (the loop
//! runner).

pub mod diff;
pub mod memory;
pub mod runner;
pub mod session;
pub mod skill_files;
pub mod skill_stats;
pub mod skills;
pub mod store;
pub mod tools;
pub mod types;
