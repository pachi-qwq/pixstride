//! Windows 查看器入口。直接从资源管理器打开图片时，GUI 子系统可避免弹出控制台窗口。

// 测试程序保留控制台，供 libtest 和门禁探针输出结果。
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]
#![cfg_attr(not(windows), allow(dead_code))]

mod app;
mod checker;
mod diagnostics;
mod i18n;
mod image;
mod large;
mod page_text;
mod renderer;
mod search;
mod settings;
mod view_transform;
mod window;

fn main() -> anyhow::Result<()> {
    app::run()
}
