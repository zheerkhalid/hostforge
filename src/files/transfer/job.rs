//! One file or folder to move. Jobs are saved to disk, so they hold no
//! passwords: only which site, and which paths.

use crate::files::types::Entry;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// What to do when the target already exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Rule {
    #[default]
    Ask,
    Overwrite,
    /// Only if the source is newer.
    IfNewer,
    IfSizeDiffers,
    /// Go on where an unfinished target ends.
    Resume,
    /// Keep both.
    Rename,
    Skip,
}

impl Rule {
    pub fn label(self) -> &'static str {
        match self {
            Rule::Ask => "Ask",
            Rule::Overwrite => "Overwrite",
            Rule::IfNewer => "Overwrite if newer",
            Rule::IfSizeDiffers => "Overwrite if the size differs",
            Rule::Resume => "Continue the file",
            Rule::Rename => "Keep both",
            Rule::Skip => "Skip",
        }
    }
}

/// Size and time of a file, to notice that it changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Stamp {
    pub size: u64,
    pub mtime: Option<i64>,
    /// How exactly the time is known, in seconds.
    #[serde(default)]
    pub step: u32,
}

impl Stamp {
    pub fn of(e: &Entry) -> Stamp {
        Stamp { size: e.size, mtime: e.mtime, step: e.mtime_step }
    }
    /// Whether this may still be the same version of the file. One listing
    /// shows seconds, another only minutes or days.
    pub fn same(&self, e: &Entry) -> bool {
        let step = self.step.max(e.mtime_step) as i64;
        let slack = if step <= 1 { 0 } else { step };
        self.size == e.size && match (self.mtime, e.mtime) {
            (Some(a), Some(b)) => (a - b).abs() <= slack,
            _ => true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub id: u64,
    pub site: String,
    pub up: bool,
    pub local: PathBuf,
    pub remote: String,
    pub folder: bool,
    /// 0 until known.
    pub size: u64,
    pub rule: Rule,
    /// Jobs started by one action; "do this for all" means these.
    pub batch: u64,
    /// The unfinished copy at the target belongs to this version of the source.
    pub part: Option<Stamp>,
    pub paused: bool,
    pub attempts: u32,
    pub error: Option<String>,
    /// The target as the user saw it (when a file was opened for editing, or in
    /// a preview). If it is still that, it is replaced without a question.
    pub expect: Option<Stamp>,
    /// Folder: only create it. File: create the folders above it if needed.
    pub alone: bool,
    /// Set for uploads of edited files (the editor wants to know the result).
    pub edit: Option<u64>,
    #[serde(skip)]
    pub not_before: Option<std::time::Instant>,
}

impl Job {
    pub fn name(&self) -> String {
        if self.up {
            self.local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        } else {
            crate::files::path::name_of(&self.remote).to_string()
        }
    }
    /// Two jobs must never write the same file at the same time.
    pub fn same_target(&self, o: &Job) -> bool {
        self.up == o.up && if self.up { self.site == o.site && self.remote == o.remote } else { self.local == o.local }
    }
}

/// A request from the window.
#[derive(Clone, Debug, Default)]
pub struct NewJob {
    pub up: bool,
    /// The file or folder itself on both sides (not the folder it goes into).
    pub local: PathBuf,
    pub remote: String,
    pub folder: bool,
    pub size: u64,
    pub rule: Rule,
    pub expect: Option<Stamp>,
    pub alone: bool,
    pub edit: Option<u64>,
}
