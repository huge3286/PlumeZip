use super::*;
use list::select;
use paths::{existing, persist_file};
use std::{collections::HashSet, process::Command};

fn inputs(sources: &[PathBuf], dest: &Path) -> Result<Vec<PathBuf>> {
    ensure!(!sources.is_empty(), "请先选择需要压缩的文件或文件夹");
    let mut names = HashSet::new();
    let dest = fs::canonicalize(dest.parent().context("目标位置无效")?)?
        .join(dest.file_name().context("请输入文件名")?);
    let mut result = Vec::new();
    for source in sources {
        let path = absolute(source)?;
        let name = normal_path(
            path.file_name()
                .and_then(|s| s.to_str())
                .context("请选择具体文件或文件夹")?,
        )?;
        ensure!(
            names.insert(name.to_lowercase()),
            "存在同名的输入项，请先重命名：{name}"
        );
        let real =
            fs::canonicalize(&path).with_context(|| format!("无法读取 {}", path.display()))?;
        ensure!(
            !dest.starts_with(&real),
            "压缩包不能存放在待压缩的文件夹内，也不能压缩自身"
        );
        result.push(path);
    }
    Ok(result)
}

fn encryption(cmd: &mut Command, format: &str, password: &str, hide: bool) -> Result<()> {
    if !password.is_empty() {
        cmd.arg("-p");
        match format {
            "zip" => {
                ensure!(
                    password.bytes().all(|c| (0x20..=0x7e).contains(&c)),
                    "ZIP 密码只支持可打印的半角英文、数字和符号。如需中文密码，请使用 7Z"
                );
                cmd.arg("-mem=AES256");
            }
            "7z" => {
                if hide {
                    cmd.arg("-mhe=on");
                }
            }
            _ => bail!("该格式不支持密码，请选择 ZIP 或 7Z"),
        }
    }
    Ok(())
}

impl Engine {
    // Files with a common parent are encoded directly. For unrelated roots
    // or insertion in a subfolder, build a private tree of relative paths.
    // Never use -spf (absolute paths) in a user-created archive.
    fn prepare(
        &self,
        cmd: &mut Command,
        sources: &[PathBuf],
        dir: &Path,
        folder: &str,
    ) -> Result<()> {
        let common = sources[0].parent().context("输入路径无效")?;
        let direct = folder.is_empty() && sources.iter().all(|s| s.parent() == Some(common));
        let cwd = if direct {
            common.to_owned()
        } else {
            dir.join("inputs")
        };
        let mut names = vec![];
        self.report(-1, "正在检查文件");
        for source in sources {
            let base = source
                .file_name()
                .context("输入路径无效")?
                .to_string_lossy();
            let rel = if folder.is_empty() {
                base.into_owned()
            } else {
                format!("{folder}/{base}")
            };
            let rel = normal_path(&rel)?;
            for item in walkdir::WalkDir::new(source)
                .follow_links(false)
                .follow_root_links(false)
            {
                self.check_cancel()?;
                let item = item.context("无法读取待压缩的项目")?;
                let meta = fs::symlink_metadata(item.path())?;
                paths::reject_link(item.path(), &meta)?;
                if !direct {
                    let mut staged = cwd.join(&rel);
                    if item.path() != source {
                        staged.push(item.path().strip_prefix(source)?);
                    }
                    if meta.is_dir() {
                        fs::create_dir_all(&staged)?;
                    } else {
                        fs::create_dir_all(staged.parent().context("无法暂存输入文件")?)?;
                        fs::copy(item.path(), &staged).context("无法暂存文件，请检查剩余空间")?;
                    }
                }
            }
            names.push(rel);
        }
        cmd.current_dir(cwd);
        select(cmd, &names, dir, false)
    }

    pub fn create(
        &self,
        sources: &[PathBuf],
        dest: &Path,
        format: &str,
        level: u8,
        split_mb: u32,
        encrypt_names: bool,
    ) -> Result<PathBuf> {
        self.check_cancel()?;
        ensure!(
            matches!(
                format,
                "zip" | "7z" | "tar" | "tar.gz" | "tar.bz2" | "tar.xz"
            ),
            "不支持该压缩格式"
        );
        ensure!(level <= 9, "无效的压缩级别");
        ensure!(
            split_mb == 0 || matches!(format, "zip" | "7z"),
            "分卷压缩只支持 ZIP 和 7Z"
        );
        ensure!(
            !encrypt_names || format == "7z" && self.has_password(),
            "请为 7Z 设置密码后再加密文件名"
        );
        let output = absolute(dest)?;
        let parent = output.parent().context("请指定保存目录")?;
        let filename = output
            .file_name()
            .and_then(|s| s.to_str())
            .context("请输入文件名")?;
        normal_path(filename)?;
        checked_folder(parent)?;
        ensure!(
            existing(&output)?.is_none(),
            "目标压缩包已经存在，请更换文件名"
        );
        let sources = inputs(sources, &output)?;
        if split_mb > 0 {
            let prefix = format!("{}.", filename.to_lowercase());
            for entry in fs::read_dir(parent)? {
                let name = entry?.file_name().to_string_lossy().to_lowercase();
                if let Some(suffix) = name.strip_prefix(&prefix) {
                    ensure!(
                        !(suffix.len() >= 3 && suffix.bytes().all(|c| c.is_ascii_digit())),
                        "目标目录中已存在同名分卷，请更换文件名"
                    );
                }
            }
        }

        let temp = workspace(parent)?;
        let dir = temp.path();
        let product = dir.join("output");
        fs::create_dir(&product)?;
        let target = product.join(filename);
        let nested = compound(Path::new(&format!("archive.{format}")));
        let inner = dir.join("payload.tar");
        let first = if nested.is_some() { &inner } else { &target };
        let mut cmd = self.command("a");
        if format.starts_with("tar") {
            cmd.arg("-ttar");
        } else {
            cmd.arg(format!("-t{format}")).arg(format!("-mx={level}"));
            if split_mb > 0 {
                cmd.arg(format!("-v{split_mb}m"));
            }
        }
        encryption(
            &mut cmd,
            format,
            self.password.as_deref().unwrap_or(""),
            encrypt_names,
        )?;
        self.prepare(&mut cmd, &sources, dir, "")?;
        cmd.arg("--").arg(first);
        self.run(&mut cmd, "正在压缩")?;
        if let Some(kind) = nested {
            let mut outer = self.command("a");
            outer
                .current_dir(dir)
                .arg(format!("-t{kind}"))
                .arg(format!("-mx={}", level.max(1)))
                .arg("--")
                .arg(&target)
                .arg("payload.tar");
            self.run(&mut outer, "正在压缩 TAR")?;
        }
        self.check_cancel()?;
        if split_mb == 0 {
            persist_file(&target, &output)?;
            return Ok(output);
        }
        // Put the first part in place last. A volume set must not appear
        // complete while any later part is still missing.
        let mut volumes = fs::read_dir(&product)?.collect::<std::io::Result<Vec<_>>>()?;
        volumes.sort_by_key(|a| a.file_name());
        let head = product.join(format!("{filename}.001"));
        ensure!(head.is_file(), "未生成分卷");
        let mut moved = Vec::new();
        for volume in volumes.iter().rev() {
            let out = parent.join(volume.file_name());
            if let Err(error) = persist_file(&volume.path(), &out) {
                for previous in moved {
                    let _ = fs::remove_file(previous);
                }
                return Err(error);
            }
            moved.push(out);
        }
        Ok(parent.join(format!("{filename}.001")))
    }

    pub fn add(&self, file: &Path, sources: &[PathBuf], folder: &str) -> Result<()> {
        let folder = if folder.is_empty() {
            String::new()
        } else {
            normal_path(folder)?
        };
        let sources = inputs(sources, &absolute(file)?)?;
        self.edit(file, "a", |cmd, staged, dir| {
            self.prepare(cmd, &sources, dir, &folder)?;
            cmd.arg("--").arg(staged);
            Ok(())
        })
    }

    pub fn delete(&self, file: &Path, selected: &[String]) -> Result<()> {
        ensure!(!selected.is_empty(), "请先选择要删除的项目");
        self.edit(file, "d", |cmd, staged, dir| {
            select(cmd, selected, dir, true)?;
            cmd.arg("--").arg(staged);
            Ok(())
        })
    }

    pub fn rename(&self, file: &Path, from: &str, to: &str) -> Result<()> {
        let from = normal_path(from)?;
        let to = normal_path(to)?;
        ensure!(from != to, "新名称没有变化");
        ensure!(!to.starts_with(&format!("{from}/")), "不能将文件夹移入自身");
        self.edit(file, "rn", |cmd, staged, _| {
            let entries = self.read_entries(staged)?;
            let matches = |name: &str, prefix: &str| {
                name == prefix || name.starts_with(&format!("{prefix}/"))
            };
            ensure!(
                entries.iter().any(|e| matches(&e.path, &from)),
                "找不到要重命名的项目"
            );
            if !from.eq_ignore_ascii_case(&to) {
                ensure!(
                    !entries
                        .iter()
                        .any(|e| matches(&e.path.to_lowercase(), &to.to_lowercase())),
                    "目标名称已存在"
                );
            }
            cmd.arg("--").arg(staged).arg(from).arg(to);
            Ok(())
        })
    }

    fn edit(
        &self,
        file: &Path,
        op: &str,
        setup: impl FnOnce(&mut Command, &Path, &Path) -> Result<()>,
    ) -> Result<()> {
        self.check_cancel()?;
        let file = absolute(file)?;
        let parent = file.parent().context("压缩包位置无效")?;
        let format = file
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        ensure!(
            matches!(format.as_str(), "zip" | "7z" | "tar"),
            "仅支持编辑未分卷的 ZIP、7Z 和 TAR"
        );
        checked_folder(parent)?;
        let before = existing(&file)?.context("找不到原压缩包")?;
        ensure!(
            before.is_file() && !before.permissions().readonly(),
            "文件只读或不可写"
        );
        if format == "zip" {
            ensure!(
                !file.with_extension("z01").try_exists()?,
                "暂不支持编辑分卷压缩包"
            );
        }
        let temp = workspace(parent)?;
        let staged = temp.path().join(format!("copy.{format}"));
        self.report(-1, "正在准备安全副本");
        fs::copy(&file, &staged).context("无法创建副本，请检查剩余空间")?;
        let entries = self.read_entries(&staged)?;
        let mut cmd = self.archive_cmd(op, &staged);
        let encrypted = entries.iter().any(|e| e.encrypted);
        let hidden = if format == "7z" && self.has_password() {
            let mut probe = self.clone();
            probe.password = None;
            probe
                .read_entries(&staged)
                .is_err_and(|e| needs_password(&e))
        } else {
            false
        };
        if hidden || encrypted {
            let password = self
                .password
                .as_deref()
                .filter(|p| !p.is_empty())
                .ok_or(process::PasswordRequired)?;
            self.test(&staged)?;
            encryption(&mut cmd, &format, password, hidden)?;
        }
        setup(&mut cmd, &staged, temp.path())?;
        self.run(&mut cmd, "正在更新压缩包")?;
        self.read_entries(&staged)?;
        self.test(&staged)?;
        self.check_cancel()?;
        let actual = existing(&file)?.context("原压缩包已移走，请重新打开")?;
        ensure!(
            before.len() == actual.len() && before.modified()? == actual.modified()?,
            "压缩包已被其他程序修改，请重新打开"
        );
        fs::rename(staged, &file).context("无法替换压缩包，请检查文件占用和写入权限")?;
        Ok(())
    }
}
