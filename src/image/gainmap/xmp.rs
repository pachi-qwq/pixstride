//! Google Ultra HDR 1.0 的 GContainer 目录与增益图 XMP。
//! 主图与增益图各自只检查 JPEG 扫描数据之前的 APP1 段。

use roxmltree::{Document, Node, ParsingOptions};

const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const HDR: &str = "http://ns.adobe.com/hdr-gain-map/1.0/";
const CONTAINER: &str = "http://ns.google.com/photos/1.0/container/";
const ITEM: &str = "http://ns.google.com/photos/1.0/container/item/";
const NOTE: &str = "http://ns.adobe.com/xmp/note/";
const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const EXTENDED: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";

#[derive(Clone, Copy)]
pub(in crate::image) struct Region {
    pub(super) start: u64,
    pub(super) length: u64,
    pub(super) primary_end: u64,
}

pub(super) struct Parameters {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub gamma: [f32; 3],
    pub offset_sdr: [f32; 3],
    pub offset_hdr: [f32; 3],
}

fn app1(header: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    let mut rest = header.strip_prefix(b"\xff\xd8").unwrap_or_default();
    std::iter::from_fn(move || {
        loop {
            rest = rest.strip_prefix(&[0xff])?;
            while rest.first() == Some(&0xff) {
                rest = &rest[1..];
            }
            let (&marker, segment) = rest.split_first()?;
            if matches!(marker, 0xda | 0xd9) {
                return None;
            }
            let length = u16::from_be_bytes(segment.get(..2)?.try_into().ok()?) as usize;
            let payload = segment.get(2..length)?;
            rest = &segment[length..];
            if marker == 0xe1 {
                return Some((header.len() - rest.len(), payload));
            }
        }
    })
}

fn document(data: &[u8]) -> Option<Document<'_>> {
    let xml = std::str::from_utf8(data).ok()?.trim_end_matches('\0');
    Document::parse_with_options(
        xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 1024,
        },
    )
    .ok()
}

fn description<'a>(doc: &'a Document<'_>) -> Option<Node<'a, 'a>> {
    let mut descriptions = doc.descendants().filter(|node| {
        node.has_tag_name((RDF, "Description")) && node.has_attribute((HDR, "Version"))
    });
    let node = descriptions.next()?;
    (descriptions.next().is_none() && node.attribute((HDR, "Version"))? == "1.0").then_some(node)
}

pub(in crate::image) fn locate(header: &[u8], length: u64) -> Option<Region> {
    let mut extended_id: Option<[u8; 32]> = None;
    for (end, payload) in app1(header) {
        let xml = if let Some(xml) = payload.strip_prefix(XMP) {
            xml
        } else if let Some(part) = payload.strip_prefix(EXTENDED) {
            // Android 的单段扩展 XMP 由主包声明 GUID。分片不在这里拼接。
            let id = extended_id?;
            if part.get(..32)? != id {
                continue;
            }
            let size = u32::from_be_bytes(part.get(32..36)?.try_into().ok()?);
            if part.get(36..40)? != [0; 4] || part.len() - 40 != size as usize {
                return None;
            }
            &part[40..]
        } else {
            continue;
        };
        let xml = std::str::from_utf8(xml).ok()?;
        if !xml.contains(HDR) && !xml.contains(NOTE) {
            continue;
        }
        let doc = document(xml.as_bytes())?;
        if let Some(node) = description(&doc) {
            // 文件被截断时，从文件尾倒推的主图终点可能落在目录内。
            let region = directory(node, length)?;
            return (region.primary_end >= end as u64 + 2).then_some(region);
        }
        if let Some(id) = doc
            .descendants()
            .find_map(|n| n.attribute((NOTE, "HasExtendedXMP")))
        {
            extended_id = Some(<[u8; 32]>::try_from(id.as_bytes()).ok()?);
        }
    }
    None
}

fn directory(node: Node<'_, '_>, length: u64) -> Option<Region> {
    let directory = node
        .children()
        .find(|n| n.has_tag_name((CONTAINER, "Directory")))?;
    let seq = directory
        .children()
        .find(|n| n.has_tag_name((RDF, "Seq")))?;
    let mut items = seq.children().filter(Node::is_element);
    fn item<'a, 'input>(entry: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
        if !entry.has_tag_name((RDF, "li")) {
            return None;
        }
        entry
            .children()
            .find(|n| n.has_tag_name((CONTAINER, "Item")))
    }
    let primary = item(items.next()?)?;
    if primary.attribute((ITEM, "Semantic"))? != "Primary"
        || primary.attribute((ITEM, "Mime"))? != "image/jpeg"
    {
        return None;
    }
    let mut total = primary
        .attribute((ITEM, "Padding"))
        .unwrap_or("0")
        .parse::<u64>()
        .ok()?;
    let mut gain = None;
    for entry in items {
        let node = item(entry)?;
        let mime = node.attribute((ITEM, "Mime"))?;
        let size = node.attribute((ITEM, "Length"))?.parse::<u64>().ok()?;
        let padding = node
            .attribute((ITEM, "Padding"))
            .unwrap_or("0")
            .parse::<u64>()
            .ok()?;
        match node.attribute((ITEM, "Semantic"))? {
            "GainMap" => {
                if gain.is_some() || mime != "image/jpeg" || !(4..=16 * 1024 * 1024).contains(&size)
                {
                    return None;
                }
                gain = Some((total, size));
            }
            "Primary" => return None,
            _ => {}
        }
        total = total.checked_add(size)?.checked_add(padding)?;
    }
    // 目录可能在增益图之后列出 Motion Photo 的视频。先扣除全部附加项，
    // 随后在文件中核实主图和增益图边界，不扫描主图的压缩像素。
    let primary_end = length.checked_sub(total)?;
    if let Some(declared) = primary.attribute((ITEM, "Length")) {
        let declared = declared.parse::<u64>().ok()?;
        if declared != 0 && declared != primary_end {
            return None;
        }
    }
    let (offset, size) = gain?;
    Some(Region {
        start: primary_end.checked_add(offset)?,
        length: size,
        primary_end,
    })
}

fn values(node: Node<'_, '_>, name: &str, default: Option<f32>) -> Option<[f32; 3]> {
    let attr = node.attribute((HDR, name));
    let mut children = node.children().filter(|n| n.has_tag_name((HDR, name)));
    let Some(child) = children.next() else {
        return Some(
            [match attr {
                Some(value) => value.parse().ok()?,
                None => default?,
            }; 3],
        );
    };
    if attr.is_some() || children.next().is_some() {
        return None;
    }
    let Some(seq) = child.first_element_child() else {
        return Some([child.text()?.trim().parse().ok()?; 3]);
    };
    if !seq.has_tag_name((RDF, "Seq")) {
        return None;
    }
    let mut result = [0.; 3];
    let mut count = 0;
    for entry in seq.children().filter(Node::is_element) {
        if !entry.has_tag_name((RDF, "li")) {
            return None;
        }
        *result.get_mut(count)? = entry.text()?.trim().parse().ok()?;
        count += 1;
    }
    match count {
        1 => Some([result[0]; 3]),
        3 => Some(result),
        _ => None,
    }
}

pub(super) fn parameters(header: &[u8]) -> Option<Parameters> {
    let xml = app1(header).find_map(|(_, p)| p.strip_prefix(XMP))?;
    let doc = document(xml)?;
    let node = description(&doc)?;
    if node.children().any(|n| {
        ["BaseRenditionIsHDR", "HDRCapacityMin", "HDRCapacityMax"]
            .iter()
            .any(|name| n.has_tag_name((HDR, *name)))
    }) {
        return None;
    }
    if node
        .attribute((HDR, "BaseRenditionIsHDR"))
        .unwrap_or("False")
        != "False"
    {
        return None;
    }
    let low = node
        .attribute((HDR, "HDRCapacityMin"))
        .unwrap_or("0")
        .parse::<f32>()
        .ok()?;
    let high = node
        .attribute((HDR, "HDRCapacityMax"))?
        .parse::<f32>()
        .ok()?;
    if !(low >= 0. && low < high && high.is_finite()) {
        return None;
    }
    let params = Parameters {
        min: values(node, "GainMapMin", Some(0.))?,
        max: values(node, "GainMapMax", None)?,
        gamma: values(node, "Gamma", Some(1.))?,
        offset_sdr: values(node, "OffsetSDR", Some(1. / 64.))?,
        offset_hdr: values(node, "OffsetHDR", Some(1. / 64.))?,
    };
    for i in 0..3 {
        if !((-32.0..=params.max[i]).contains(&params.min[i])
            && params.max[i] <= 32.
            && params.gamma[i].is_finite()
            && params.gamma[i] > 0.
            && (0.0..=1.0).contains(&params.offset_sdr[i])
            && (0.0..=1.0).contains(&params.offset_hdr[i]))
        {
            return None;
        }
    }
    Some(params)
}
