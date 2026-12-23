//! File transfer: the protocols, the queue, comparing folders, and everything
//! around them that does not draw anything.
//!
//! - [`types::RemoteFs`] is one connection to a server's files; [`sftp`] and
//!   [`ftp`] implement it, and [`connector`] opens it for a saved site.
//! - [`transfer`] is the queue. [`ops`] does work on whole folder trees.
//! - [`sync`] plans, [`edit`] watches files opened from a server, [`sites`]
//!   reads site lists of other programs, [`dataobj`] hands files to Explorer.

pub mod browser;
pub mod certs;
pub mod connector;
#[cfg(windows)]
pub mod dataobj;
pub mod edit;
pub mod encoding;
pub mod error;
pub mod ftp;
pub mod listing;
pub mod local;
pub mod log;
pub mod ops;
pub mod path;
pub mod sftp;
pub mod sites;
pub mod sync;
pub mod testftp;
pub mod time;
pub mod transfer;
pub mod types;

pub use error::{FsError, Kind, Result};
pub use types::{Caps, Entry, FileKind, RemoteFs};
