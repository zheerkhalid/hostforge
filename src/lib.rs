//! HostForge: an SSH client and host manager for Windows.

// Style lints that would make the code harder to read here.
#![allow(clippy::type_complexity, clippy::too_many_arguments, clippy::field_reassign_with_default, clippy::chunks_exact_to_as_chunks)]

pub mod backup;
pub mod clip;
pub mod crypto;
pub mod dpapi;
pub mod files;
pub mod history;
pub mod import;
pub mod keys;
pub mod known_hosts;
pub mod model;
pub mod paths;
pub mod selftest;
pub mod sftp;
pub mod shot;
pub mod single;
pub mod socks;
pub mod ssh;
pub mod term;
pub mod testserver;
pub mod ui;
pub mod vault;
