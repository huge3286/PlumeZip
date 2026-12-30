//! Non-interactive commands for scripts. Shell verbs and paths are GUI requests.
use anyhow::{Context, Result, bail, ensure};
use plumezip::{engine::Engine, runtime::Runtime};
use std::ffi::OsString;
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
};

const HELP: &str = r#"PlumeZip 命令行

  PlumeZip.exe c <新压缩包> <文件或目录>... [--level 0..9] [--split-mb N] [--encrypt-names]
  PlumeZip.exe x <压缩包> -o <目录> [--conflict rename|skip|overwrite] [包内路径...]
  PlumeZip.exe l <压缩包>
  PlumeZip.exe t <压缩包>
  PlumeZip.exe --help
  PlumeZip.exe --version

创建格式由扩展名决定，支持 ZIP、7Z、TAR、TAR.GZ、TAR.BZ2、TAR.XZ。
默认压缩级别为 5。仅 ZIP 和 7Z 支持分卷，分卷大小单位为 MiB。仅 7Z 支持加密文件名。
解压时保留目录结构，默认对同名文件自动重命名。可选 skip 跳过，overwrite 覆盖。
x、l、t 支持 --codepage N 指定旧文件名编码，如 --codepage 936。
各命令均可用 --password-stdin 从管道或文件读取一行 UTF-8 密码。
以连字符开头的输入项请放在 -- 之后。执行成功返回 0，失败返回非零退出码。"#;

// A GUI-subsystem binary does not have its own console. Reuse the caller's
// console only if there are no inherited output/error streams to preserve.
fn attach_parent_console() {
    // SAFETY: these API calls use only documented constant handle identifiers.
    unsafe {
        let missing = |which| {
            let h = GetStdHandle(which);
            h.is_null() || h == INVALID_HANDLE_VALUE
        };
        if missing(STD_OUTPUT_HANDLE) && missing(STD_ERROR_HANDLE) {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

pub fn dispatch(args: &[OsString]) -> Option<Result<()>> {
    let verb = args.first()?.to_str()?;
    if !matches!(verb, "c" | "x" | "t" | "l" | "--help" | "--version") {
        return None;
    }
    attach_parent_console();
    let result = run(verb, &args[1..]);
    if let Err(err) = &result {
        let _ = writeln!(io::stderr(), "PlumeZip: {err:#}");
    }
    Some(result)
}

fn archive_format(path: &Path) -> Result<&'static str> {
    let name = path
        .file_name()
        .context("请指定新压缩包文件名")?
        .to_string_lossy()
        .to_ascii_lowercase();
    for format in ["tar.gz", "tar.bz2", "tar.xz", "tar", "7z", "zip"] {
        if name.ends_with(&format!(".{format}")) {
            return Ok(format);
        }
    }
    bail!("请使用以下扩展名之一：.zip、.7z、.tar、.tar.gz、.tar.bz2、.tar.xz")
}

struct Options {
    target: Option<PathBuf>,
    files: Vec<OsString>,
    level: u8,
    split: u32,
    hide: bool,
    codepage: Option<u32>,
    conflict: String,
    password_stdin: bool,
}

fn parse(verb: &str, args: &[OsString]) -> Result<Options> {
    let mut options = Options {
        target: None,
        files: vec![],
        level: 5,
        split: 0,
        hide: false,
        codepage: None,
        conflict: "rename".into(),
        password_stdin: false,
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .filter(|s| !s.is_empty())
                .context("选项缺少参数")
        };
        match arg.to_str() {
            Some("--") => {
                options.files.extend(args.cloned());
                break;
            }
            Some("--password-stdin") => options.password_stdin = true,
            Some("--level") if verb == "c" => {
                options.level = value()?
                    .to_string_lossy()
                    .parse()
                    .context("压缩级别应在 0 到 9 之间")?;
                ensure!(options.level <= 9, "压缩级别应在 0 到 9 之间");
            }
            Some("--split-mb") if verb == "c" => {
                options.split = value()?
                    .to_string_lossy()
                    .parse()
                    .context("分卷大小应为整数")?;
            }
            Some("--encrypt-names") if verb == "c" => options.hide = true,
            Some("-o") if verb == "x" => {
                ensure!(options.target.is_none(), "只能指定一个解压目录");
                options.target = Some(value()?.into());
            }
            Some("--conflict") if verb == "x" => {
                let how = value()?.to_str().context("无效的冲突处理方式")?;
                ensure!(
                    matches!(how, "rename" | "skip" | "overwrite"),
                    "请指定 rename、skip 或 overwrite"
                );
                options.conflict = how.to_owned();
            }
            Some("--codepage") if verb != "c" => {
                let n = value()?.to_string_lossy().parse().context("无效的代码页")?;
                ensure!(n > 0, "代码页必须是正整数");
                options.codepage = Some(n);
            }
            // Never echo an unrecognized argument. It may contain a password.
            Some(s) if s.starts_with('-') => bail!("不支持的选项，请用 --help 查看用法"),
            _ => options.files.push(arg.clone()),
        }
    }
    ensure!(
        !options.files.iter().any(|s| s.is_empty()),
        "文件路径不能为空"
    );
    match verb {
        "c" => ensure!(!options.files.is_empty(), "请指定要压缩的文件或目录"),
        "x" => ensure!(options.target.is_some(), "请使用 -o 指定解压目录"),
        _ => ensure!(options.files.is_empty(), "该命令只接受一个压缩包"),
    }
    Ok(options)
}

fn read_password() -> Result<String> {
    let stdin = io::stdin();
    ensure!(!stdin.is_terminal(), "请通过管道或输入重定向提供密码");
    let mut text = String::new();
    stdin
        .lock()
        .take(1027)
        .read_line(&mut text)
        .context("请提供 UTF-8 密码")?;
    let password = text.trim_end_matches(['\n', '\r']);
    ensure!(
        !password.is_empty() && password.len() <= 1024,
        "密码为空或过长"
    );
    Ok(password.to_owned())
}

fn run(verb: &str, args: &[OsString]) -> Result<()> {
    if verb == "--help" {
        writeln!(io::stdout(), "{HELP}")?;
        return Ok(());
    }
    if verb == "--version" {
        writeln!(
            io::stdout(),
            "PlumeZip {}",
            env!("CARGO_PKG_VERSION").replace('.', "")
        )?;
        return Ok(());
    }
    let file = args
        .first()
        .filter(|v| !v.is_empty())
        .context("请指定压缩包路径，或用 --help 查看用法")?;
    let archive = Path::new(file);
    let args = parse(verb, &args[1..])?;
    let runtime = Runtime::prepare()?;
    let mut engine = Engine::new(runtime.exe.clone());
    engine.codepage = args.codepage;
    if args.password_stdin {
        engine.password = Some(read_password()?);
    }
    match verb {
        "c" => {
            let sources = args
                .files
                .into_iter()
                .map(PathBuf::from)
                .collect::<Vec<_>>();
            engine.create(
                &sources,
                archive,
                archive_format(archive)?,
                args.level,
                args.split,
                args.hide,
            )?;
        }
        "x" => {
            let members = args
                .files
                .into_iter()
                .map(|name| {
                    name.into_string()
                        .map_err(|_| anyhow::anyhow!("包内路径编码无效"))
                })
                .collect::<Result<Vec<_>>>()?;
            engine.extract(
                archive,
                args.target.as_deref().context("缺少解压目录")?,
                &members,
                &args.conflict,
            )?;
        }
        "l" => {
            let items = engine.list(archive)?;
            let mut stdout = io::BufWriter::new(io::stdout().lock());
            writeln!(stdout, "type\tsize\tpacked\tmodified\tencrypted\tpath")?;
            for entry in items {
                let kind = if entry.dir { "dir" } else { "file" };
                let packed = entry.packed.map(|v| v.to_string()).unwrap_or_default();
                writeln!(
                    stdout,
                    "{kind}\t{}\t{packed}\t{}\t{}\t{}",
                    entry.size, entry.modified, entry.encrypted, entry.path
                )?;
            }
            stdout.flush()?;
        }
        "t" => engine.test(archive)?,
        _ => unreachable!(),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn gui_args_do_not_start_a_console() {
        for arg in [
            "example.zip",
            "--open",
            "--pack",
            "--smart",
            "--folder",
            "--here",
        ] {
            assert!(dispatch(&argv(&[arg])).is_none());
        }
        assert!(dispatch(&[]).is_none());
    }

    #[test]
    fn validates_options_before_processing() -> Result<()> {
        assert!(parse("x", &[]).is_err());
        assert!(parse("x", &argv(&["-o", "A", "-o", "B"])).is_err());
        assert!(parse("c", &argv(&["a", "--level", "10"])).is_err());
        assert!(parse("l", &argv(&["--encrypt-names"])).is_err());
        assert!(parse("t", &argv(&["-pNOT_ALLOWED"])).is_err());
        assert_eq!(archive_format(Path::new("archive.TAR.XZ"))?, "tar.xz");
        let x = parse("x", &argv(&["-o", "新目录", "--", "-file.txt"]))?;
        assert_eq!(x.files, argv(&["-file.txt"]));
        assert_eq!(x.conflict, "rename");
        Ok(())
    }
}
