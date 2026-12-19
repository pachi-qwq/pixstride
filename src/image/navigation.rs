//! 扫描当前目录并维护确定性的图片浏览顺序。

use std::{
    cmp::Ordering,
    ffi::OsString,
    fs::{self, File},
    io::{self, Read},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context, Result};

use super::is_supported_path;
use crate::settings::{SettingsLock, user_state_dir};

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum SortKey {
    #[default]
    Name,
    Modified,
    Size,
    Extension,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SortOrder {
    pub(crate) key: SortKey,
    pub(crate) reverse: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum FolderDirection {
    Previous,
    Next,
    Parent,
}

/// 一个目录内按当前排序选项排列的图片集合及当前选择。
#[derive(Debug)]
pub(crate) struct ImageDirectory {
    pub(crate) files: Vec<PathBuf>,
    pub(crate) selected: usize,
}

/// `remove_selected` 的结果：被摘掉的条目，以及目录是否因此空了。
/// 空目录要单独说清楚——它和"当前图片被外部删除"是两件事，混起来会让人以为程序丢了文件。
#[derive(Debug)]
pub(crate) struct RemovedEntry {
    pub(crate) path: PathBuf,
    pub(crate) became_empty: bool,
}

impl ImageDirectory {
    /// 列出目录内受支持的图片并按浏览顺序排序。`scan` 与拖放取首张共用这条顺序，
    /// 避免两处各写一遍过滤和排序而日后分叉。
    fn collect(directory: &Path, order: SortOrder) -> Result<Vec<PathBuf>> {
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
        Ok(sorted(files, order))
    }

    /// 返回目录里第一张可浏览图片，供拖放整个文件夹时使用。
    #[cfg(test)]
    pub(crate) fn first_image(directory: &Path) -> Result<PathBuf> {
        Self::first_image_with_order(directory, SortOrder::default())
    }

    pub(crate) fn first_image_with_order(directory: &Path, order: SortOrder) -> Result<PathBuf> {
        Self::collect(directory, order)?
            .into_iter()
            .next()
            .with_context(|| format!("目录里没有可浏览的图片：{}", directory.display()))
    }

    /// 按默认的自然文件名顺序扫描目录。
    #[cfg(test)]
    pub(crate) fn scan(directory: &Path, current: &Path) -> Result<Self> {
        Self::scan_with_order(directory, current, SortOrder::default())
    }

    pub(crate) fn scan_with_order(
        directory: &Path,
        current: &Path,
        order: SortOrder,
    ) -> Result<Self> {
        let files = Self::collect(directory, order)?;
        anyhow::ensure!(
            !files.is_empty(),
            "该目录里没有可显示的图片：{}",
            directory.display()
        );
        let selected = find_path(&files, current).with_context(|| {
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

    /// 从浏览列表里移除当前项。返回被移除的路径，以及目录是否因此变空。
    ///
    /// 位置留给**下一张；本来就删的是最后一张就留给上一张**——这正是删除后用户该看到的：
    /// 往前翻的人删完接着看下一张，已经看到末尾的人退一张，而不是跳到目录开头。
    /// 索引在新列表里天然还是"下一张"，只有越过尾端才需要退一位。
    ///
    /// 这里只改内存里的列表，**不碰磁盘**：真正删除文件由调用方决定，两者分开才能单测。
    pub(crate) fn remove_selected(&mut self) -> Option<RemovedEntry> {
        if self.files.is_empty() || self.selected >= self.files.len() {
            return None;
        }
        let path = self.files.remove(self.selected);
        let became_empty = self.files.is_empty();
        if became_empty {
            self.selected = 0;
        } else if self.selected >= self.files.len() {
            self.selected = self.files.len() - 1;
        }
        Some(RemovedEntry { path, became_empty })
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

fn find_path(paths: &[PathBuf], current: &Path) -> Option<usize> {
    // 支持启用大小写区分的 Windows 目录，也接受命令行传入的不同大小写。
    paths.iter().position(|path| path == current).or_else(|| {
        let key = path_key(current);
        paths.iter().position(|path| path_key(path) == key)
    })
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

#[derive(Ord, PartialOrd, Eq, PartialEq)]
enum SortValue {
    Name,
    Modified(SystemTime),
    Size(u64),
    Extension(String),
}

fn sorted(files: Vec<PathBuf>, order: SortOrder) -> Vec<PathBuf> {
    let mut entries: Vec<_> = files
        .into_iter()
        .map(|path| {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            let value = match order.key {
                SortKey::Name => Some(SortValue::Name),
                SortKey::Modified => fs::metadata(&path)
                    .ok()
                    .and_then(|data| data.modified().ok())
                    .map(SortValue::Modified),
                SortKey::Size => fs::metadata(&path)
                    .ok()
                    .map(|data| SortValue::Size(data.len())),
                SortKey::Extension => Some(SortValue::Extension(
                    path.extension()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_lowercase(),
                )),
            };
            (path, name, value)
        })
        .collect();
    entries.sort_by(|left, right| {
        // 文件可能在扫描后消失，拿不到属性的条目始终排在有属性的图片之后。
        left.2.is_none().cmp(&right.2.is_none()).then_with(|| {
            let ordering = left
                .2
                .cmp(&right.2)
                .then_with(|| natural_cmp(&left.1, &right.1))
                .then_with(|| left.0.cmp(&right.0));
            if order.reverse {
                ordering.reverse()
            } else {
                ordering
            }
        })
    });
    entries.into_iter().map(|(path, _, _)| path).collect()
}

/// 按数字值比较 ASCII 数字段，其余字符按输入文本比较。调用方负责大小写折叠。
pub(crate) fn natural_cmp(left: &str, right: &str) -> Ordering {
    let (mut left, mut right) = (left.as_bytes(), right.as_bytes());
    let mut padding = Ordering::Equal;
    while let (Some(&a), Some(&b)) = (left.first(), right.first()) {
        if a.is_ascii_digit() && b.is_ascii_digit() {
            let (a_digits, a_rest) = split_digits(left);
            let (b_digits, b_rest) = split_digits(right);
            let a_value = trim_leading_zeros(a_digits);
            let b_value = trim_leading_zeros(b_digits);
            let value = a_value
                .len()
                .cmp(&b_value.len())
                .then_with(|| a_value.cmp(b_value));
            if value != Ordering::Equal {
                return value;
            }
            padding = padding.then_with(|| a_digits.len().cmp(&b_digits.len()));
            (left, right) = (a_rest, b_rest);
        } else {
            let ordering = a.cmp(&b);
            if ordering != Ordering::Equal {
                return ordering;
            }
            (left, right) = (&left[1..], &right[1..]);
        }
    }
    left.len().cmp(&right.len()).then(padding)
}

fn split_digits(bytes: &[u8]) -> (&[u8], &[u8]) {
    bytes.split_at(
        bytes
            .iter()
            .position(|byte| !byte.is_ascii_digit())
            .unwrap_or(bytes.len()),
    )
}

fn trim_leading_zeros(digits: &[u8]) -> &[u8] {
    &digits[digits
        .iter()
        .position(|&byte| byte != b'0')
        .unwrap_or(digits.len())..]
}

/// 在相邻兄弟目录中寻找可浏览的图片，继续上一目录时从末张进入。
pub(crate) fn folder_image(
    directory: &Path,
    direction: FolderDirection,
    order: SortOrder,
) -> Result<Option<PathBuf>> {
    let Some(parent) = directory.parent() else {
        return Ok(None);
    };
    if direction == FolderDirection::Parent {
        return Ok(ImageDirectory::collect(parent, order)?.into_iter().next());
    }

    let entries = fs::read_dir(parent)
        .with_context(|| format!("无法扫描上一级目录：{}", parent.display()))?;
    let mut siblings = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("无法读取目录条目：{}", parent.display()))?;
        // 仅搜索同级目录，FileType 查询不会跟随符号链接。
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            siblings.push(entry.path());
        }
    }
    let siblings = sorted(siblings, SortOrder::default());
    let Some(mut index) = find_path(&siblings, directory) else {
        return Ok(None);
    };
    let forward = direction == FolderDirection::Next;
    let delta = if forward { 1 } else { -1 };
    while let Some(next) = index
        .checked_add_signed(delta)
        .filter(|&next| next < siblings.len())
    {
        index = next;
        let mut images = match ImageDirectory::collect(&siblings[index], order) {
            Ok(images) => images,
            Err(error)
                if error.downcast_ref::<io::Error>().is_some_and(|cause| {
                    matches!(
                        cause.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                    )
                }) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        let path = if forward {
            images.into_iter().next()
        } else {
            images.pop()
        };
        if path.is_some() {
            return Ok(path);
        }
    }
    Ok(None)
}

const RECENT_LIMIT: usize = 12;
const MAX_PATH_UNITS: usize = 32_767;
const RECENT_FILE: &str = "recent-folders.dat";

#[derive(Debug, Default)]
pub(crate) struct RecentDirectories {
    entries: Vec<PathBuf>,
}

impl RecentDirectories {
    pub(crate) fn load() -> Self {
        user_state_dir()
            .and_then(|root| Self::load_from(&root.join(RECENT_FILE)).ok())
            .unwrap_or_default()
    }

    pub(crate) fn entries(&self) -> &[PathBuf] {
        &self.entries
    }

    pub(crate) fn record(&mut self, directory: &Path) -> Result<()> {
        if !directory.is_absolute() {
            return Ok(());
        }
        let Some(root) = user_state_dir() else {
            self.remember(directory);
            return Ok(());
        };
        self.record_in(directory, &root)
    }

    fn record_in(&mut self, directory: &Path, root: &Path) -> Result<()> {
        fs::create_dir_all(root).context("无法创建最近文件夹设置目录")?;
        let _lock = SettingsLock::acquire(root)?;
        let path = root.join(RECENT_FILE);
        let mut latest = Self::load_from(&path)?;
        if latest.entries.first().is_some_and(|path| path == directory) {
            *self = latest;
            return Ok(());
        }
        latest.remember(directory);
        // 以 NUL 分隔 UTF-16 路径，保留 Windows 路径的原始编码。
        let bytes: Vec<_> = latest
            .entries
            .iter()
            .flat_map(|path| path.as_os_str().encode_wide().chain([0]))
            .flat_map(u16::to_le_bytes)
            .collect();
        let temporary = root.join("recent-folders.tmp");
        let saved = fs::write(&temporary, bytes).and_then(|()| fs::rename(&temporary, &path));
        if saved.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        saved.context("无法保存最近文件夹")?;
        *self = latest;
        Ok(())
    }

    fn load_from(path: &Path) -> Result<Self> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error).context("无法读取最近文件夹"),
        };
        let mut bytes = Vec::new();
        file.take((2 * RECENT_LIMIT * (MAX_PATH_UNITS + 1)) as u64)
            .read_to_end(&mut bytes)
            .context("无法读取最近文件夹")?;
        let units: Vec<_> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        let entries = units
            .split_inclusive(|&unit| unit == 0)
            .filter_map(|record| record.strip_suffix(&[0]))
            .filter(|record| record.len() <= MAX_PATH_UNITS)
            .map(|units| PathBuf::from(OsString::from_wide(units)))
            .filter(|path| path.is_absolute())
            .take(RECENT_LIMIT)
            .collect();
        Ok(Self { entries })
    }

    fn remember(&mut self, directory: &Path) {
        let key = path_key(directory);
        self.entries.retain(|path| path_key(path) != key);
        self.entries.insert(0, directory.to_owned());
        self.entries.truncate(RECENT_LIMIT);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FolderDirection, ImageDirectory, RECENT_FILE, RECENT_LIMIT, RecentDirectories, SortKey,
        SortOrder, absolute_path, folder_image, natural_cmp,
    };
    use std::{
        ffi::OsString,
        fs,
        path::{Path, PathBuf},
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    struct TestDirectory(PathBuf);

    /// 本进程内单调递增的暂存目录序号。墙钟在 Windows 上按 100ns 甚至更粗的粒度
    /// 前进，只拿时间戳当唯一名，同一时钟 tick 里的两个线程会拿到同名目录——
    /// 2026-12-19 门禁负载 A/B 里 main 就红在 `create_dir(...).unwrap()` 的
    /// `AlreadyExists (os error 183)`（round07.log）。与 `stream::tests::root` 同口径。
    static NEXT_SCRATCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    const SCRATCH_RETRY_BUDGET: u32 = 64;

    /// 命名规则单独成函数，让「同一墙钟 tick 也必须拿到不同目录」可被逐字断言。
    fn scratch_dir_name(pid: u32, tick: u128, seq: u64) -> String {
        format!("pixstride-nav-{pid}-{tick}-{seq}")
    }

    impl TestDirectory {
        fn new() -> Self {
            let root = std::env::var_os("PIXSTRIDE_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            fs::create_dir_all(&root).unwrap();
            for _ in 0..SCRATCH_RETRY_BUDGET {
                let seq = NEXT_SCRATCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let tick = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos();
                let path = root.join(scratch_dir_name(std::process::id(), tick, seq));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("无法创建独占暂存目录 {path:?}：{error}"),
                }
            }
            panic!("暂存目录连续 {SCRATCH_RETRY_BUDGET} 次独占创建都撞到已存在路径");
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

    /// 负面对照钉旧形状：旧命名只含墙钟，同一 tick 的两次申请必然同名——
    /// 2026-12-19 门禁负载 A/B 里 main 的 `selected_image_survives_...` 就红在
    /// 这个 `AlreadyExists (os error 183)`（gate-load-ab/round07.log）。
    /// 新命名靠进程内序号，同 tick 也必须 64 个名字互不相同。
    #[test]
    fn scratch_names_are_unique_within_one_clock_tick() {
        assert_eq!(
            format!("pixstride-nav-{}", 7_777u128),
            format!("pixstride-nav-{}", 7_777u128),
            "旧规则的形状记录：同 tick 同名（这正是撞车源）"
        );
        let names: std::collections::HashSet<_> = (0..64)
            .map(|seq| scratch_dir_name(4242, 7_777, seq))
            .collect();
        assert_eq!(
            names.len(),
            64,
            "同一 pid/tick 下 64 个序号必须给出 64 个不同目录名"
        );
    }

    /// 回归闸：64 线程栅栏同刻放行 × 8 个目录独占创建。旧规则在这种撞车下偶发红
    /// （同 tick → 同名 → `create_dir(...).unwrap()` panic，round07 现场即此形状）；
    /// 序号 + 重试后必须恒绿。
    #[test]
    fn concurrent_scratch_directories_never_collide() {
        // 栅栏把 64 个线程摁在同一时刻放行，让读钟动作挤进同一个 100ns tick——
        // 散着循环时线程读钟时刻天然错开，抓不住旧命名的撞车（64×8 三轮全绿实证过）。
        let gate = std::sync::Arc::new(std::sync::Barrier::new(65));
        let handles: Vec<_> = (0..64)
            .map(|_| {
                let gate = std::sync::Arc::clone(&gate);
                std::thread::spawn(move || {
                    gate.wait();
                    std::panic::catch_unwind(|| {
                        (0..8).map(|_| TestDirectory::new()).collect::<Vec<_>>()
                    })
                })
            })
            .collect();
        gate.wait();
        let mut all: Vec<TestDirectory> = Vec::new();
        for handle in handles {
            let created = handle
                .join()
                .expect("建目录线程不应崩")
                .expect("TestDirectory 并发创建不得 panic");
            all.extend(created);
        }
        let unique: std::collections::HashSet<&PathBuf> = all.iter().map(|d| &d.0).collect();
        assert_eq!(unique.len(), all.len(), "64 个暂存目录路径不得有任何重合");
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
    fn selected_image_survives_each_sort_order_and_reverse() {
        let directory = TestDirectory::new();
        let a = directory.file("第2页.PNG");
        let b = directory.file("第10页.bmp");
        let c = directory.file("第02页.jpg");
        for (path, bytes, date) in [(&a, 2, 30), (&b, 1, 20), (&c, 3, 10)] {
            fs::write(path, vec![0; bytes]).unwrap();
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(
                    fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(date)),
                )
                .unwrap();
        }
        for (key, names) in [
            (SortKey::Name, [&c, &a, &b]),
            (SortKey::Modified, [&c, &b, &a]),
            (SortKey::Size, [&b, &a, &c]),
            (SortKey::Extension, [&b, &c, &a]),
        ] {
            for reverse in [false, true] {
                let order = SortOrder { key, reverse };
                let directory = ImageDirectory::scan_with_order(&directory.0, &b, order).unwrap();
                let mut expected = names;
                if reverse {
                    expected.reverse();
                }
                assert_eq!(directory.files.iter().collect::<Vec<_>>(), expected);
                assert_eq!(directory.current(), b);
            }
        }
        assert!(natural_cmp("第99999999999999999999页", "第100000000000000000000页").is_lt());
        assert!(natural_cmp("第2页.png", "第02页.png").is_lt());
    }

    #[test]
    fn sibling_commands_skip_empty_folders_and_enter_at_the_expected_edge() {
        let root = TestDirectory::new();
        for name in ["相册2", "相册3", "相册10", "相册11"] {
            fs::create_dir(root.0.join(name)).unwrap();
        }
        root.file("相册2/page1.png");
        let previous = root.file("相册2/page11.png");
        root.file("相册3/notes.txt");
        let current = root.file("相册10/page1.png");
        let next = root.file("相册11/page1.png");
        let parent_view = root.file("parent.png");
        let directory = current.parent().unwrap();
        let sort = SortOrder::default();
        assert_eq!(
            folder_image(directory, FolderDirection::Previous, sort).unwrap(),
            Some(previous)
        );
        assert_eq!(
            folder_image(directory, FolderDirection::Next, sort).unwrap(),
            Some(next)
        );
        assert_eq!(
            folder_image(directory, FolderDirection::Parent, sort).unwrap(),
            Some(parent_view)
        );
        assert_eq!(
            folder_image(&root.0.join("相册11"), FolderDirection::Next, sort).unwrap(),
            None
        );
    }

    #[test]
    fn recent_folders_merge_with_existing_file_and_keep_the_latest_entries() {
        let root = TestDirectory::new();
        let mut first = RecentDirectories::default();
        let mut second = RecentDirectories::default();
        let repeated = root.0.join("已读相册");
        first.record_in(&repeated, &root.0).unwrap();
        for number in 1..=RECENT_LIMIT {
            second
                .record_in(&root.0.join(format!("相册{number}")), &root.0)
                .unwrap();
        }
        first.record_in(&root.0.join("相册1"), &root.0).unwrap();
        let result = RecentDirectories::load_from(&root.0.join(RECENT_FILE)).unwrap();
        assert_eq!(result.entries().len(), RECENT_LIMIT);
        assert_eq!(result.entries()[0], root.0.join("相册1"));
        assert_eq!(
            result.entries()[1],
            root.0.join(format!("相册{RECENT_LIMIT}"))
        );
        assert!(!result.entries().contains(&repeated));
        assert_eq!(result.entries(), first.entries());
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

    /// 构造一个纯内存目录：`remove_selected` 只动列表，因此这些用例**不删任何文件**，
    /// 也就不需要真实磁盘（真实回收站通路另有一个 `#[ignore]` 的用例）。
    fn listing(names: &[&str], selected: usize) -> ImageDirectory {
        ImageDirectory {
            files: names.iter().map(PathBuf::from).collect(),
            selected,
        }
    }

    /// 删中间、删首、删尾、删唯一一张：四种位置各自的落点都不同，必须逐个钉住。
    /// 这是"删除后该看到哪张"的全部语义，也是不许跳回目录开头的具体说法。
    #[test]
    fn removing_the_current_entry_hands_the_position_to_the_next_or_the_previous() {
        // 删中间 → 下一张顶上（索引不变，但因为少了一个，语义自动后移）。
        let mut directory = listing(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"], 1);
        let removed = directory.remove_selected().expect("有四项且选中合法");
        assert_eq!(removed.path, PathBuf::from("b.jpg"), "摘掉的必须是当前那张");
        assert!(!removed.became_empty);
        assert_eq!(directory.files.len(), 3);
        assert_eq!(
            directory.current(),
            Path::new("c.jpg"),
            "删中间之后应停在下一张"
        );
        assert_eq!(directory.position(), Some((2, 3)), "序号与总数都得跟着走");

        // 删最后一张 → 退回上一张，而不是越界或跳到开头。
        let mut directory = listing(&["a.jpg", "b.jpg", "c.jpg"], 2);
        let removed = directory.remove_selected().expect("三项且选中末项");
        assert_eq!(removed.path, PathBuf::from("c.jpg"));
        assert_eq!(
            directory.current(),
            Path::new("b.jpg"),
            "删末尾那张之后应停在上一张"
        );
        assert_eq!(directory.position(), Some((2, 2)));

        // 删第一张 → 第二张顶到位置 0。
        let mut directory = listing(&["a.jpg", "b.jpg"], 0);
        directory.remove_selected().expect("两项且选中首项");
        assert_eq!(directory.current(), Path::new("b.jpg"));
        assert_eq!(directory.position(), Some((1, 1)));

        // 删唯一一张 → 空目录，selected 归零，became_empty 为真（调用方据此走"目录已空"分支）。
        let mut directory = listing(&["only.jpg"], 0);
        let removed = directory.remove_selected().expect("一项");
        assert!(removed.became_empty, "删掉最后一张必须报告目录变空");
        assert_eq!(removed.path, PathBuf::from("only.jpg"));
        assert!(directory.files.is_empty());
        assert_eq!(directory.selected, 0, "空列表里索引只能归零");
        assert_eq!(directory.position(), None, "空目录不编造 0/0");
    }

    /// 两种"没有可删的"必须返回 `None` 而不是 panic 或误报：空列表、索引越界。
    #[test]
    fn removing_from_an_empty_or_inconsistent_listing_is_refused_not_panicking() {
        let mut empty = listing(&[], 0);
        assert!(empty.remove_selected().is_none(), "空列表里没有可删的条目");
        assert!(empty.files.is_empty());

        // 越界选中是外部改坏的状态（正常路径不会产生）；这里宁可拒绝，也不能索引 panic。
        let mut stale = listing(&["a.jpg"], 5);
        assert!(
            stale.remove_selected().is_none(),
            "索引越界时必须拒绝，而不是替用户删一张"
        );
        assert_eq!(stale.files.len(), 1, "拒绝之后列表一字未动");
    }

    /// 预加载必须跟着新位置走：删掉当前张之后，邻居是相对**新**位置算的。
    /// 否则用户删一张会立刻把刚成为当前张的图再解一遍码。
    #[test]
    fn neighbors_follow_the_position_after_a_removal() {
        let mut directory = listing(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"], 1);
        directory.remove_selected().expect("删 b.jpg");
        // 现在 current = c.jpg（索引 1），邻居应是 d.jpg 与 b? 不，b 已被摘走 → d 与 a。
        assert_eq!(directory.current(), Path::new("c.jpg"));
        let neighbors = directory
            .neighbors()
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(neighbors, vec!["d.jpg".to_string(), "a.jpg".to_string()],);
        // 被摘走的那张不得再出现在任何邻居里。
        assert!(
            !neighbors.iter().any(|name| name == "b.jpg"),
            "已删除的条目还在邻居列表中：{neighbors:?}"
        );
    }
}
