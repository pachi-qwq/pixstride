//! 超大图片（PNG / JPEG / TIFF）的独立行解码、磁盘金字塔和可见分块路径，不占用普通图片 WIC Worker。

pub(crate) mod cache;
pub(crate) mod overview;
pub(crate) mod progress;
pub(crate) mod stream;
pub(crate) mod view;
/// 卷探测与缓存落盘选择。U1 先把探测与纯选择规则连同表驱动单测落地；
/// 生产调用方在 U3（worker 按任务取预算）与 U5（首开决策对话框）接上，
/// 接线之前 `recommend` / `probe` 在非测试构建里还没有调用点，故暂时放过 dead_code。
/// **U5 收尾时必须把这个 allow 摘掉**，见 `PLAN.md` 的单位进度。
#[allow(dead_code)]
pub(crate) mod volume;
pub(crate) mod worker;
