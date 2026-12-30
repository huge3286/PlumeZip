use crate::{App, Choice, MainWindow, shell};
use slint::VecModel;
use std::rc::Rc;
impl App {
    pub fn menu(&self, w: &MainWindow, menu: &str) {
        let open = self.b.is_some();
        let edit = w.get_editable();
        let selected = w.get_count() > 0;
        let mut choices = vec![];
        let mut add = |key: &str, label: &str, hint: &str, enabled: bool| {
            choices.push(Choice {
                key: key.into(),
                label: label.into(),
                hint: hint.into(),
                disabled: !enabled,
            });
        };
        let tick = |v: bool| if v { "✓" } else { "" };
        match menu {
            "menu-0" => {
                add("open", "打开压缩包…", "Ctrl+O", true);
                add("new", "新建压缩包…", "Ctrl+N", true);
                add("window", "新建窗口", "Ctrl+Shift+N", true);
                add("all", "全部解压…", "", open);
                add("batch", "批量智能解压…", "", true);
                add("reveal", "打开所在文件夹", "", open);
                add("properties", "压缩包属性", "", open);
                add("close", "关闭压缩包", "Ctrl+W", open);
                add("quit", "退出", "Alt+F4", true);
            }
            "menu-1" | "menu-context" => {
                if menu == "menu-context" {
                    add("activate", "打开", "Enter", selected);
                    add("extract", "解压所选项…", "Ctrl+E", selected);
                }
                add("add", "添加文件…", "", edit);
                add("add-dir", "添加文件夹…", "", edit);
                add("copy", "复制文件", "Ctrl+C", selected);
                add("paste", "粘贴文件", "Ctrl+V", edit || !open);
                add("rename", "重命名…", "F2", edit && w.get_count() == 1);
                add("delete", "删除…", "Delete", edit && selected);
                add("select-all", "全选", "Ctrl+A", open);
                add("invert", "反选", "", open);
                add("none", "取消选择", "Esc", selected);
                add("properties", "属性", "", open);
            }
            "menu-2" => {
                add("find", "搜索整个压缩包", "Ctrl+F", open);
                add("clear", "清除筛选", "Esc", !w.get_query().is_empty());
            }
            "menu-3" => {
                add("sidebar", "目录树", tick(self.prefs.sidebar), true);
                add("preview", "预览窗格", tick(self.prefs.preview), true);
                add("normal", "标准行距", tick(!self.prefs.compact), true);
                add("compact", "紧凑行距", tick(self.prefs.compact), true);
                add("refresh", "刷新", "F5", open);
            }
            "menu-4" => {
                add("test", "完整性测试", "Ctrl+T", open);
                add("batch", "批量智能解压…", "", true);
                for (key, title) in [
                    ("cp-default", "文件名编码 · 自动"),
                    ("cp-936", "简体中文 GBK"),
                    ("cp-950", "繁体中文 Big5"),
                    ("cp-932", "日文 Shift-JIS"),
                    ("cp-65001", "UTF-8"),
                ] {
                    add(key, title, tick(self.cp == key[3..].parse().ok()), open);
                }
            }
            "menu-5" => {
                add("help", "快捷键", "F1", true);
                add("license", "7-Zip 许可", "", true);
                add("about", "关于 PlumeZip", "261231", true);
            }
            "menu-settings" => {
                add(
                    "system",
                    "跟随系统主题",
                    tick(self.prefs.dark.is_none()),
                    true,
                );
                add("light", "浅色", tick(self.prefs.dark == Some(false)), true);
                add("dark", "深色", tick(self.prefs.dark == Some(true)), true);
                add(
                    "auto-folder",
                    "解压后打开文件夹",
                    tick(self.prefs.open_folder),
                    true,
                );
                add("shell", "资源管理器右键菜单", tick(shell::enabled()), true);
            }
            "menu-extract" => {
                add("all", "全部解压到…", "", open);
                add("extract", "解压所选文件…", "Ctrl+E", selected);
                add("smart", "智能解压到此处", "Ctrl+Shift+S", open);
                add("here", "解压到此处", "Ctrl+Shift+C", open);
                add("folder", "解压到同名文件夹", "", open);
            }
            "menu-path" => {
                add("root", "压缩包根目录", "", open);
                add("up", "上一级", "Backspace", w.get_up_enabled());
                add("reveal", "打开所在文件夹", "", open);
            }
            _ => {}
        }
        w.set_choices(Rc::new(VecModel::from(choices)).into());
    }
}
