use crate::{Item, MainWindow};
use plumezip::engine::Entry;
use slint::{Model, VecModel};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
};

pub fn leaf(s: &str) -> &str {
    s.rsplit('/').next().unwrap_or(s)
}
pub fn parent(s: &str) -> &str {
    s.rsplit_once('/').map_or("", |p| p.0)
}
pub fn file_name(p: &Path) -> String {
    p.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
pub fn ext(s: &str) -> String {
    s.rsplit_once('.')
        .map_or_else(String::new, |x| x.1.to_ascii_lowercase())
}
pub const FORMATS: &[&str] = &[
    "zip", "zipx", "7z", "rar", "tar", "gz", "tgz", "bz2", "tbz2", "tbz", "xz", "txz", "zst",
    "tzst", "cab", "iso", "wim", "lzma", "cpio", "jar", "apk", "001", "arj", "dmg", "lzh", "xar",
    "vhd", "vhdx", "rpm", "deb", "chm", "msi", "esd", "epub", "cbz", "cbr", "z",
];
pub fn archive(s: &str) -> bool {
    FORMATS.contains(&ext(s).as_str())
}
pub fn is_pic(s: &str) -> bool {
    matches!(
        ext(s).as_str(),
        "jpg" | "jpeg" | "webp" | "png" | "ico" | "gif" | "bmp"
    )
}
pub fn bytes(n: u64) -> String {
    let mut v = n as f64;
    for u in ["B", "KB", "MB", "GB", "TB", "PB"] {
        if v < 1024. {
            return if u == "B" {
                format!("{n} B")
            } else {
                format!("{v:.2} {u}")
            };
        }
        v /= 1024.;
    }
    format!("{v:.2} EB")
}
pub fn same_name(file: &Path) -> PathBuf {
    let mut name = file_name(file);
    if name.ends_with(".001") {
        name.truncate(name.len() - 4);
    }
    if let Some((base, _)) = name.rsplit_once('.') {
        name = base.to_owned();
    }
    if name.to_ascii_lowercase().ends_with(".tar") {
        name.truncate(name.len() - 4);
    }
    if name.to_ascii_lowercase().ends_with(".part1") {
        name.truncate(name.len() - 6);
    }
    if name.trim_matches(['.', ' ']).is_empty() || name.ends_with(['.', ' ']) {
        name = "解压文件".into();
    }
    file.with_file_name(name)
}
fn to_item(e: &Entry) -> Item {
    Item {
        name: leaf(&e.path).into(),
        detail: e.path.as_str().into(),
        kind: if e.dir {
            0
        } else if is_pic(&e.path) {
            1
        } else if archive(&e.path) {
            2
        } else {
            3
        },
        size: if e.dir {
            Default::default()
        } else {
            bytes(e.size).into()
        },
        packed: if e.dir {
            Default::default()
        } else {
            e.packed.map_or_else(|| "—".into(), |n| bytes(n).into())
        },
        modified: e
            .modified
            .get(..16)
            .unwrap_or(&e.modified)
            .replace('-', "/")
            .into(),
        locked: e.encrypted,
        ..Default::default()
    }
}
pub struct Index {
    pub entries: Vec<Entry>,
    dirs: BTreeMap<String, Vec<usize>>,
    pub raw_size: u64,
}
impl Index {
    pub fn new(mut entries: Vec<Entry>) -> Self {
        let mut known: HashSet<_> = entries
            .iter()
            .filter(|e| e.dir)
            .map(|e| e.path.to_owned())
            .collect();
        let mut raw_size = 0u64;
        for i in 0..entries.len() {
            raw_size = raw_size.saturating_add(entries[i].size);
            let mut path = parent(&entries[i].path).to_string();
            while !path.is_empty() && known.insert(path.clone()) {
                entries.push(Entry {
                    path: path.clone(),
                    dir: true,
                    size: 0,
                    packed: None,
                    encrypted: false,
                    modified: String::new(),
                    crc: String::new(),
                    method: String::new(),
                });
                path.truncate(parent(&path).len());
            }
        }
        let mut dirs = BTreeMap::<String, Vec<usize>>::new();
        dirs.entry(String::new()).or_default();
        for (i, e) in entries.iter().enumerate() {
            if e.dir {
                dirs.entry(e.path.clone()).or_default();
            }
            dirs.entry(parent(&e.path).to_owned()).or_default().push(i);
        }
        for kids in dirs.values_mut() {
            kids.sort_unstable_by(|&a, &b| entries[a].path.cmp(&entries[b].path));
        }
        Self {
            entries,
            dirs,
            raw_size,
        }
    }
    pub fn smart(&self, file: &Path) -> PathBuf {
        if self.dirs[""].len() == 1 {
            file.parent().unwrap_or(Path::new(".")).to_owned()
        } else {
            same_name(file)
        }
    }
}
pub struct Browser {
    pub file: PathBuf,
    pub index: Index,
    pub at: String,
    pub nested: bool,
    pub selected: BTreeSet<usize>,
    pub visible: Vec<usize>,
    pub tree_paths: Vec<String>,
    pub past: Vec<String>,
    pub future: Vec<String>,
    pub expanded: HashSet<String>,
    pub column: i32,
    pub reverse: bool,
    anchor: usize,
    pub cursor: usize,
    pub rows: Rc<VecModel<Item>>,
}
impl Browser {
    pub fn new(file: PathBuf, index: Index) -> Self {
        Self {
            file,
            index,
            at: String::new(),
            nested: false,
            visible: vec![],
            tree_paths: vec![],
            selected: Default::default(),
            past: vec![],
            future: vec![],
            expanded: HashSet::from([String::new()]),
            column: 0,
            reverse: false,
            anchor: 0,
            cursor: 0,
            rows: Rc::new(VecModel::default()),
        }
    }
    pub fn editable(&self) -> bool {
        matches!(ext(&file_name(&self.file)).as_str(), "zip" | "7z" | "tar")
    }
    pub fn entry(&self, i: usize) -> &Entry {
        &self.index.entries[self.visible[i]]
    }
    pub fn names(&self) -> Vec<String> {
        self.selected
            .iter()
            .map(|&i| self.entry(i).path.clone())
            .collect()
    }
    pub fn chosen(&self) -> Option<&Entry> {
        (self.selected.len() == 1).then(|| self.entry(*self.selected.first().unwrap()))
    }
    pub fn navigate(&mut self, w: &MainWindow, mut to: String, record: bool) {
        while !self.index.dirs.contains_key(&to) {
            to.truncate(parent(&to).len());
        }
        if record && self.at != to {
            self.past.push(self.at.clone());
            self.future.clear();
        }
        self.at = to;
        let mut p = self.at.as_str();
        loop {
            self.expanded.insert(p.to_string());
            if p.is_empty() {
                break;
            }
            p = parent(p);
        }
        w.set_query("".into());
        w.invoke_unsearch();
        self.refresh(w);
    }
    pub fn history(&mut self, w: &MainWindow, back: bool) {
        let (src, dst) = if back {
            (&mut self.past, &mut self.future)
        } else {
            (&mut self.future, &mut self.past)
        };
        if let Some(to) = src.pop() {
            dst.push(self.at.clone());
            self.navigate(w, to, false);
        }
    }
    pub fn tree(&mut self, w: &MainWindow) {
        let mut todo = vec![(String::new(), 0)];
        self.tree_paths.clear();
        let mut rows = Vec::new();
        while let Some((path, depth)) = todo.pop() {
            let expanded = self.expanded.contains(&path);
            let mut children = false;
            for &i in self.index.dirs[&path].iter().rev() {
                let e = &self.index.entries[i];
                if e.dir {
                    children = true;
                    if expanded {
                        todo.push((e.path.clone(), depth + 1));
                    } else {
                        break;
                    }
                }
            }
            rows.push(Item {
                name: if depth == 0 {
                    file_name(&self.file).into()
                } else {
                    leaf(&path).into()
                },
                kind: if depth == 0 { 2 } else { 0 },
                depth,
                expanded,
                children,
                selected: path == self.at,
                ..Default::default()
            });
            self.tree_paths.push(path);
        }
        w.set_folders(Rc::new(VecModel::from(rows)).into());
    }
    pub fn refresh(&mut self, w: &MainWindow) {
        let filter = w.get_query().trim().to_lowercase();
        let all = &self.index.entries;
        self.visible = if filter.is_empty() {
            self.index.dirs[&self.at].clone()
        } else {
            all.iter()
                .enumerate()
                .filter(|(_, e)| leaf(&e.path).to_lowercase().contains(&filter))
                .map(|(i, _)| i)
                .collect()
        };
        self.visible.sort_unstable_by(|&a, &b| {
            let (a, b) = (&all[a], &all[b]);
            if a.dir != b.dir {
                return b.dir.cmp(&a.dir);
            }
            let ord = match self.column {
                1 => a.size.cmp(&b.size),
                2 => a.packed.cmp(&b.packed),
                3 => a.modified.cmp(&b.modified),
                _ => std::cmp::Ordering::Equal,
            }
            .then_with(|| leaf(&a.path).cmp(leaf(&b.path)))
            .then_with(|| a.path.cmp(&b.path));
            if self.reverse { ord.reverse() } else { ord }
        });
        w.set_location(self.at.replace('/', "  ›  ").into());
        w.set_back_enabled(!self.past.is_empty());
        w.set_forward_enabled(!self.future.is_empty());
        w.set_up_enabled(self.nested || !self.at.is_empty() || !filter.is_empty());
        w.set_sort_column(self.column);
        w.set_reverse(self.reverse);
        self.tree(w);
        self.selected.clear();
        self.anchor = 0;
        self.cursor = 0;
        self.rows = Rc::new(VecModel::from(
            self.visible
                .iter()
                .map(|&i| to_item(&self.index.entries[i]))
                .collect::<Vec<_>>(),
        ));
        w.set_items(self.rows.clone().into());
        w.invoke_jump(0);
        self.status(w);
    }
    pub fn status(&self, w: &MainWindow) {
        let folders = self
            .visible
            .iter()
            .take_while(|&&i| self.index.entries[i].dir)
            .count();
        let mut s = format!(
            "{folders} 个文件夹     {} 个文件",
            self.visible.len() - folders
        );
        if !self.selected.is_empty() {
            let size = self
                .selected
                .iter()
                .fold(0u64, |acc, &i| acc.saturating_add(self.entry(i).size));
            s.push_str(&format!("     |     已选择 {} 项", self.selected.len()));
            if size > 0 {
                s.push_str(&format!("   {}", bytes(size)));
            }
        }
        w.set_status(s.into());
        w.set_count(self.selected.len() as i32);
        w.set_focus_row(self.chosen().map(to_item).unwrap_or_default());
        if let Some(e) = self.chosen() {
            w.set_format(if e.dir {
                "文件夹".into()
            } else if is_pic(&e.path) {
                format!("{} 图像", ext(&e.path).to_uppercase()).into()
            } else {
                format!("{} 文件", ext(&e.path).to_uppercase()).into()
            });
        }
    }
    pub fn select(&mut self, w: &MainWindow, i: usize, ctrl: bool, shift: bool, context: bool) {
        if i >= self.visible.len() {
            return;
        }
        if context && self.selected.contains(&i) {
            return;
        }
        self.cursor = i;
        let mut next = if ctrl {
            self.selected.clone()
        } else {
            BTreeSet::new()
        };
        if shift {
            next.extend(self.anchor.min(i)..=self.anchor.max(i));
        } else {
            self.anchor = i;
            if !next.insert(i) {
                next.remove(&i);
            }
        }
        self.set_selected(w, next);
    }
    pub fn set_selected(&mut self, w: &MainWindow, next: BTreeSet<usize>) {
        for &row in self.selected.symmetric_difference(&next) {
            if let Some(mut x) = self.rows.row_data(row) {
                x.selected = next.contains(&row);
                self.rows.set_row_data(row, x);
            }
        }
        self.selected = next;
        self.status(w);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn item(p: &str) -> Entry {
        Entry {
            path: p.to_string(),
            dir: false,
            size: 10,
            packed: Some(4),
            modified: String::new(),
            method: "Deflate".into(),
            encrypted: false,
            crc: String::new(),
        }
    }
    #[test]
    fn implicit_folders_and_smart() {
        let file = Path::new(r"C:\test\中文.tar.gz");
        let a = Index::new(vec![item("folder/a/a"), item("folder/b")]);
        assert_eq!(a.entries.len(), 4);
        assert_eq!(a.smart(file), file.parent().unwrap());
        let b = Index::new(vec![item("a"), item("b")]);
        assert_eq!(b.smart(file), PathBuf::from(r"C:\test\中文"));
        assert_eq!(same_name(Path::new("t.7z.001")), PathBuf::from("t"));
    }
}
