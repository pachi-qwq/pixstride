//! 超大图片（PNG / JPEG / TIFF）的独立行解码、磁盘金字塔和可见分块路径，不占用普通图片 WIC Worker。

pub(crate) mod cache;
pub(crate) mod overview;
pub(crate) mod progress;
pub(crate) mod stream;
pub(crate) mod view;
/// 卷探测与缓存落盘选择。生产调用方是 `cache::over_budget_hint`：
/// 缓存超过上限时，报错文案会顺手给出「哪块盘装得下、是固态还是机械、还剩多少」。
pub(crate) mod volume;
pub(crate) mod worker;
