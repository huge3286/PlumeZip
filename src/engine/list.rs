use super::*;
use std::{
    collections::{HashMap, HashSet},
    process::Command,
};

/// 7-Zip's -slt -ba reports one block per entry and no archive header.
/// Use the first occurrence of each field: a user comment can contain "=".
fn parse_listing(listing: &str) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    let mut lines = listing.lines();
    while let Some(line) = lines.next() {
        let Some(name) = line.strip_prefix("Path = ") else {
            continue;
        };
        let mut fields = HashMap::new();
        for line in lines.by_ref().take_while(|s| !s.is_empty()) {
            if let Some((key, value)) = line.split_once(" = ") {
                fields.entry(key).or_insert(value);
            }
        }
        let get = |key: &str| fields.get(key).copied().unwrap_or("");
        let attrs = get("Attributes");
        let mode = get("Mode");
        let dir = get("Folder") == "+"
            || attrs.starts_with('D')
            || mode.starts_with('d')
            || attrs
                .split_whitespace()
                .any(|s| s.starts_with('d') && s.len() >= 10);
        if dir && matches!(name, "." | "./" | ".\\") {
            continue;
        }
        let path = normal_path(name)?;
        let link = !get("Symbolic Link").is_empty()
            || !get("Hard Link").is_empty()
            || !get("Reparse").is_empty()
            || get("Anti") == "+"
            || mode.starts_with('l')
            || attrs
                .split_whitespace()
                .any(|s| s.starts_with('l') && s.len() >= 10);
        ensure!(!link, "为避免越界写入，不支持链接或删除标记：{path}");
        ensure!(
            seen.insert(path.to_lowercase()),
            "包内存在 Windows 无法区分的同名项：{path}"
        );
        entries.push(Entry {
            path,
            dir,
            size: get("Size").parse().unwrap_or(0),
            packed: get("Packed Size").parse().ok(),
            modified: get("Modified").split('.').next().unwrap_or("").to_owned(),
            encrypted: get("Encrypted") == "+",
            method: get("Method").to_owned(),
            crc: get("CRC").to_owned(),
        });
    }
    Ok(entries)
}

pub(super) fn select(
    cmd: &mut Command,
    names: &[String],
    workspace: &Path,
    in_archive: bool,
) -> Result<()> {
    ensure!(!names.is_empty(), "请先选择文件");
    let list = workspace.join("selection.txt");
    let mut names = names
        .iter()
        .map(|s| normal_path(s))
        .collect::<Result<Vec<_>>>()?;
    // Unix tar usually stores "./folder/file" instead of "folder/file".
    // Match both spellings inside the archive. Disk inputs are never duplicated.
    if in_archive {
        for i in 0..names.len() {
            names.push(format!("./{}", names[i]));
        }
    }
    fs::write(&list, names.join("\n"))?;
    cmd.arg(format!("-i@{}", list.display()));
    Ok(())
}

impl Engine {
    /// Resolve a compressed tar in one private directory. Use -so to control
    /// the output name; never use a gzip header as a filesystem path.
    fn with_inner<R>(&self, file: &Path, op: impl FnOnce(&Path) -> Result<R>) -> Result<R> {
        let input = absolute(file)?;
        ensure!(input.is_file(), "找不到压缩包：{}", file.display());
        if let Some(kind) = compound(&input) {
            let temp = tempfile::Builder::new().prefix("plumezip-tar-").tempdir()?;
            let tar = temp.path().join("payload.tar");
            let mut cmd = self.command("x");
            cmd.arg("-so").arg(format!("-t{kind}")).arg("--").arg(input);
            self.run_with_output(&mut cmd, "正在读取 TAR", Some(fs::File::create_new(&tar)?))?;
            // Command owns the redirected output handle until it is dropped.
            drop(cmd);
            op(&tar)
        } else {
            op(&input)
        }
    }

    pub(super) fn read_entries(&self, file: &Path) -> Result<Vec<Entry>> {
        let mut cmd = self.archive_cmd("l", file);
        cmd.args(["-slt", "--"]).arg(file);
        parse_listing(&self.run(&mut cmd, "正在读取目录")?)
    }

    pub fn list(&self, file: &Path) -> Result<Vec<Entry>> {
        self.with_inner(file, |p| self.read_entries(p))
    }

    pub fn test(&self, file: &Path) -> Result<()> {
        self.with_inner(file, |p| {
            let mut cmd = self.archive_cmd("t", p);
            cmd.arg("--").arg(p);
            self.run(&mut cmd, "正在测试压缩包")?;
            Ok(())
        })
    }

    pub fn extract(
        &self,
        file: &Path,
        dest: &Path,
        selected: &[String],
        conflict: &str,
    ) -> Result<()> {
        ensure!(
            matches!(conflict, "rename" | "skip" | "overwrite"),
            "未知的同名文件处理方式"
        );
        let dest = absolute(dest)?;
        self.with_inner(file, |p| {
            let items = self.read_entries(p)?;
            let filters = selected
                .iter()
                .map(|s| normal_path(s))
                .collect::<Result<HashSet<_>>>()?;
            let wanted = |path: &str| {
                let mut current = path;
                loop {
                    if filters.is_empty() || filters.contains(current) {
                        return true;
                    }
                    if let Some((parent, _)) = current.rsplit_once('/') {
                        current = parent;
                    } else {
                        return false;
                    }
                }
            };
            let mut expected = HashMap::new();
            for item in &items {
                if wanted(&item.path) {
                    if item.encrypted && !self.has_password() {
                        return Err(process::PasswordRequired.into());
                    }
                    expected.insert(item.path.as_str(), item.dir);
                }
            }
            ensure!(
                filters.is_empty() || !expected.is_empty(),
                "压缩包中未找到所选文件，请刷新后重试"
            );
            checked_folder(&dest)?;
            let temp = workspace(&dest)?;
            let stage = temp.path().join("data");
            fs::create_dir(&stage)?;
            let mut cmd = self.archive_cmd("x", p);
            cmd.args(["-snl-", "-snh-"])
                .arg(format!("-o{}", stage.display()));
            if !filters.is_empty() {
                select(&mut cmd, selected, temp.path(), true)?;
            }
            cmd.arg("--").arg(p);
            self.run(&mut cmd, "正在解压")?;

            // Verify actual output independently of the technical listing.
            // Reject unexpected files, NTFS reparse points and renamed paths.
            for entry in walkdir::WalkDir::new(&stage)
                .min_depth(1)
                .follow_links(false)
            {
                self.check_cancel()?;
                let entry = entry?;
                let metadata = fs::symlink_metadata(entry.path())?;
                paths::reject_link(entry.path(), &metadata)?;
                let name = normal_path(&entry.path().strip_prefix(&stage)?.to_string_lossy())?;
                if let Some(dir) = expected.remove(name.as_str()) {
                    ensure!(dir == metadata.is_dir(), "文件类型不一致：{name}");
                } else {
                    ensure!(metadata.is_dir(), "解压结果包含目录清单以外的文件：{name}");
                }
            }
            if let Some(path) = expected.keys().next() {
                bail!("压缩包目录与解压结果不符，未保存文件：{path}");
            }
            publish(self, &stage, &dest, conflict, file)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_zip_and_solid_7z() {
        let listing = "Path = assets\r\nAttributes = D\r\n\r\nPath = assets\\image.webp\r\nSize = 42\r\nPacked Size = \r\nMethod = LZMA2:12\r\nEncrypted = +\r\n\r\n";
        let items = parse_listing(listing).unwrap();
        assert!(items[0].dir);
        assert!(items[1].encrypted);
        assert_eq!(items[1].packed, None);
        assert_eq!(items[1].path, "assets/image.webp");
    }
    #[test]
    fn rejects_malformed_entries() {
        for data in [
            "Path = ../bad\nSize = 1",
            "Path = a\nSymbolic Link = outside",
            "Path = a\nHard Link = bad",
            "Path = a\nAttributes =  lrwxrwxrwx",
            "Path = A\n\nPath = a",
        ] {
            assert!(parse_listing(data).is_err(), "{data}");
        }
    }
}
