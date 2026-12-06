//! 扫描当前目录并维护确定性的图片浏览顺序。

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

use super::is_supported_path;

/// 一个目录内按文件名排序的图片集合及当前选择。
#[derive(Debug)]
pub(crate) struct ImageDirectory {
    pub(crate) files: Vec<PathBuf>,
    pub(crate) selected: usize,
}

impl ImageDirectory {
    /// 列出目录内受支持的图片并按浏览顺序排序。`scan` 与拖放取首张共用这条顺序，
    /// 避免两处各写一遍过滤和排序而日后分叉。
    fn collect(directory: &Path) -> Result<Vec<PathBuf>> {
        let entries = fs::read_dir(directory)
            .with_context(|| format!("无法扫描图片目录：{}", directory.display()))?;
        let mut files = Vec::new();
        for entry in entries {
            let entry =
                entry.with_context(|| format!("读取目录条目失败：{}", directory.display()))?;
            if !entry
                .file_type()
                .with_context(|| format!("读取文件类型失败：{}", entry.path().display()))?
                .is_file()
            {
                continue;
            }
            let path = entry.path();
            if is_supported_path(&path) {
                files.push(path);
            }
        }
        files.sort_by_cached_key(|path| {
            let name = path.file_name().unwrap_or_default();
            (name.to_string_lossy().to_lowercase(), name.to_os_string())
        });
        Ok(files)
    }

    /// 返回目录里第一张可浏览图片，供拖放整个文件夹时使用。空目录给出可读中文错误。
    pub(crate) fn first_image(directory: &Path) -> Result<PathBuf> {
        Self::collect(directory)?
            .into_iter()
            .next()
            .with_context(|| format!("目录里没有可浏览的图片：{}", directory.display()))
    }

    /// 扫描目录，按 Unicode 小写文件名排序，并以原始 `OsString` 打破同名大小写平局。
    pub(crate) fn scan(directory: &Path, current: &Path) -> Result<Self> {
        let files = Self::collect(directory)?;

        let current_key = path_key(current);
        // 空目录与"当前文件不见了"是两件事，混成一句会让人以为程序丢了文件。
        anyhow::ensure!(
            !files.is_empty(),
            "该目录里没有可显示的图片：{}",
            directory.display()
        );
        let selected = files
            .iter()
            .position(|path| path_key(path) == current_key)
            .with_context(|| {
                format!(
                    "当前图片已被删除、改名，或格式不再受支持：{}",
                    current.display()
                )
            })?;
        Ok(Self { files, selected })
    }

    /// 沿指定方向移动一个位置；到达目录边界时保留当前选择。
    pub(crate) fn step(&mut self, delta: isize) -> bool {
        let Some(next) = self.selected.checked_add_signed(delta) else {
            return false;
        };
        if next >= self.files.len() {
            return false;
        }
        self.selected = next;
        true
    }

    pub(crate) fn current(&self) -> &Path {
        &self.files[self.selected]
    }

    /// 当前序号（从 1 开始）与总数，供标题栏显示。空目录返回 `None`，不编造 `0/0`。
    pub(crate) fn position(&self) -> Option<(usize, usize)> {
        (!self.files.is_empty()).then(|| (self.selected + 1, self.files.len()))
    }

    /// 直接跳到给定序号，越界钳制到首尾；选择没变时返回 `false`，调用方据此避免重复调度。
    pub(crate) fn jump_to(&mut self, index: usize) -> bool {
        if self.files.is_empty() {
            return false;
        }
        let target = index.min(self.files.len() - 1);
        if target == self.selected {
            return false;
        }
        self.selected = target;
        true
    }

    /// 返回至多两个相邻项，顺序固定为下一张、上一张。
    pub(crate) fn neighbors(&self) -> Vec<PathBuf> {
        let mut neighbors = Vec::with_capacity(2);
        if self.selected + 1 < self.files.len() {
            neighbors.push(self.files[self.selected + 1].clone());
        }
        if self.selected > 0 {
            neighbors.push(self.files[self.selected - 1].clone());
        }
        neighbors
    }
}

pub(crate) fn absolute_path(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_owned())
    } else {
        Ok(std::env::current_dir()
            .context("读取当前工作目录失败")?
            .join(path))
    }
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::{ImageDirectory, absolute_path};
    use std::{
        ffi::OsString,
        fs,
        path::{Path, PathBuf},
        time::{SystemTime, UNIX_EPOCH},
    };

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::var_os("PIXSTRIDE_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            fs::create_dir_all(&root).unwrap();
            let path = root.join(format!("pixstride-nav-{unique}"));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn file(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, b"fixture").unwrap();
            path
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn scan_sorts_case_insensitively_with_stable_tie_break_and_filters_extensions() {
        let directory = TestDirectory::new();
        let z = directory.file("zeta.jpg");
        let upper = directory.file("Alpha.PNG");
        let lower = directory.file("alpha.bmp");
        directory.file("notes.txt");
        let gif = directory.file("animation.gif");

        let result = ImageDirectory::scan(&directory.0, &lower).unwrap();
        assert_eq!(result.files, vec![lower, upper, gif, z]);
    }

    #[test]
    fn navigation_stops_at_directory_edges_and_returns_neighbors() {
        let directory = TestDirectory::new();
        let a = directory.file("a.jpg");
        let b = directory.file("b.png");
        let c = directory.file("c.bmp");
        let mut result = ImageDirectory::scan(&directory.0, &b).unwrap();
        assert_eq!(result.neighbors(), vec![c.clone(), a.clone()]);
        assert!(result.step(1));
        assert_eq!(result.current(), c);
        assert!(!result.step(1));
        assert!(result.step(-1));
        assert_eq!(result.current(), b);
        assert!(result.step(-1));
        assert_eq!(result.current(), a);
        assert!(!result.step(-1));
    }

    #[test]
    fn position_and_jump_to_drive_home_end_and_page_moves() {
        let directory = TestDirectory::new();
        let names = ["n01.jpg", "n02.jpg", "n03.jpg", "n04.jpg", "n05.jpg"];
        let files: Vec<PathBuf> = names.iter().map(|name| directory.file(name)).collect();
        let mut result = ImageDirectory::scan(&directory.0, &files[2]).unwrap();
        // 序号从 1 开始，标题栏直接可显示。
        assert_eq!(result.position(), Some((3, 5)));
        assert!(result.jump_to(0));
        assert_eq!(
            (result.current(), result.position()),
            (files[0].as_path(), Some((1, 5)))
        );
        // End：越界钳制到最后一张，而不是失败或溢出。
        assert!(result.jump_to(usize::MAX));
        assert_eq!(result.position(), Some((5, 5)));
        // 位置没变时返回 false，调用方据此不重复调度一次解码。
        assert!(!result.jump_to(usize::MAX));
        // 空目录既不 panic 也不给出假序号。
        let empty = TestDirectory::new();
        let lone = empty.file("only.png");
        let mut single = ImageDirectory::scan(&empty.0, &lone).unwrap();
        assert_eq!(single.position(), Some((1, 1)));
        assert!(!single.jump_to(99));
    }

    #[test]
    fn first_image_of_a_dropped_directory_follows_the_browsing_order() {
        let directory = TestDirectory::new();
        // 乱序创建，验证返回的是排序后的第一张而不是文件系统返回的第一条。
        let second = directory.file("beta.png");
        let third = directory.file("gamma.bmp");
        directory.file("notes.txt"); // 不受支持，必须被过滤掉
        let first = directory.file("alpha.jpg");
        let picked = ImageDirectory::first_image(&directory.0).unwrap();
        assert_eq!(picked, first);
        // 与 scan 的顺序一致，避免拖放与键盘浏览给出两套顺序。
        let result = ImageDirectory::scan(&directory.0, &second).unwrap();
        assert_eq!(result.files, vec![first, second, third]);
        // 没有图片的目录要给出可读中文错误，而不是 panic 或空路径。
        let barren = TestDirectory::new();
        barren.file("readme.txt");
        let error = ImageDirectory::first_image(&barren.0).expect_err("空图片目录必须报错");
        assert!(
            format!("{error:#}").contains("没有可浏览的图片"),
            "提示应说明目录里没有图片：{error:#}"
        );
    }

    #[test]
    fn missing_selected_file_is_reported() {
        let directory = TestDirectory::new();
        directory.file("present.png");
        let error = ImageDirectory::scan(&directory.0, Path::new("missing.png"))
            .expect_err("当前文件不在目录里必须报错");
        let text = format!("{error:#}");
        assert!(
            text.contains("已被删除、改名") || text.contains("格式不再受支持"),
            "应说明是当前文件的问题而不是目录空：{text}"
        );
    }

    /// 空目录与"当前文件不见了"必须报不同的话：把前者说成后者会让人以为程序弄丢了自己的图片。
    #[test]
    fn empty_directory_is_reported_as_empty_not_as_a_lost_file() {
        let barren = TestDirectory::new();
        barren.file("notes.txt");
        barren.file("video.mp4");
        let error = ImageDirectory::scan(&barren.0, &barren.0.join("notes.txt"))
            .expect_err("没有任何图片的目录不该扫描成功");
        let text = format!("{error:#}");
        assert!(
            text.contains("没有可显示的图片"),
            "空目录要说清是没有图片：{text}"
        );
        assert!(
            !text.contains("已被删除"),
            "不该把空目录误报成文件丢失：{text}"
        );
        // 目录真的不存在时仍走原来的读目录错误，不被空态分支吞掉。
        let ghost = TestDirectory::new().0.join("never-existed");
        let other =
            ImageDirectory::scan(&ghost, &ghost.join("a.png")).expect_err("不存在的目录必须报错");
        assert!(
            format!("{other:#}").contains("无法扫描图片目录"),
            "目录不存在的提示应指向扫描失败：{other:#}"
        );
    }

    #[test]
    fn relative_open_path_becomes_absolute_without_changing_cwd() {
        let absolute = absolute_path(Path::new("folder name\u{00e9}.png")).unwrap();
        assert!(absolute.is_absolute());
        assert!(absolute.ends_with(OsString::from("folder name\u{00e9}.png")));
    }
}
