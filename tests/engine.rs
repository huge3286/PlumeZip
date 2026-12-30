//! These tests run the packaged codec against private, disposable data.
#![cfg(windows)]
use anyhow::Result;
use plumezip::{
    engine::{Engine, needs_password},
    runtime::Runtime,
};
use std::{fs, path::PathBuf, sync::atomic::Ordering};

fn setup() -> Result<(Runtime, Engine, tempfile::TempDir)> {
    let env = Runtime::prepare()?;
    let engine = Engine::new(env.exe.clone());
    Ok((env, engine, tempfile::tempdir()?))
}

#[test]
fn formats_round_trip_and_select() -> Result<()> {
    let (_guard, engine, temp) = setup()?;
    let root = temp.path();
    let folder = root.join("旅行 2026");
    fs::create_dir_all(folder.join("空目录"))?;
    fs::write(folder.join("图像.txt"), "雪山")?;
    fs::write(folder.join("@foo"), b"hello")?;
    fs::write(folder.join("-delete"), b"hello")?;
    for format in ["zip", "7z", "tar", "tar.gz", "tar.bz2", "tar.xz"] {
        let path = root.join(format!("test.{format}"));
        let archive = engine.create(std::slice::from_ref(&folder), &path, format, 3, 0, false)?;
        assert_eq!(archive, path);
        engine.test(&archive)?;
        let listing = engine.list(&archive)?;
        assert_eq!(listing.len(), 5, "{format} {listing:?}");
        assert!(
            listing
                .iter()
                .any(|e| e.dir && e.path == "旅行 2026/空目录")
        );
        let dest = root.join(format);
        engine.extract(&archive, &dest, &["旅行 2026/图像.txt".into()], "rename")?;
        assert_eq!(fs::read_to_string(dest.join("旅行 2026/图像.txt"))?, "雪山");
        assert!(!dest.join("旅行 2026/@foo").exists());
        engine.extract(&archive, &dest, &["旅行 2026".into()], "skip")?;
        assert!(dest.join("旅行 2026/空目录").is_dir());
        assert_eq!(fs::read(dest.join("旅行 2026/-delete"))?, b"hello");
    }
    Ok(())
}

#[test]
fn passwords_are_checked_on_extract_and_edit() -> Result<()> {
    let (_guard, plain, temp) = setup()?;
    let root = temp.path();
    let file = root.join("one.txt");
    let second = root.join("next.txt");
    fs::write(&file, b"payload")?;
    fs::write(&second, b"more data")?;
    for format in ["zip", "7z"] {
        let mut engine = plain.clone();
        let hide = format == "7z";
        engine.password = Some(
            if hide {
                "我的测试口令"
            } else {
                "A simple test 123!"
            }
            .into(),
        );
        let path = root.join(format!("encrypted.{format}"));
        let path = engine.create(std::slice::from_ref(&file), &path, format, 3, 0, hide)?;
        let dest = root.join(format);
        assert!(needs_password(
            &plain.extract(&path, &dest, &[], "skip").unwrap_err()
        ));
        assert!(!dest.join("one.txt").exists());
        let mut wrong = plain.clone();
        wrong.password = Some("incorrect".into());
        assert!(needs_password(&wrong.test(&path).unwrap_err()));
        let data = fs::read(&path)?;
        assert!(needs_password(
            &wrong
                .add(&path, std::slice::from_ref(&second), "")
                .unwrap_err()
        ));
        assert_eq!(data, fs::read(&path)?);
        engine.add(&path, std::slice::from_ref(&second), "folder")?;
        engine.rename(&path, "folder/next.txt", "folder/added.txt")?;
        engine.delete(&path, &["one.txt".into()])?;
        if hide {
            assert!(needs_password(&plain.list(&path).unwrap_err()));
        }
        assert!(
            engine
                .list(&path)?
                .iter()
                .any(|e| e.path == "folder/added.txt" && e.encrypted)
        );
        engine.extract(&path, &dest, &[], "overwrite")?;
        assert!(!dest.join("one.txt").exists());
        assert_eq!(fs::read(dest.join("folder/added.txt"))?, b"more data");
    }
    Ok(())
}

#[test]
fn split_archive_and_multi_root() -> Result<()> {
    let (_guard, engine, temp) = setup()?;
    let root = temp.path();
    let a = root.join("a").join("one.bin");
    let b = root.join("b").join("two.txt");
    fs::create_dir(root.join("a"))?;
    fs::create_dir(root.join("b"))?;
    let data = vec![1; 1_200_000];
    fs::write(&a, &data)?;
    fs::write(&b, b"test")?;
    let sources = [a, b];
    for format in ["zip", "7z"] {
        let name = root.join(format!("split.{format}"));
        let path = engine.create(&sources, &name, format, 0, 1, false)?;
        assert_eq!(path, root.join(format!("split.{format}.001")));
        assert!(root.join(format!("split.{format}.002")).is_file());
        assert!(engine.create(&sources, &name, format, 0, 1, false).is_err());
        assert_eq!(engine.list(&path)?.len(), 2);
        let target = root.join(format);
        engine.extract(&path, &target, &[], "rename")?;
        assert_eq!(fs::read(target.join("one.bin"))?, data);
        assert_eq!(fs::read(target.join("two.txt"))?, b"test");
    }
    Ok(())
}

#[test]
fn conflict_modes_and_cancel() -> Result<()> {
    let (_guard, engine, temp) = setup()?;
    let root = temp.path();
    let file = root.join("sample.txt");
    fs::write(&file, b"original")?;
    let path = engine.create(
        std::slice::from_ref(&file),
        &root.join("backup.zip"),
        "zip",
        5,
        0,
        false,
    )?;
    fs::write(&file, b"keep me")?;
    assert!(
        engine
            .create(std::slice::from_ref(&file), &path, "zip", 5, 0, false)
            .is_err()
    );
    engine.extract(&path, root, &[], "skip")?;
    assert_eq!(fs::read(&file)?, b"keep me");
    engine.extract(&path, root, &[], "rename")?;
    assert_eq!(fs::read(root.join("sample (2).txt"))?, b"original");
    assert_eq!(fs::read(&file)?, b"keep me");
    engine.extract(&path, root, &[], "overwrite")?;
    assert_eq!(fs::read(&file)?, b"original");
    let old = fs::read(&path)?;
    assert!(
        engine
            .rename(&path, "sample.txt", "../outside.txt")
            .is_err()
    );
    assert!(engine.add(&path, &[PathBuf::from(&path)], "").is_err());
    assert_eq!(fs::read(&path)?, old);
    engine.cancel.store(true, Ordering::Relaxed);
    let dest = root.join("canceled");
    assert!(engine.extract(&path, &dest, &[], "skip").is_err());
    assert!(!dest.exists());
    Ok(())
}

#[test]
fn names_reserved_by_batch_and_original_archive_are_protected() -> Result<()> {
    let (_guard, engine, temp) = setup()?;
    let root = temp.path();
    let source = root.join("source");
    fs::create_dir(&source)?;
    let one = source.join("copy.txt");
    let two = source.join("copy (2).txt");
    fs::write(&one, b"first")?;
    fs::write(&two, b"second")?;
    fs::write(root.join("copy.txt"), b"original")?;
    let path = engine.create(&[one, two], &root.join("both.zip"), "zip", 5, 0, false)?;
    engine.extract(&path, root, &[], "rename")?;
    assert_eq!(fs::read(root.join("copy.txt"))?, b"original");
    assert_eq!(fs::read(root.join("copy (2).txt"))?, b"second");
    assert_eq!(fs::read(root.join("copy (3).txt"))?, b"first");

    let member = source.join("same.zip");
    fs::write(&member, b"only text")?;
    let path = engine.create(&[member], &root.join("same.zip"), "zip", 5, 0, false)?;
    let original = fs::read(&path)?;
    assert!(engine.extract(&path, root, &[], "overwrite").is_err());
    assert_eq!(fs::read(&path)?, original);
    Ok(())
}

#[test]
fn malformed_archive_and_interrupted_creation_leave_no_artifacts() -> Result<()> {
    let (_guard, mut engine, temp) = setup()?;
    let root = temp.path();
    let damaged = root.join("bad.zip");
    fs::write(&damaged, b"broken data")?;
    assert!(
        engine
            .extract(&damaged, &root.join("out"), &[], "skip")
            .is_err()
    );
    assert!(!root.join("out").exists());
    let cancel = engine.cancel.clone();
    engine.progress = std::sync::Arc::new(move |_, status| {
        if status == "正在压缩" {
            cancel.store(true, Ordering::Relaxed);
        }
    });
    assert!(
        engine
            .create(&[damaged], &root.join("canceled.zip"), "zip", 5, 0, false)
            .is_err()
    );
    assert_eq!(fs::read_dir(root)?.count(), 1);
    Ok(())
}

#[test]
fn edits_in_nested_directories_and_deletion_of_last_file() -> Result<()> {
    let (_guard, engine, temp) = setup()?;
    let root = temp.path();
    let src = root.join("@item.txt");
    fs::write(&src, b"test")?;
    for format in ["zip", "7z", "tar"] {
        let path = engine.create(
            std::slice::from_ref(&src),
            &root.join(format!("edit.{format}")),
            format,
            1,
            0,
            false,
        )?;
        engine.rename(&path, "@item.txt", "-note.txt")?;
        engine.add(&path, std::slice::from_ref(&src), "中文 目录/内层")?;
        let target = root.join(format);
        engine.extract(&path, &target, &["中文 目录".into()], "skip")?;
        assert_eq!(fs::read(target.join("中文 目录/内层/@item.txt"))?, b"test");
        assert!(!target.join("-note.txt").exists());
        engine.delete(&path, &["中文 目录".into(), "-note.txt".into()])?;
        assert!(engine.list(&path)?.is_empty());
    }
    Ok(())
}
