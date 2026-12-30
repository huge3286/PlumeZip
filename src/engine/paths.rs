use super::*;
use std::{io::ErrorKind, path::Component};

pub(super) fn absolute(p: &Path) -> Result<PathBuf> {
    ensure!(!p.as_os_str().is_empty(), "路径不能为空");
    Ok(std::path::absolute(p)?)
}

/// Accept portable member names, including a tar-style leading "./".
/// Reject NTFS alternate streams and all device/drive and parent components.
pub(super) fn normal_path(raw: &str) -> Result<String> {
    let name = raw.replace('\\', "/");
    let mut name = name.as_str();
    while let Some(stripped) = name.strip_prefix("./") {
        name = stripped;
    }
    let name = name.trim_end_matches('/');
    let ok = !name.is_empty()
        && name.split('/').all(|s| {
            let base = s
                .split('.')
                .next()
                .unwrap_or("")
                .trim_end()
                .to_ascii_uppercase();
            let serial = base
                .strip_prefix("COM")
                .or_else(|| base.strip_prefix("LPT"));
            !s.is_empty()
                && !s.ends_with([' ', '.'])
                && !s.contains(['<', '>', ':', '"', '|', '?', '*'])
                && !s.chars().any(char::is_control)
                && !matches!(
                    base.as_str(),
                    "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$" | "CLOCK$"
                )
                && !serial.is_some_and(|n| {
                    matches!(
                        n,
                        "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
        });
    ensure!(ok, "压缩包中含有不安全或 Windows 不支持的路径：{raw}");
    Ok(name.to_owned())
}

pub(super) fn reject_link(p: &Path, metadata: &fs::Metadata) -> Result<()> {
    let mut linked = metadata.file_type().is_symlink();
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        linked |= metadata.file_attributes() & 0x400 != 0; // FILE_ATTRIBUTE_REPARSE_POINT
    }
    ensure!(
        !linked,
        "为避免写入其他位置，不支持链接或重解析点：{}",
        p.display()
    );
    Ok(())
}

pub(super) fn existing(p: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(p) {
        Ok(m) => {
            reject_link(p, &m)?;
            Ok(Some(m))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("无法访问 {}", p.display())),
    }
}

pub(super) fn checked_folder(p: &Path) -> Result<()> {
    ensure!(p.is_absolute(), "目标位置需要使用完整路径");
    let mut current = PathBuf::new();
    for comp in p.components() {
        current.push(comp.as_os_str());
        if matches!(comp, Component::Normal(_)) {
            if let Some(m) = existing(&current)? {
                ensure!(
                    m.is_dir(),
                    "目标文件夹与已有文件同名：{}",
                    current.display()
                );
            } else {
                fs::create_dir(&current)
                    .with_context(|| format!("无法创建文件夹 {}", current.display()))?;
            }
        } else {
            ensure!(
                !matches!(comp, Component::ParentDir),
                "请指定不含 .. 的目录"
            );
        }
    }
    Ok(())
}

pub(super) fn persist_file(staged: &Path, dest: &Path) -> Result<()> {
    tempfile::TempPath::try_from_path(staged)?
        .persist_noclobber(dest)
        .with_context(|| format!("无法保存 {}，请检查重名文件和写入权限", dest.display()))?;
    Ok(())
}

fn new_name(path: &Path, is_dir: bool, staged_parent: &Path) -> Result<PathBuf> {
    let base = if is_dir {
        path.file_name()
    } else {
        path.file_stem()
    }
    .context("无效的目标名称")?
    .to_string_lossy();
    let ext = if !is_dir { path.extension() } else { None }
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default();
    for n in 2..=100_000 {
        let new = path.with_file_name(format!("{base} ({n}){ext}"));
        // An archive may itself contain both "a.txt" and "a (2).txt".
        // Neither may lose its place to another file in this batch.
        let reserved = staged_parent.join(new.file_name().context("目标文件名无效")?);
        if existing(&new)?.is_none() && !reserved.try_exists()? {
            return Ok(new);
        }
    }
    bail!("同名文件过多，请更换输出位置")
}

/// Protect the open archive and sibling parts even when "overwrite" was chosen.
fn protect_source(source: &Path, dest: &Path) -> Result<()> {
    let actual = fs::canonicalize(dest)?;
    let original = fs::canonicalize(source)?;
    ensure!(actual != original, "不能覆盖正在读取的压缩包");
    let source_name = source
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    if original.parent() == actual.parent() {
        let target = actual
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        if let Some(stem) = source_name.strip_suffix(".001") {
            ensure!(!target.starts_with(&format!("{stem}.")), "不能覆盖压缩分卷");
        }
        if source_name.ends_with(".rar") {
            let base = source_name
                .trim_end_matches(".rar")
                .split(".part")
                .next()
                .unwrap_or("");
            ensure!(
                !target.starts_with(&format!("{base}.part"))
                    && !target.starts_with(&format!("{base}.r")),
                "不能覆盖 RAR 分卷"
            );
        }
        if let Some(stem) = source_name.strip_suffix(".zip") {
            let suffix = target.strip_prefix(&format!("{stem}.z"));
            ensure!(
                !suffix.is_some_and(|s| s.bytes().all(|c| c.is_ascii_digit())),
                "不能覆盖 ZIP 分卷"
            );
        }
    }
    Ok(())
}

/// Move validated files within the destination filesystem. Directory collisions
/// merge recursively. File collisions are never silently overwritten.
pub(super) fn publish(
    engine: &Engine,
    stage: &Path,
    dest: &Path,
    conflict: &str,
    source: &Path,
) -> Result<()> {
    // Build the plan first so an unsafe destination aborts before existing
    // user data can be replaced. The destination may contain junctions.
    let mut pending = vec![(stage.to_owned(), dest.to_owned())];
    let mut writes = Vec::new();
    while let Some((from, to)) = pending.pop() {
        engine.check_cancel()?;
        for item in fs::read_dir(&from)? {
            engine.check_cancel()?;
            let item = item?;
            let folder = item.file_type()?.is_dir();
            let mut target = to.join(item.file_name());
            let mut replace = false;
            if let Some(meta) = existing(&target)? {
                if folder && meta.is_dir() {
                    pending.push((item.path(), target));
                    continue;
                }
                match conflict {
                    "skip" => continue,
                    "rename" => target = new_name(&target, folder, &from)?,
                    "overwrite" => {
                        ensure!(
                            !folder && meta.is_file(),
                            "文件与目录同名，无法覆盖：{}",
                            target.display()
                        );
                        protect_source(source, &target)?;
                        replace = true;
                    }
                    _ => bail!("未知的同名文件处理方式"),
                }
            }
            writes.push((item.path(), target, replace, folder));
        }
    }
    for (idx, (from, target, replace, folder)) in writes.iter().enumerate() {
        engine.check_cancel()?;
        if idx % 128 == 0 {
            engine.report((idx * 100 / writes.len()) as i32, "正在保存文件");
        }
        if *replace || *folder {
            fs::rename(from, target).with_context(|| format!("无法保存 {}", target.display()))?;
        } else {
            persist_file(from, target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unsafe_names() {
        for name in [
            "",
            ".",
            "..",
            "a/../../b",
            r"..\out",
            "a/./b",
            r"\\host\share",
            "/x",
            "c:/a",
            "x/.",
            "x:name",
            "com1.tXT",
            "aux.txt",
            "NUL",
            "x ",
            "name.",
            "x\n.txt",
            "a//x",
            "dir/LPT²",
        ] {
            assert!(normal_path(name).is_err(), "{name}");
        }
        assert_eq!(normal_path(r".\dir\中文.txt").unwrap(), "dir/中文.txt");
        assert_eq!(normal_path("a/b/").unwrap(), "a/b");
    }
}
