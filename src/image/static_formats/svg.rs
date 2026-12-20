//! 将受限的静态 SVG 按文档尺寸栅格化，不加载字体、图片或外部资源。

use std::io::Read;

use anyhow::{Context, Result, ensure};
use resvg::{tiny_skia, usvg};

use super::{DecodedImage, ImageBudget, SourceIdentity, decode_pixels, memory};

const INPUT_LIMIT: u64 = 256 * 1024;
const NODE_LIMIT: u32 = 2048;
const MAX_DEPTH: usize = 16;
const CANVAS_DIMENSION: u32 = 4096;
const CANVAS_BYTES: u64 = 16 * 1024 * 1024;
const LAYER_BYTES: u64 = 32 * 1024 * 1024;
const MAX_COORDINATE: f32 = 16_384.0;

pub(super) fn decode(
    reader: impl Read,
    identity: &SourceIdentity,
    mut budget: ImageBudget,
    is_current: &impl Fn() -> bool,
    allocate: &mut impl FnMut(usize) -> Result<(Vec<u8>, memory::Charge)>,
) -> Result<DecodedImage> {
    ensure!(identity.length <= INPUT_LIMIT, "SVG 文件超过 256 KiB");
    let mut input = String::new();
    reader
        .take(INPUT_LIMIT + 1)
        .read_to_string(&mut input)
        .context("无法读取 UTF-8 SVG")?;
    ensure!(input.len() as u64 <= INPUT_LIMIT, "SVG 文件超过 256 KiB");
    let xml = roxmltree::Document::parse_with_options(
        &input,
        roxmltree::ParsingOptions {
            nodes_limit: NODE_LIMIT,
            allow_dtd: false,
        },
    )
    .context("SVG XML 无效或超过节点限制")?;
    validate_svg(&xml)?;

    let options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..usvg::Options::default()
    };
    let tree = usvg::Tree::from_xmltree(&xml, &options).context("无法解析 SVG 图形")?;
    let size = tree.size();
    let width = size.width().ceil() as u32;
    let height = size.height().ceil() as u32;
    budget.max_dimension = budget.max_dimension.min(CANVAS_DIMENSION);
    budget.max_decoded_bytes = budget.max_decoded_bytes.min(CANVAS_BYTES);
    validate_layers(tree.root(), LAYER_BYTES)?;

    decode_pixels(
        identity,
        (width, height),
        budget,
        is_current,
        allocate,
        |pixels| {
            let mut pixmap = tiny_skia::PixmapMut::from_bytes(pixels, width, height)
                .context("SVG 像素缓冲大小无效")?;
            resvg::render(&tree, tiny_skia::Transform::identity(), &mut pixmap);
            for pixel in pixels.as_chunks_mut::<4>().0 {
                // tiny-skia 已预乘 RGBA，交换 R 和 B 即可交给渲染线程。
                pixel.swap(0, 2);
            }
            Ok(())
        },
    )
}

fn validate_svg(xml: &roxmltree::Document<'_>) -> Result<()> {
    ensure!(
        xml.root_element().has_tag_name("svg"),
        "文件没有 SVG 根元素"
    );
    for node in xml.descendants() {
        ensure!(!node.is_pi(), "SVG 不允许 XML 处理指令");
        if !node.is_element() {
            continue;
        }
        ensure!(
            node.ancestors().take(MAX_DEPTH + 1).count() <= MAX_DEPTH,
            "SVG 元素嵌套过深"
        );
        let tag = node.tag_name();
        ensure!(
            tag.name() != "svg" || node == xml.root_element(),
            "静态 SVG 不支持嵌套画布"
        );
        ensure!(
            matches!(tag.namespace(), None | Some("http://www.w3.org/2000/svg"))
                && matches!(
                    tag.name(),
                    "svg"
                        | "g"
                        | "defs"
                        | "title"
                        | "desc"
                        | "metadata"
                        | "path"
                        | "rect"
                        | "circle"
                        | "ellipse"
                        | "line"
                        | "polyline"
                        | "polygon"
                        | "linearGradient"
                        | "radialGradient"
                        | "stop"
                ),
            "静态 SVG 不支持元素 <{}>",
            tag.name()
        );
        for attribute in node.attributes() {
            let name = attribute.name().to_ascii_lowercase();
            ensure!(
                !name.starts_with("on")
                    && !matches!(
                        name.as_str(),
                        "href"
                            | "src"
                            | "base"
                            | "filter"
                            | "mask"
                            | "clip-path"
                            | "stroke-dasharray"
                    ),
                "静态 SVG 不支持属性 {}",
                attribute.name()
            );
            let value = attribute.value().to_ascii_lowercase();
            for reference in value.split("url(").skip(1) {
                let (target, _) = reference.split_once(')').context("SVG 的 URL 未闭合")?;
                let target = target.trim().trim_matches(['\'', '"']);
                ensure!(target.starts_with('#'), "SVG 不允许外部资源");
            }
            if name == "style" {
                ensure!(
                    !value.contains(['@', '\\'])
                        && !value.contains("filter")
                        && !value.contains("mask")
                        && !value.contains("clip-path")
                        && !value.contains("stroke-dasharray"),
                    "静态 SVG 不支持此内联样式"
                );
            }
        }
    }
    Ok(())
}

fn validate_layers(group: &usvg::Group, remaining: u64) -> Result<()> {
    for node in group.children() {
        let bounds = node.abs_bounding_box();
        ensure!(
            [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()]
                .into_iter()
                .all(|value| value.abs() <= MAX_COORDINATE),
            "SVG 图形坐标超出范围"
        );
        if let usvg::Node::Group(child) = node {
            let layer = child.abs_layer_bounding_box();
            ensure!(
                [layer.left(), layer.top(), layer.right(), layer.bottom()]
                    .into_iter()
                    .all(|value| value.abs() <= MAX_COORDINATE),
                "SVG 图层坐标超出范围"
            );
            // resvg 在嵌套的半透明组中同时保留各层，并为栅格化多留 4 像素边界。
            let bytes = if child.should_isolate() {
                (u64::from(layer.width().ceil() as u32) + 4)
                    * (u64::from(layer.height().ceil() as u32) + 4)
                    * 4
            } else {
                0
            };
            let child_budget = remaining
                .checked_sub(bytes)
                .context("SVG 临时图层超过 32 MiB")?;
            validate_layers(child, child_budget)?;
        }
    }
    Ok(())
}
