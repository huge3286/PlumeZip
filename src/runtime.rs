//! A fresh directory per process keeps command-line backends isolated.
//! PlumeZip never searches PATH for codecs or modifies an installed archiver.
use anyhow::{Context, Result};
use std::{fs, path::PathBuf};
use tempfile::{Builder, TempDir};

pub const LICENSE: &str = include_str!(concat!(env!("OUT_DIR"), "/License.txt"));
pub struct Runtime {
    _guard: TempDir,
    pub exe: PathBuf,
}
impl Runtime {
    pub fn prepare() -> Result<Self> {
        let guard = Builder::new()
            .prefix("PlumeZip-engine-")
            .tempdir()
            .context("无法创建临时目录")?;
        let exe = guard.path().join("7z.exe");
        fs::write(
            guard.path().join("7z.dll"),
            include_bytes!(concat!(env!("OUT_DIR"), "/7z.dll")),
        )?;
        fs::write(&exe, include_bytes!(concat!(env!("OUT_DIR"), "/7z.exe")))?;
        fs::write(guard.path().join("License.txt"), LICENSE)?;
        Ok(Self { _guard: guard, exe })
    }
}
