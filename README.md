<div align="center">
  <img src="assets/logo.svg" alt="" width="82">
  <h1>PlumeZip · 羽匣</h1>
  <p>轻量的 Windows 压缩工具，打开即用，关闭即退出。</p>
  <p><a href="https://github.com/huge3286/PlumeZip/releases">下载 Windows x64 绿色版</a> · <a href="#benchmark">Benchmark</a> · <a href="docs/benchmark.md">复测方法</a> · <a href="LICENSE">GPLv3</a></p>
</div>

![PlumeZip 261231 浏览压缩包并预览图标](docs/main.png)

## 261231

Rust + Slint 桌面应用，使用软件渲染。单文件启动，无广告、自动更新、联网检查或后台常驻服务。无需另装 7-Zip 或 WebView2。

- **浏览**　按文件夹查看，按名称、大小和日期排序，全包搜索，多选与反选。支持只读打开嵌套包、图片和文本预览，以及手动切换文件名编码。
- **解压**　支持 ZIP、7Z、RAR、TAR、压缩 TAR、ISO 等。可以解压到当前目录、同名文件夹或指定位置。智能解压遇到多个顶层项目时自动建文件夹。支持批量智能解压。
- **新建**　支持 ZIP、7Z、TAR、TAR.GZ、TAR.BZ2 和 TAR.XZ。ZIP 与 7Z 可加密和分卷，7Z 可隐藏文件名。
- **编辑**　未分卷的 ZIP、7Z 和 TAR 支持添加、删除和重命名。编辑时先操作副本，检查后再替换原包。
- **桌面**　可选择浅色、深色或跟随系统。可拖入文件，拖出包内项目，也可用 Ctrl+C 和 Ctrl+V 在窗口与资源管理器之间传递文件。
- **右键菜单**　在设置中自行启用或移除。Windows 11 下使用“显示更多选项”。仅写当前用户的菜单，不替换默认打开方式。

<details><summary>查看启动页、深色主题和对话框</summary>

![主窗口](docs/home.png)
![深色模式](docs/dark.png)
![新建压缩包](docs/pack.png)
![解压选项](docs/extract.png)

以上为 Slint 软件渲染器生成的应用界面截图，示例文件用于展示操作，截图不含系统标题栏。
</details>

## Benchmark

使用同一台 Windows 电脑、同一批合成数据测试三个命令行程序。脚本在每轮计时后校验全部输出的相对路径和 SHA-256，随后清理临时数据。

[测试方法](docs/benchmark.md) · [可复现脚本](scripts/benchmark.py)

## 快捷键

| 操作 | 快捷键 | 操作 | 快捷键 |
| --- | --- | --- | --- |
| 打开 / 新建 | Ctrl+O / Ctrl+N | 解压 / 测试 | Ctrl+E / Ctrl+T |
| 全包搜索 | Ctrl+F | 智能解压 | Ctrl+Shift+S |
| 返回上一级 | Backspace | 解压到此处 | Ctrl+Shift+C |
| 后退 / 前进 | Alt+← / Alt+→ | 重命名 / 刷新 | F2 / F5 |
| 关闭当前压缩包 | Ctrl+W | 新窗口 | Ctrl+Shift+N |

## 命令行

```powershell
.\PlumeZip.exe c photos.zip .\photos
.\PlumeZip.exe c backup.7z .\docs .\photos --level 5 --split-mb 100
.\PlumeZip.exe l photos.zip
.\PlumeZip.exe t photos.zip
.\PlumeZip.exe x photos.zip -o .\out --conflict rename
.\PlumeZip.exe x photos.zip -o .\selected "photos/a.jpg"
```

自动化脚本请等待进程退出并检查退出码。PowerShell 可通过 `Start-Process -Wait -PassThru` 等待 GUI 子系统程序。使用 `--help` 查看全部参数。密码可从标准输入读入一行 UTF-8 文本，参数为 `--password-stdin`。

## 使用须知

- 默认自动重命名以保留同名文件。手动选择覆盖仅对本次解压有效。解压先在目标卷暂存和核对条目，最后移动到目标目录。取消时已经保存到目标位置的文件可能保留。请预留足够空间。
- 拒绝路径越界、Windows 设备名、符号链接、重解析点以及 Windows 无法区分的重名项。不要将未知来源文件作为可信程序运行。
- ZIP 新密码限可打印 ASCII 字符。中文密码请选 7Z。所有分卷放在一起，从首卷 `.001` 打开。RAR 仅支持读取。固实包中单独提取一个文件可能需要解码前面的数据。
- 为限制开销，自动预览仅处理不超过 32 MiB 的候选文件，文本最多读取 64 KiB。预览与复制在临时目录解出副本，请在关闭窗口前粘贴。临时引擎和导出缓存随程序正常退出清理。
- 偏好设置保存在 `%LOCALAPPDATA%\PlumeZip\preferences.toml`，不保存密码。移动或删除 EXE 前，请先在设置中移除已启用的右键菜单。

## 本地构建

需要 Windows x64、Rust stable MSVC 1.95+、Visual Studio C++ 构建工具和 Windows SDK。首次构建需要网络以获取依赖。PowerShell 脚本下载官方 7-Zip 26.07，核对 SHA-256 并解包到本地 `vendor`。不会安装 7-Zip。

```powershell
.\scripts\prepare.ps1
cargo build --release --locked
cargo test --release --locked
python .\scripts\benchmark.py --quick --plume .\target\release\PlumeZip.exe --seven .\vendor\7z.exe
```

产物在 `target\release\PlumeZip.exe`。Python 3.12+ 仅用于性能测试。Windows CI 会构建 EXE，运行单元测试、集成测试与小样本命令行校验。

## 开源许可

PlumeZip 的原创代码采用 [GPL-3.0-only](LICENSE)，界面使用 [Slint](https://slint.dev/) 的 GPLv3 选项。压缩由独立进程调用未修改的 [7-Zip 26.07](https://github.com/ip7z/7zip/releases/tag/26.07)，版权归 Igor Pavlov 及相应贡献者所有。随程序分发的 7z.exe 和 7z.dll 适用其各自的 LGPL、BSD 与 unRAR 限制，详见 [7-Zip 许可](docs/7zip-LICENSE.txt) 和[对应源代码](https://github.com/ip7z/7zip/releases/download/26.07/7z2607-src.7z)。Bandizip 仅作为测评对照，不打包分发。
