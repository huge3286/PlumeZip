//! Synchronous 7-Zip backend. Run these operations on a worker thread.
//!
//! Archives are treated as untrusted input. All members are checked before
//! extraction. New files are staged beside the destination and only published
//! after 7-Zip succeeds. Existing archives are edited on a temporary copy.
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tempfile::TempDir;

#[path = "engine/list.rs"]
mod list;
#[path = "engine/pack.rs"]
mod pack;
#[path = "engine/paths.rs"]
mod paths;
#[path = "engine/process.rs"]
mod process;
use paths::{absolute, checked_folder, normal_path, publish};
pub use process::needs_password;

#[derive(Debug, Clone)]
pub struct Entry {
    pub path: String,
    pub dir: bool,
    pub size: u64,
    pub packed: Option<u64>,
    pub modified: String,
    pub encrypted: bool,
    pub method: String,
    pub crc: String,
}

#[derive(Clone)]
pub struct Engine {
    pub exe: PathBuf,
    pub password: Option<String>,
    pub codepage: Option<u32>,
    pub cancel: Arc<AtomicBool>,
    pub progress: Arc<dyn Fn(i32, String) + Send + Sync>,
}

impl Engine {
    pub fn new(exe: PathBuf) -> Self {
        Self {
            exe,
            password: None,
            codepage: None,
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(|_, _| {}),
        }
    }

    fn check_cancel(&self) -> Result<()> {
        ensure!(!self.cancel.load(Ordering::Relaxed), "操作已取消");
        Ok(())
    }

    fn report(&self, pct: i32, caption: &str) {
        (self.progress)(pct, caption.to_owned());
    }

    fn has_password(&self) -> bool {
        self.password.as_deref().is_some_and(|p| !p.is_empty())
    }
}

fn workspace(dir: &Path) -> Result<TempDir> {
    tempfile::Builder::new()
        .prefix(".plumezip-")
        .tempdir_in(dir)
        .context("无法创建暂存目录，请检查写入权限和剩余空间")
}

fn compound(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    [
        (".tar.gz", "gzip"),
        (".tgz", "gzip"),
        (".tar.xz", "xz"),
        (".txz", "xz"),
        (".tar.bz2", "bzip2"),
        (".tbz2", "bzip2"),
        (".tbz", "bzip2"),
        (".tar.zst", "zstd"),
        (".tzst", "zstd"),
    ]
    .into_iter()
    .find_map(|(suffix, kind)| name.ends_with(suffix).then_some(kind))
}
