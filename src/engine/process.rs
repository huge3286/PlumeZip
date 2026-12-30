use super::*;
use std::{
    fmt,
    io::{self, Read, Write},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

#[derive(Debug)]
pub(super) struct PasswordRequired;
impl fmt::Display for PasswordRequired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("需要密码，或输入的密码不正确")
    }
}
impl std::error::Error for PasswordRequired {}

/// Callers can request another password without parsing an error message.
pub fn needs_password(err: &anyhow::Error) -> bool {
    err.is::<PasswordRequired>()
}

fn read_diagnostics(mut stream: impl Read, engine: &Engine, caption: &str) -> io::Result<String> {
    let mut buf = [0; 4096];
    let mut trace = Vec::new();
    let mut value = 0;
    let mut last = -1;
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        trace.extend_from_slice(&buf[..n]);
        if trace.len() > 16384 {
            trace.drain(..trace.len() - 8192);
        }
        for &byte in &buf[..n] {
            if byte.is_ascii_digit() {
                value = (value * 10 + i32::from(byte - b'0')).min(101);
            } else {
                if byte == b'%' && value <= 100 && last != value {
                    engine.report(value.min(99), caption);
                    last = value;
                }
                value = 0;
            }
        }
    }
    Ok(String::from_utf8_lossy(&trace).into_owned())
}

impl Engine {
    pub(super) fn command(&self, operation: &str) -> Command {
        let mut cmd = Command::new(&self.exe);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        // Use UTF-8 for console I/O and listfiles, and treat names literally.
        cmd.args([
            operation,
            "-y",
            "-ba",
            "-bb0",
            "-bsp2",
            "-sccUTF-8",
            "-scsUTF-8",
            "-spd",
        ]);
        if let Some(parent) = self.exe.parent().filter(|p| !p.as_os_str().is_empty()) {
            cmd.current_dir(parent);
        }
        cmd
    }

    pub(super) fn archive_cmd(&self, op: &str, archive: &Path) -> Command {
        let mut cmd = self.command(op);
        let ext = archive
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if let Some(cp) = self.codepage.filter(|&n| n > 0)
            && matches!(ext.as_str(), "zip" | "zipx" | "cbz" | "jar" | "tar")
        {
            cmd.arg(format!("-mcp={cp}"));
        }
        cmd
    }

    pub(super) fn run(&self, cmd: &mut Command, caption: &str) -> Result<String> {
        self.run_with_output(cmd, caption, None)
    }

    pub(super) fn run_with_output(
        &self,
        cmd: &mut Command,
        caption: &str,
        output: Option<fs::File>,
    ) -> Result<String> {
        self.check_cancel()?;
        let password = self.password.as_deref().filter(|p| !p.is_empty());
        if let Some(p) = password {
            ensure!(
                !p.contains(['\r', '\n', '\0']) && p.len() <= 1024,
                "密码包含换行符或过长"
            );
        }
        self.report(-1, caption);
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(output.map_or_else(Stdio::piped, Stdio::from))
            .stderr(Stdio::piped())
            .spawn()
            .context("无法启动 7-Zip，请确认引擎文件可用")?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take().expect("piped stderr");
        let (status, out, err) = thread::scope(|scope| -> Result<_> {
            // Drain both streams concurrently so a long listing or messages
            // from an invalid archive cannot fill a pipe and stall the child.
            let reader = scope.spawn(move || -> io::Result<Vec<u8>> {
                let mut data = Vec::new();
                if let Some(stream) = stdout {
                    stream.take(256 * 1024 * 1024 + 1).read_to_end(&mut data)?;
                }
                Ok(data)
            });
            let diagnostics = scope.spawn(|| read_diagnostics(stderr, self, caption));
            if let Some(mut pipe) = child.stdin.take() {
                // -p on creation reads a new password, while opening an
                // encrypted archive prompts automatically. An update can
                // require the current password and the output password.
                if let Some(p) = password {
                    for _ in 0..2 {
                        if writeln!(pipe, "{p}").is_err() {
                            break;
                        }
                    }
                }
                // Close stdin even if the caller has no password.
            }
            let status = loop {
                if self.cancel.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!("操作已取消");
                }
                match child.try_wait() {
                    Ok(Some(status)) => break status,
                    Ok(None) => thread::sleep(Duration::from_millis(8)),
                    Err(err) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(err).context("无法获取压缩进度");
                    }
                }
            };
            Ok((
                status,
                reader
                    .join()
                    .map_err(|_| anyhow::anyhow!("读取文件列表失败"))??,
                diagnostics
                    .join()
                    .map_err(|_| anyhow::anyhow!("读取进度失败"))??,
            ))
        })?;
        self.check_cancel()?;
        ensure!(out.len() <= 256 * 1024 * 1024, "文件目录过大，无法安全加载");
        let text = String::from_utf8(out).context("无法读取文件名，请尝试更换编码")?;
        if !status.success() {
            let lower = err.to_ascii_lowercase();
            if lower.contains("wrong password")
                || lower.contains("password is incorrect")
                || (password.is_none() && text.contains("Enter password (will not be echoed)"))
            {
                return Err(PasswordRequired.into());
            }
            let message = if lower.contains("cannot open") || lower.contains("can not open") {
                "无法打开压缩包，请检查格式、分卷和文件完整性"
            } else if lower.contains("not enough") || lower.contains("no space") {
                "空间或内存不足"
            } else if lower.contains("crc failed") || lower.contains("data error") {
                "校验失败，压缩数据可能已损坏"
            } else if status.code() == Some(1) {
                "部分文件无法处理，操作已中止"
            } else {
                "处理失败，请检查文件、权限与剩余空间"
            };
            let detail = err
                .split(['\r', '\n'])
                .map(str::trim)
                .find(|s| {
                    !s.is_empty()
                        && s.chars().next().is_some_and(char::is_alphabetic)
                        && !s.contains('%')
                })
                .unwrap_or("")
                .chars()
                .take(220)
                .collect::<String>();
            bail!("{message}\n{detail}");
        }
        Ok(text)
    }
}
