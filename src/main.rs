//! Pixstride Stage A 的 Windows 原生程序入口。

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
