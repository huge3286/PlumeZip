//! Optional per-user verbs for Explorer's classic context menu.
//! Only PlumeZip's own keys are touched. No ProgID or UserChoice changes.

use anyhow::{Context, Result, ensure};
use std::io::ErrorKind;
use std::ptr;
use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_CREATED_NEW_KEY};

const CLASSES: &str = r"Software\Classes";
const OWNER: &str = "PlumeZip.Owner";
const ID: &str = "huge3286.PlumeZip.Explorer.v1";
const ACTIONS: &str = "PlumeZip.ArchiveCommands";
const PACK: [&str; 2] = [r"*\shell\PlumeZip.Pack", r"Directory\shell\PlumeZip.Pack"];
const EXTENSIONS: &[&str] = &[
    "zip", "7z", "rar", "tar", "gz", "tgz", "xz", "txz", "bz2", "tbz", "tbz2", "zst", "cab", "iso",
    "wim", "lzma", "cpio", "001", "jar", "apk",
];
const ITEMS: [(&str, &str, &str); 4] = [
    ("01Open", "用 PlumeZip 打开", "--open"),
    ("02Smart", "智能解压到此处", "--smart"),
    ("03Folder", "解压到同名文件夹", "--folder"),
    ("04Here", "解压到此处", "--here"),
];

fn roots() -> Vec<String> {
    let mut paths = vec![ACTIONS.to_owned()];
    paths.extend(PACK.map(str::to_owned));
    paths.extend(
        EXTENSIONS
            .iter()
            .map(|ext| format!(r"SystemFileAssociations\.{ext}\shell\PlumeZip.Archive")),
    );
    paths
}

fn ours(key: &RegKey) -> bool {
    key.get_value::<String, _>(OWNER).is_ok_and(|v| v == ID)
}

fn command(exe: &str, action: &str) -> String {
    format!(r#""{exe}" {action} "%1""#)
}

fn verb(key: &RegKey, exe: &str, label: &str, action: &str) -> Result<()> {
    key.set_value("MUIVerb", &label)?;
    key.set_value("Icon", &format!(r#""{exe}",0"#))?;
    key.set_value("MultiSelectModel", &"Single")?;
    let (cmd, _) = key.create_subkey("command")?;
    cmd.set_value("", &command(exe, action))?;
    Ok(())
}

fn install(classes: &RegKey, exe: &str, path: &str) -> Result<()> {
    let (key, how) = classes.create_subkey(path)?;
    ensure!(
        how == REG_CREATED_NEW_KEY || ours(&key),
        "同名菜单已被其他程序使用，无法修改 {path}"
    );
    key.set_value(OWNER, &ID)?;
    if path == ACTIONS {
        for (name, label, action) in ITEMS {
            let (item, _) = key.create_subkey(format!(r"shell\{name}"))?;
            verb(&item, exe, label, action)?;
        }
    } else if PACK.contains(&path) {
        verb(&key, exe, "用 PlumeZip 压缩…", "--pack")?;
    } else {
        key.set_value("MUIVerb", &"PlumeZip")?;
        key.set_value("Icon", &format!(r#""{exe}",0"#))?;
        key.set_value("MultiSelectModel", &"Single")?;
        key.set_value("ExtendedSubCommandsKey", &ACTIONS)?;
    }
    Ok(())
}

fn uninstall(classes: &RegKey, path: &str) -> Result<()> {
    match classes.open_subkey(path) {
        Ok(key) if ours(&key) => {
            drop(key);
            classes.delete_subkey_all(path)?;
        }
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    Ok(())
}

pub fn enabled() -> bool {
    let Ok(classes) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(CLASSES) else {
        return false;
    };
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some(exe) = exe.to_str() else {
        return false;
    };
    // A portable executable can move. Let the user re-enable the menu at its new path.
    let expected = command(exe, "--pack");
    roots().iter().all(|path| {
        classes.open_subkey(path).is_ok_and(|key| {
            ours(&key)
                && (!PACK.contains(&path.as_str())
                    || key
                        .open_subkey("command")
                        .and_then(|cmd| cmd.get_value::<String, _>(""))
                        .is_ok_and(|value| value == expected))
        })
    })
}

pub fn set_enabled(enabled: bool) -> Result<()> {
    let classes = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(CLASSES, KEY_READ | KEY_WRITE)
        .context("无法打开当前用户的右键菜单设置")?;
    let paths = roots();
    if enabled {
        let exe = std::env::current_exe()?;
        let exe = exe.to_str().context("程序路径中含有无效字符")?;
        // Check ownership before changing any verbs. Never claim existing third-party keys.
        let mut previous = Vec::new();
        for path in &paths {
            match classes.open_subkey(path) {
                Ok(key) => {
                    ensure!(ours(&key), "同名菜单已被其他程序使用，无法修改 {path}");
                    previous.push(path);
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        for (i, path) in paths.iter().enumerate() {
            if let Err(error) = install(&classes, exe, path) {
                for added in paths[..=i].iter().rev().filter(|p| !previous.contains(p)) {
                    let _ = uninstall(&classes, added);
                }
                return Err(error.context("无法添加右键菜单"));
            }
        }
    } else {
        for path in paths.iter().rev() {
            uninstall(&classes, path).context("无法移除右键菜单")?;
        }
    }
    // SAFETY: SHCNE_ASSOCCHANGED uses no payload and applies to the current shell only.
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            ptr::null(),
            ptr::null(),
        )
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_program_and_item() {
        assert_eq!(
            command(r"C:\我的 程序\PlumeZip.exe", "--smart"),
            r#""C:\我的 程序\PlumeZip.exe" --smart "%1""#
        );
    }

    #[test]
    fn private_unique_roots_only() {
        let mut paths = roots();
        assert!(paths.iter().all(|path| {
            path == ACTIONS
                || PACK.contains(&path.as_str())
                || (path.starts_with(r"SystemFileAssociations\.")
                    && path.ends_with(r"\shell\PlumeZip.Archive"))
        }));
        let count = paths.len();
        paths.sort_unstable();
        paths.dedup();
        assert_eq!(paths.len(), count);
    }
}
