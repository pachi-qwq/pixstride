//! 文件关联这一侧的 1.0 验收契约：登记的类型必须真能打开，写进注册表的标识不许改名。
//!
//! 已有的两条关联用例分别核对命令行拼装与「右键命令只动自己的图片 verb」，后者要往
//! HKCU 的独占临时树里写键，因此不属于无人值守门禁能放心重跑的范畴。这里只跑**只读**部分：
//! 不建键、不写键、不发消息通知、不建窗口。补的是三条此前没人钉的口径：
//! 候选类型集合与浏览器实际可打开的集合一致、注册表标识稳定、以及系统版本探测本身可用。

use super::*;

#[test]
fn every_advertised_extension_is_actually_openable() {
    // 登记关联等于向用户承诺「双击这个后缀能用 Pixstride 看」。
    // 只要有一格进了候选表却打不开，就是一次可复现的用户可见故障。
    assert!(!crate::image::ASSOCIATION_EXTENSIONS.is_empty());
    let mut seen = std::collections::HashSet::new();
    for extension in crate::image::ASSOCIATION_EXTENSIONS {
        assert!(!extension.is_empty(), "候选表里有空扩展名");
        assert!(
            extension
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
            "扩展名 {extension:?} 必须是小写字母数字（注册表键与 Explorer 按这个形状匹配）",
        );
        assert!(
            !extension.starts_with('.') && !extension.contains(['/', '\\', ':']),
            "扩展名 {extension:?} 的形状不能进注册表键",
        );
        assert!(seen.insert(*extension), "候选表里 {extension:?} 出现了两次",);
        let path = Path::new("C:").join(format!("图片.{extension}"));
        assert!(
            crate::image::is_supported_path(&path),
            "{extension} 登记了关联却不被浏览器接受",
        );
    }
}

#[test]
fn archive_extensions_stay_out_of_the_advertised_set_for_now() {
    // ZIP/CBZ 能在应用内打开（`is_archive_path`），但**没有**进默认关联候选表：
    // 把压缩包也登记成默认图片应用会影响系统里所有压缩包。
    // 这条是刻意的边界，真要扩档必须同时改两份公开文档与本用例，不能悄悄加。
    for extension in ["zip", "cbz"] {
        assert!(
            !crate::image::ASSOCIATION_EXTENSIONS.contains(&extension),
            "{extension} 出现在默认关联候选表里，这需要先过文档与负责人确认",
        );
        assert!(crate::image::archive::is_archive_path(Path::new(&format!(
            "漫画.{extension}"
        ))));
    }
}

#[test]
fn registry_identifiers_are_pinned_because_users_keep_them() {
    // 这些字符串一旦改动，用户机器上就会留下指向旧 ProgID 的孤儿键，
    // 且「归属 Pixstride」的判定会立刻失真。和 settings.ini 的键名同一类契约。
    assert_eq!("Pixstride.Image", PROG_ID);
    assert_eq!("Pixstride", APP_NAME);
    assert_eq!(r"Software\Pixstride\Capabilities", CAPABILITIES);
    assert_eq!(r"Software\RegisteredApplications", REGISTERED_APPS);
    assert_eq!(r"Software\Classes", CLASSES);
    // 右键命令与归属标记同名，删干净才不算在用户机器上留垃圾。
    assert_eq!("Pixstride.OpenImage", EXPLORER_VERB);
    assert_eq!("PixstrideOwner", EXPLORER_OWNER);
}

#[test]
fn format_prog_ids_are_pinned_and_stay_inside_the_advertised_set() {
    // 图标分组一旦上线就会留在用户机器上：改名等于制造孤儿键，扩后缀等于悄悄扩大关联面。
    let expected: [(&str, u16, &[&str]); 8] = [
        ("Pixstride.Jpeg", 103, &["jpg", "jpeg"][..]),
        ("Pixstride.Png", 104, &["png"][..]),
        ("Pixstride.Gif", 105, &["gif"][..]),
        ("Pixstride.Webp", 106, &["webp"][..]),
        ("Pixstride.Bmp", 107, &["bmp"][..]),
        ("Pixstride.Tiff", 108, &["tif", "tiff"][..]),
        ("Pixstride.Apng", 109, &["apng"][..]),
        // ico/cur 用 `%1` 保留文件自身图标，不占用程序资源号。
        ("Pixstride.Ico", 0, &["ico", "cur"][..]),
    ];
    assert_eq!(ICON_GROUPS.len(), expected.len());
    for (prog_id, resource, extensions) in expected {
        let group = ICON_GROUPS
            .iter()
            .find(|group| group.prog_id == prog_id)
            .unwrap_or_else(|| panic!("缺少格式组 {prog_id}"));
        assert_eq!(group.extensions, extensions, "{prog_id} 的后缀不对");
        assert_eq!(
            group.icon,
            if resource == 0 { None } else { Some(resource) },
            "{prog_id} 的资源号与 assets/icons 约定不符"
        );
        for extension in group.extensions {
            assert!(
                crate::image::ASSOCIATION_EXTENSIONS.contains(extension),
                "{prog_id} 把未进候选表的后缀 {extension} 带进了关联",
            );
        }
    }
    // 每个已登记后缀都有归宿（旧别名兜底之外，全部入组），且 ProgID 不重复、不撞旧别名。
    for extension in crate::image::ASSOCIATION_EXTENSIONS {
        assert!(icon_group(extension).is_some(), "{extension} 没有格式组");
    }
    for group in ICON_GROUPS {
        assert_ne!(group.prog_id, PROG_ID);
        assert!(group.prog_id.starts_with("Pixstride."));
        assert!(
            ICON_GROUPS
                .iter()
                .filter(|other| other.prog_id == group.prog_id)
                .count()
                == 1
        );
    }
}

#[test]
fn icon_locations_and_ownership_are_exact() {
    // 图标位置串按 Explorer 的解析形状钉死：路径原样 + 逗号 + 负资源号，无引号；
    // ico/cur 组返回 `%1`。归属判定认旧别名与全部格式组，但不认前缀相近的外家。
    let joined = [r"C:", r"\图片 工具\pixstride.exe"].concat();
    let exe = Path::new(&joined);
    assert_eq!(
        icon_location(exe, Some(super::super::icons::APP)),
        format!("{},-101", exe.display())
    );
    assert_eq!(icon_location(exe, None), "%1");
    assert!(owns_prog_id("Pixstride.Image"));
    assert!(owns_prog_id(" pixstride.jpeg "));
    assert!(owns_prog_id("Pixstride.Ico"));
    for group in ICON_GROUPS {
        assert!(owns_prog_id(group.prog_id), "{}", group.prog_id);
    }
    for foreign in [
        "PixstrideImages",
        "Pixstride.Image.Extra",
        "PhotoViewer",
        "",
    ] {
        assert!(!owns_prog_id(foreign), "{foreign} 不该被判为本家");
    }
}

#[test]
fn verb_keys_point_at_the_system_file_associations_tree_only() {
    // verb 只能落在 SystemFileAssociations 下，且每个候选类型一格；
    // 写到某个具体后缀键上会盖掉其它程序给该后缀配的动词。
    for extension in crate::image::ASSOCIATION_EXTENSIONS {
        let key = explorer_verb_key(extension);
        assert_eq!(
            key,
            format!(
                r"{}\SystemFileAssociations\.{}\shell\{EXPLORER_VERB}",
                CLASSES, extension
            ),
        );
        // 扩展名前面只能有 Explorer 要求的那一个点，且不能出现空后缀或叠加点。
        assert!(
            key.contains(&format!(r"\.{extension}\shell\")),
            "{key} 没有按 `.扩展名` 的形状挂在 SystemFileAssociations 下"
        );
        assert!(
            !key.contains("..") && !key.contains(r"\.\\"),
            "{key} 的点位置不对"
        );
    }
}

#[test]
fn the_open_command_is_absolute_quoted_and_carries_exactly_one_target() {
    // 注册表里的 open command 决定了 Explorer 怎么拉起我们：路径带空格必须整体加引号，
    // 参数 `%1` 也要加引号，否则带空格的文件名会被切成两个参数。
    let command = open_command(Path::new(&[r"C:", r"\图片 工具\pixstride.exe"].concat()));
    let text = String::from_utf16(&command[..command.iter().position(|unit| *unit == 0).unwrap()])
        .expect("命令行必须是合法 UTF-16");
    assert!(
        text.starts_with('"') && text.ends_with("\" \"%1\""),
        "{text}"
    );
    // 两段各自成对：程序路径两个引号、目标参数两个引号，共四个。
    assert_eq!(4, text.matches('"').count(), "{text} 引号配对不对");
    assert_eq!(
        1,
        text.matches("%1").count(),
        "{text} 必须且只能带一个目标参数"
    );
}

#[test]
fn windows_build_probe_returns_a_plausible_current_build() {
    // 这个读数决定「打开默认应用设置」走不走 Win11 的直达深链：探不到或探错，
    // Win11 用户会被丢到那一长串应用列表里自己找。只读 HKLM，不写任何东西。
    let build = windows_build();
    assert!(
        build.is_some(),
        "读不到 CurrentBuildNumber：Win11 深链那一档会永远走不到",
    );
    let build = build.expect("上一条已经断言过");
    // Windows 10 1507 = 10240；上界留足余量，只为抓住「解析错了位数」这类回归。
    assert!(
        (10240..=60000).contains(&build),
        "CurrentBuildNumber 读数不可信：{build}"
    );
    // 阈值必须是 Windows 11 的 GA 版本；写错一个零就会把 Win11 当成 Win10 处理。
    assert_eq!(22000, WINDOWS_11_BUILD);
    // 本机是 Win11：这条深链必须真的可达（在 Win10 机器上此断言不适用，故只核对方向）。
    if build >= WINDOWS_11_BUILD {
        assert!(
            build.to_string().len() == 5,
            "Win11 读数的形状不对：{build}"
        );
    }
}
