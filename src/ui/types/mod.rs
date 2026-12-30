//! # UI Type Definitions
//!
//! Re-export shim: the domain model now lives in the lib (`portal::model`);
//! these paths keep working while callers migrate.

pub use portal::model::{dialogs, ids, session, sftp_types};
pub use sftp_types::SftpPanel;
