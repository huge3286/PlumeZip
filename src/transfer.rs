//! Explorer-compatible file transfer. Call these functions on the UI thread.
//! The caller retains the extracted files until the recipient finishes reading.

use anyhow::{Context, Result, ensure};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr;
use windows::Win32::System::Com::{
    CoTaskMemFree, DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT_COPY, OleFlushClipboard, OleGetClipboard, OleInitialize, OleSetClipboard,
    OleUninitialize,
};
use windows::Win32::UI::Shell::{
    BHID_DataObject, Common::ITEMIDLIST, IShellItemArray, SHCreateShellItemArrayFromDataObject,
    SHCreateShellItemArrayFromIDLists, SHDoDragDrop, SHParseDisplayName, SIGDN_FILESYSPATH,
};
use windows::core::HSTRING;

const MAX_ITEMS: usize = 65_536;

struct Ole;

impl Ole {
    fn init() -> Result<Self> {
        // SAFETY: no reserved argument, called on the GUI thread. Even S_FALSE
        // increments the initialization count, so balance every success.
        unsafe { OleInitialize(None) }.context("无法初始化 Windows 文件传输")?;
        Ok(Self)
    }
}

impl Drop for Ole {
    fn drop(&mut self) {
        // SAFETY: all local COM interfaces have been released on this thread.
        unsafe { OleUninitialize() }
    }
}

struct Pidl(*mut ITEMIDLIST);

impl Drop for Pidl {
    fn drop(&mut self) {
        // SAFETY: SHParseDisplayName allocated this PIDL with the task allocator.
        unsafe { CoTaskMemFree(Some(self.0.cast())) }
    }
}

fn check_files(data: &IDataObject) -> Result<()> {
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    // SAFETY: the descriptor remains valid for the duration of this query.
    unsafe { data.QueryGetData(&format) }
        .ok()
        .context("不支持此文件列表")?;
    Ok(())
}

fn file_object(_ole: &Ole, paths: &[PathBuf]) -> Result<IDataObject> {
    ensure!(!paths.is_empty(), "请先选择文件");
    ensure!(paths.len() <= MAX_ITEMS, "选择的文件太多，请分批操作");
    let mut ids = Vec::with_capacity(paths.len());
    for path in paths {
        ensure!(
            path.is_absolute() && path.try_exists()?,
            "找不到要传输的文件"
        );
        let wide = HSTRING::from(path.as_path());
        ensure!(!wide.contains(&0), "文件路径含有空字符");
        let mut id = ptr::null_mut();
        // SAFETY: wide is a NUL-terminated absolute path and id is a valid
        // out-parameter. Keep each successful allocation until binding ends.
        unsafe { SHParseDisplayName(&wide, None, &mut id, 0, None) }
            .with_context(|| format!("无法传输 {}", path.display()))?;
        ensure!(!id.is_null(), "无法创建系统文件标识");
        ids.push(Pidl(id));
    }
    let ptrs: Vec<_> = ids.iter().map(|id| id.0.cast_const()).collect();
    // SAFETY: all PIDLs outlive the call. The Shell owns the returned objects
    // and marshals their formats, including CF_HDROP and Shell IDList Array.
    let data = unsafe {
        let items = SHCreateShellItemArrayFromIDLists(&ptrs)?;
        items.BindToHandler(None, &BHID_DataObject)?
    };
    check_files(&data)?;
    Ok(data)
}

pub fn copy_files(paths: &[PathBuf]) -> Result<()> {
    let ole = Ole::init()?;
    let data = file_object(&ole, paths)?;
    // SAFETY: flush delayed renderings while the object and apartment are alive.
    unsafe {
        OleSetClipboard(&data).context("无法打开剪贴板")?;
        OleFlushClipboard().context("无法写入剪贴板")?;
    }
    Ok(())
}

fn read_files(data: &IDataObject) -> Result<Vec<PathBuf>> {
    check_files(data)?;
    // SAFETY: use the Shell to decode CF_HDROP rather than trusting offsets
    // or scanning terminators in a clipboard-supplied memory block.
    let array: IShellItemArray = unsafe { SHCreateShellItemArrayFromDataObject(data) }?;
    let count = unsafe { array.GetCount() }?;
    ensure!(count as usize <= MAX_ITEMS, "剪贴板中的文件数量过多");
    let mut files = Vec::with_capacity(count as usize);
    for i in 0..count {
        // SAFETY: the index is in range. GetDisplayName returns a task-allocated,
        // NUL-terminated string. Copy it before releasing the allocation.
        let path = unsafe {
            let wide = array.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
            ensure!(!wide.is_null(), "无法读取文件路径");
            let name = OsString::from_wide(wide.as_wide());
            CoTaskMemFree(Some(wide.0.cast()));
            PathBuf::from(name)
        };
        ensure!(path.is_absolute(), "剪贴板文件路径无效");
        files.push(path);
    }
    Ok(files)
}

pub fn clipboard_files() -> Vec<PathBuf> {
    let Ok(_ole) = Ole::init() else {
        return Vec::new();
    };
    // SAFETY: the data object is used only within the current OLE apartment.
    let Ok(data) = (unsafe { OleGetClipboard() }) else {
        return Vec::new();
    };
    read_files(&data).unwrap_or_default()
}

pub fn drag_files(paths: &[PathBuf]) -> Result<()> {
    let ole = Ole::init()?;
    let data = file_object(&ole, paths)?;
    // SAFETY: the Shell supplies its own IDropSource and drag image when both
    // optional parameters are null. Limit the allowed effect to copying.
    unsafe { SHDoDragDrop(None, &data, None, DROPEFFECT_COPY) }.context("拖出文件失败")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_shell_round_trip(ole: &Ole, paths: &[PathBuf]) -> Result<()> {
        let actual = read_files(&file_object(ole, paths)?)?;
        assert_eq!(actual.len(), paths.len());
        for (returned, expected) in actual.iter().zip(paths) {
            // Explorer can expand an 8.3 alias in the runner's TEMP path.
            assert_eq!(returned.canonicalize()?, expected.canonicalize()?);
        }
        Ok(())
    }

    #[test]
    fn shell_objects_round_trip_without_changing_clipboard() -> Result<()> {
        let ole = Ole::init()?;
        let tmp = tempfile::tempdir()?;
        let paths = [tmp.path().join("示例 1.txt"), tmp.path().join("图片目录")];
        std::fs::write(&paths[0], b"example")?;
        std::fs::create_dir(&paths[1])?;
        assert_shell_round_trip(&ole, &paths)?;
        let distinct = [paths[0].clone(), paths[1].join("second.png")];
        std::fs::write(&distinct[1], b"more")?;
        assert_shell_round_trip(&ole, &distinct)?;
        assert!(file_object(&ole, &[]).is_err());
        assert!(file_object(&ole, &[PathBuf::from("relative")]).is_err());
        Ok(())
    }
}
