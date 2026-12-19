//! ZIP 和 CBZ 只索引支持的图片，按需将单页解包为现有加载器可读取的文件。

use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use flate2::bufread::DeflateDecoder;
use rawzip::{
    CompressionMethod, FileReader, RECOMMENDED_BUFFER_SIZE, ZipArchive, ZipArchiveEntryWayfinder,
};

use super::{
    ARCHIVE_EXTENSIONS, DecodeCancelled, SOURCE_SHARE_MODE, check_decode_current,
    is_supported_path, navigation::natural_cmp,
};

const MAX_ENTRIES: u64 = 20_000;
const MAX_NAME_BYTES: usize = 4 * 1024 * 1024;
const MAX_PAGE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_STAGED_PAGES: usize = 8;
static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

pub(crate) fn is_archive_path(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        ARCHIVE_EXTENSIONS
            .iter()
            .any(|archive| ext.eq_ignore_ascii_case(archive))
    })
}

/// 中央目录的显示名与验证长度。解包时始终使用独立的页编号和已验证后缀。
#[derive(Debug)]
pub(crate) struct ArchiveEntry {
    pub(crate) name: String,
    pub(crate) size: u64,
    extension: String,
    method: CompressionMethod,
    wayfinder: ZipArchiveEntryWayfinder,
}

/// 归档句柄拒绝就地写入，确保正在读取的中央目录与压缩数据来自同一版本。
#[derive(Clone)]
pub(crate) struct ArchiveReader(Arc<Archive>);

struct Archive {
    source: PathBuf,
    zip: ZipArchive<FileReader>,
    entries: Vec<ArchiveEntry>,
    staging: Mutex<Staging>,
}

#[derive(Default)]
struct Staging {
    directory: Option<Arc<StagingDirectory>>,
    files: Vec<StagedSlot>,
    next_name: u64,
}

struct StagedSlot {
    index: usize,
    path: PathBuf,
    lease: Weak<StagedFile>,
}

/// 加载器仍访问文件时，调用方须保留页租约。最后一份租约释放时清理页文件。
#[derive(Clone, Debug)]
pub(crate) struct StagedPage(Arc<StagedFile>);

#[derive(Debug)]
struct StagedFile {
    path: PathBuf,
    _directory: Arc<StagingDirectory>,
}

#[derive(Debug)]
struct StagingDirectory(PathBuf);

impl std::fmt::Debug for ArchiveReader {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ArchiveReader")
            .field("source", &self.source())
            .field("pages", &self.entries().len())
            .finish()
    }
}

impl ArchiveReader {
    pub(crate) fn open(path: &Path, is_current: impl Fn() -> bool) -> Result<Self> {
        check_decode_current(&is_current)?;
        ensure!(is_archive_path(path), "压缩包格式应为 ZIP 或 CBZ");
        let attrs = fs::metadata(path).context("无法读取压缩包属性")?;
        ensure!(attrs.is_file(), "选择的压缩包不是普通文件");
        crate::large::cache::check_local_attributes(attrs.file_attributes())?;

        let file = OpenOptions::new()
            .read(true)
            .share_mode(SOURCE_SHARE_MODE)
            .open(path)
            .context("无法打开压缩包")?;
        let mut buffer = vec![0; RECOMMENDED_BUFFER_SIZE];
        let zip = ZipArchive::from_file(file, &mut buffer).context("无法读取 ZIP 中央目录")?;
        let entries = index(&zip, &mut buffer, &is_current)?;
        Ok(Self(Arc::new(Archive {
            source: path.to_owned(),
            zip,
            entries,
            staging: Mutex::new(Staging::default()),
        })))
    }

    pub(crate) fn source(&self) -> &Path {
        &self.0.source
    }

    pub(crate) fn entries(&self) -> &[ArchiveEntry] {
        &self.0.entries
    }

    pub(crate) fn stage(&self, index: usize, is_current: impl Fn() -> bool) -> Result<StagedPage> {
        check_decode_current(&is_current)?;
        let entry = self.0.entries.get(index).context("压缩包页码超出范围")?;
        ensure!(entry.size <= MAX_PAGE_BYTES, "压缩包单页超过 128 MiB");
        // 允许不可压缩页面的 DEFLATE 开销，同时限制单页读取的压缩流长度。
        ensure!(
            entry.wayfinder.compressed_size_hint() <= MAX_PAGE_BYTES + MAX_PAGE_BYTES / 100,
            "压缩包单页的压缩数据过大"
        );

        // 给每个待查看的页面生成文件名。页面还在使用时直接返回现有租约。
        let mut staging = self.0.staging.lock().unwrap_or_else(|e| e.into_inner());
        check_decode_current(&is_current)?;
        for slot in &staging.files {
            if slot.index == index {
                if let Some(lease) = slot.lease.upgrade() {
                    return Ok(StagedPage(lease));
                }
            }
        }
        staging.files.retain(|slot| {
            slot.lease.strong_count() > 0
                || fs::remove_file(&slot.path)
                    .is_err_and(|error| error.kind() != io::ErrorKind::NotFound)
        });
        ensure!(
            staging.files.len() < MAX_STAGED_PAGES,
            "仍有其他压缩包页面正在读取，稍后重试"
        );
        let directory = match &staging.directory {
            Some(directory) => Arc::clone(directory),
            None => {
                let directory = Arc::new(StagingDirectory::new()?);
                staging.directory = Some(Arc::clone(&directory));
                directory
            }
        };

        let path = directory
            .0
            .join(format!("{}.{}", staging.next_name, entry.extension));
        staging.next_name += 1;
        let local = self
            .0
            .zip
            .get_entry(entry.wayfinder)
            .context("无法定位压缩包页面")?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .context("无法创建压缩包预览文件")?;
        let lease = Arc::new(StagedFile {
            path: path.clone(),
            _directory: directory,
        });
        let compressed = CurrentReader {
            inner: local.reader(),
            is_current: &is_current,
        };
        let saved = match entry.method {
            CompressionMethod::STORE => copy_exact(
                local.verifying_reader(compressed),
                file,
                entry.size,
                &is_current,
            ),
            CompressionMethod::DEFLATE => {
                let inflated = DeflateDecoder::new(BufReader::new(compressed));
                copy_exact(
                    local.verifying_reader(inflated),
                    file,
                    entry.size,
                    &is_current,
                )
            }
            _ => unreachable!("索引只接收 Stored 和 Deflate"),
        };
        staging.files.push(StagedSlot {
            index,
            path,
            lease: Arc::downgrade(&lease),
        });
        saved.with_context(|| format!("无法读取压缩包页面 {}", entry.name))?;
        Ok(StagedPage(lease))
    }
}

impl StagedPage {
    pub(crate) fn path(&self) -> &Path {
        &self.0.path
    }
}

impl StagingDirectory {
    fn new() -> Result<Self> {
        let root = std::env::temp_dir();
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = root.join(format!(
            "pixstride-archive-{}-{started}-{seq}",
            std::process::id()
        ));
        fs::create_dir(&path).context("无法创建压缩包预览目录")?;
        Ok(Self(path))
    }
}

impl Drop for StagingDirectory {
    fn drop(&mut self) {
        // 目录由本实例独占创建，只有合成的页名，不会解包目录与链接。
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn index(
    zip: &ZipArchive<FileReader>,
    buffer: &mut [u8],
    is_current: &impl Fn() -> bool,
) -> Result<Vec<ArchiveEntry>> {
    let expected = zip.entries_hint();
    ensure!(expected <= MAX_ENTRIES, "压缩包条目超过 20,000 个");
    let mut entries = Vec::new();
    let mut ranges = Vec::new();
    let mut total_name_bytes = 0;
    let mut scanned = 0;
    let mut records = zip.entries(buffer);
    while let Some(record) = records.next_entry().context("无法读取 ZIP 中央目录条目")? {
        check_decode_current(is_current)?;
        scanned += 1;
        ensure!(scanned <= expected, "压缩包条目数量与目录记录不符");
        let method = record.compression_method();
        if record.is_dir()
            || record.mode().is_symlink()
            || record.flags().is_encrypted()
            || record.flags().has_strong_encryption()
            || !matches!(
                method,
                CompressionMethod::STORE | CompressionMethod::DEFLATE
            )
        {
            continue;
        }
        let raw_path = record.file_path();
        let decoded = String::from_utf8_lossy(raw_path.as_ref());
        let Some(name) = member_name(&decoded) else {
            continue;
        };
        total_name_bytes += name.len();
        ensure!(
            total_name_bytes <= MAX_NAME_BYTES,
            "压缩包页面名称合计超过 4 MiB"
        );
        let extension = Path::new(&name)
            .extension()
            .unwrap()
            .to_string_lossy()
            .to_ascii_lowercase();
        let wayfinder = record.wayfinder();
        let local = zip.get_entry(wayfinder).context("压缩包页面本地头损坏")?;
        let (_, end) = local.compressed_data_range();
        ensure!(end <= zip.directory_offset(), "压缩包页面数据超出压缩区");
        ranges.push((record.local_header_offset(), end));
        let lower_name = name.to_lowercase();
        entries.push((
            lower_name,
            scanned,
            ArchiveEntry {
                name,
                extension,
                method,
                size: record.uncompressed_size_hint(),
                wayfinder,
            },
        ));
    }
    ensure!(scanned == expected, "压缩包条目数量与目录记录不符");
    ranges.sort_unstable();
    ensure!(
        ranges.windows(2).all(|pair| pair[0].1 <= pair[1].0),
        "压缩包页面数据彼此重叠"
    );
    ensure!(
        !entries.is_empty(),
        "压缩包没有可浏览的图片（支持未加密的 Stored 和 Deflate）"
    );
    entries.sort_unstable_by(|a, b| {
        natural_cmp(&a.0, &b.0)
            .then_with(|| a.2.name.cmp(&b.2.name))
            .then_with(|| a.1.cmp(&b.1))
    });
    check_decode_current(is_current)?;
    Ok(entries.into_iter().map(|(_, _, entry)| entry).collect())
}

fn member_name(value: &str) -> Option<String> {
    if value.contains([':', '\0']) {
        return None;
    }
    let name = value.replace('\\', "/");
    if name
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return None;
    }
    let image = Path::new(&name).file_name().map(Path::new)?;
    is_supported_path(image).then_some(name)
}

/// 压缩流也检查代际，避免一串无输出的 DEFLATE 块拖住已取消的请求。
struct CurrentReader<R, F> {
    inner: R,
    is_current: F,
}

impl<R: Read, F: Fn() -> bool> Read for CurrentReader<R, F> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if !(self.is_current)() {
            return Err(io::Error::other(DecodeCancelled));
        }
        self.inner.read(output)
    }
}

fn copy_exact(
    reader: impl Read,
    mut file: File,
    expected: u64,
    is_current: &impl Fn() -> bool,
) -> Result<()> {
    // 多读一个字节，让验证器能发现压缩流比中央目录声明的长度更长。
    let mut bounded = reader.take(expected + 1);
    let mut buffer = [0u8; 16 * 1024];
    let mut copied = 0u64;
    loop {
        check_decode_current(is_current)?;
        let read = bounded.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])?;
        copied += read as u64;
    }
    ensure!(copied == expected, "压缩包页面长度与目录记录不符");
    Ok(())
}

/// 1.0 验收补充用例：目录审计、资源上限、异形成员形状与跨包切换（独立文件，不动既有断言）。
#[cfg(test)]
#[path = "archive_limits_tests.rs"]
mod limits_tests;

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;
    use crate::image::{ComMta, gif_tests::Directory, orientation_tests::decode};

    fn fixture(entries: &[(&str, CompressionMethod, &[u8])]) -> Result<Vec<u8>> {
        let mut output = Vec::new();
        let mut archive = rawzip::ZipArchiveWriter::new(&mut output);
        for (name, method, bytes) in entries {
            let (mut entry, config) = archive.new_file(name).compression_method(*method).start()?;
            let descriptor = if *method == CompressionMethod::DEFLATE {
                let encoder =
                    flate2::write::DeflateEncoder::new(&mut entry, flate2::Compression::fast());
                let mut writer = config.wrap(encoder);
                writer.write_all(bytes)?;
                let (encoder, descriptor) = writer.finish()?;
                encoder.finish()?;
                descriptor
            } else {
                let mut writer = config.wrap(&mut entry);
                writer.write_all(bytes)?;
                let (_, descriptor) = writer.finish()?;
                descriptor
            };
            entry.finish(descriptor)?;
        }
        archive.finish()?;
        Ok(output)
    }

    #[test]
    fn indexes_duplicate_names_and_decodes_stored_and_deflated_images() -> Result<()> {
        let directory = Directory::new()?;
        let path = directory.0.join("漫画.CBZ");
        let small = include_bytes!("../../tests/fixtures/formats-webp-lossless-alpha-16.webp");
        let large = include_bytes!("../../tests/fixtures/formats-webp-lossy-32.webp");
        let source_png = directory.0.join("source.png");
        crate::large::stream::tests::generate(&source_png, 24, 11)?;
        let png_bytes = fs::read(&source_png)?;
        let bytes = fixture(&[
            ("卷1/10.png", CompressionMethod::STORE, &png_bytes),
            ("卷1/2.webp", CompressionMethod::DEFLATE, small),
            ("卷1/2.webp", CompressionMethod::STORE, large),
            ("卷1/readme.txt", CompressionMethod::STORE, b"notes"),
        ])?;
        fs::write(&path, &bytes)?;
        let archive = ArchiveReader::open(&path, || true)?;
        assert_eq!(archive.source(), path);
        assert_eq!(
            archive
                .entries()
                .iter()
                .map(|entry| (entry.name.as_str(), entry.size as usize))
                .collect::<Vec<_>>(),
            [
                ("卷1/2.webp", small.len()),
                ("卷1/2.webp", large.len()),
                ("卷1/10.png", png_bytes.len())
            ],
        );
        assert!(!is_archive_path(Path::new("2.png")));

        let mode = ComMta::initialize()?;
        let page = archive.stage(0, || true)?;
        let duplicate = archive.stage(1, || true)?;
        let same_page = archive.stage(0, || true)?;
        assert_eq!(page.path(), same_page.path());
        assert_ne!(page.path(), duplicate.path());
        assert_eq!(
            page.path().extension().and_then(|s| s.to_str()),
            Some("webp")
        );
        assert_eq!(fs::read(page.path())?, small);
        assert_eq!(fs::read(duplicate.path())?, large);
        let decoded = decode(page.path())?;
        assert_eq!((decoded.width, decoded.height), (16, 16));
        let decoded = decode(duplicate.path())?;
        assert_eq!((decoded.width, decoded.height), (32, 32));
        let png = archive.stage(2, || true)?;
        assert_eq!(fs::read(png.path())?, png_bytes);
        let decoded = decode(png.path())?;
        assert_eq!((decoded.width, decoded.height), (24, 11));
        drop(png);
        drop(mode);

        let staged_path = page.path().to_owned();
        let staging_directory = staged_path.parent().unwrap().to_owned();
        drop(archive);
        drop(page);
        assert!(staged_path.is_file());
        drop(same_page);
        assert!(!staged_path.exists());
        assert!(duplicate.path().exists());
        drop(duplicate);
        assert!(!staging_directory.exists());
        assert_eq!(fs::read(path)?, bytes);
        Ok(())
    }

    #[test]
    fn rejecting_member_names_preserves_nested_paths_without_using_them_as_output_paths() {
        let drive_path = ["C:", r"\outside.jpg"].concat();
        for name in [
            "",
            "../outside.jpg",
            "/absolute.jpg",
            drive_path.as_str(),
            r"\outside.jpg",
            r"folder\..\outside.jpg",
            "folder/./plain.jpg",
            "folder//plain.jpg",
            "folder/hidden\0.jpg",
            "folder/plain.pdf",
        ] {
            assert!(member_name(name).is_none(), "{name:?}");
        }
        assert_eq!(member_name(r"卷1\2.JPG").as_deref(), Some("卷1/2.JPG"));
    }

    #[test]
    fn bounded_staging_rejects_oversized_and_corrupted_pages() -> Result<()> {
        let directory = Directory::new()?;
        let path = directory.0.join("bad.zip");
        let data = b"original-test-payload";
        let bytes = fixture(&[("page.png", CompressionMethod::STORE, data)])?;
        let mut corrupt = bytes.clone();
        let data_offset = corrupt
            .windows(data.len())
            .position(|slice| slice == data)
            .unwrap();
        corrupt[data_offset] ^= 1;
        fs::write(&path, corrupt)?;
        let archive = ArchiveReader::open(&path, || true)?;
        assert!(archive.stage(0, || true).is_err());
        drop(archive);

        let mut oversized = bytes;
        let central = oversized
            .windows(4)
            .position(|slice| slice == b"PK\x01\x02")
            .unwrap();
        // ZIP 中央目录固定头在偏移 24 处持有解包后长度。
        oversized[central + 24..central + 28]
            .copy_from_slice(&((MAX_PAGE_BYTES + 1) as u32).to_le_bytes());
        fs::write(&path, oversized)?;
        let archive = ArchiveReader::open(&path, || true)?;
        assert!(
            archive
                .stage(0, || true)
                .unwrap_err()
                .to_string()
                .contains("128 MiB")
        );
        assert!(archive.0.staging.lock().unwrap().directory.is_none());
        drop(archive);
        Ok(())
    }
    #[test]
    fn cancelling_a_page_cleans_partial_output_and_keeps_it_readable() -> Result<()> {
        let directory = Directory::new()?;
        let path = directory.0.join("cancel.zip");
        let data = vec![0x53; 48 * 1024];
        fs::write(
            &path,
            fixture(&[("page.png", CompressionMethod::STORE, &data)])?,
        )?;
        assert!(ArchiveReader::open(&path, || false).is_err());
        let archive = ArchiveReader::open(&path, || true)?;
        let checks = std::cell::Cell::new(0);
        assert!(
            archive
                .stage(0, || {
                    let before = checks.get();
                    checks.set(before + 1);
                    before < 4
                })
                .is_err()
        );
        let staged_directory = archive.0.staging.lock().unwrap().directory.clone().unwrap();
        assert_eq!(fs::read_dir(&staged_directory.0)?.count(), 0);
        let page = archive.stage(0, || true)?;
        assert_eq!(fs::read(page.path())?, data);
        Ok(())
    }
}
