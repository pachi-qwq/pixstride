#[path = "src/window/icons.rs"]
mod icons;

use std::{
    env,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

fn main() {
    println!("cargo:rerun-if-changed=shaders/test_pattern.hlsl");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-env-changed=PIXSTRIDE_FXC");
    // 设置窗口「关于」那一行要显示目标三元组。`env!("CARGO_CFG_TARGET_*")` 在业务代码里取不到，
    // 只有 build script 的环境里有 `TARGET`（Cargo 保证提供），所以在这里转交一次编译期常量。
    // 取不到就写 `unknown`——界面侧宁可显示 unknown，也不许自己拼一个看起来像真的三元组。
    println!(
        "cargo:rustc-env=PIXSTRIDE_TARGET_TRIPLE={}",
        env::var("TARGET").unwrap_or_else(|_| "unknown".to_owned())
    );
    println!("cargo:rerun-if-env-changed=TARGET");

    embed_application_manifest();

    let shader = Path::new("shaders/test_pattern.hlsl");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo 未提供 OUT_DIR"));
    let fxc = find_fxc().unwrap_or_else(|| {
        panic!("找不到 Windows SDK 的 fxc.exe；请安装 Windows 10/11 SDK，或设置 PIXSTRIDE_FXC")
    });

    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        compile_windows_resources(&fxc, &out_dir);
    }

    compile_shader(
        &fxc,
        shader,
        &out_dir.join("test_vs.cso"),
        "VSMain",
        "vs_4_0",
    );
    compile_shader(
        &fxc,
        shader,
        &out_dir.join("tile_vs.cso"),
        "VSTile",
        "vs_4_0",
    );
    compile_shader(
        &fxc,
        shader,
        &out_dir.join("test_ps.cso"),
        "PSMain",
        "ps_4_0",
    );
    // Tile 图集走独立的实例化 VS/PS：vs_4_1 与 ps_4_1 成对，覆盖 11_0/11_1 两个特性等级。
    compile_shader(
        &fxc,
        shader,
        &out_dir.join("tile_inst_vs.cso"),
        "VSTileArray",
        "vs_4_1",
    );
    compile_shader(
        &fxc,
        shader,
        &out_dir.join("tile_ps.cso"),
        "PSTile",
        "ps_4_1",
    );
    // 棋盘背景只用 SV_Position，VS 复用 VSMain（test_vs.cso）的全屏三角形，因此只额外产出一个 PS。
    compile_shader(
        &fxc,
        shader,
        &out_dir.join("checker_ps.cso"),
        "PSChecker",
        "ps_4_1",
    );

    // 源摘要守卫：本脚本一旦被 cargo 判为"新鲜"而跳过（跨 worktree 共用 target 时真发生过，
    // 结果是 GPU 按旧 shader 回读报红，而源码级断言与 cargo build 全绿），生成的 .cso 就会比
    // 源文件旧。测试用 include_str! 现读同一份源重算摘要并与这里写出的值比对：脚本不重跑，
    // 两边就对不上，测试直接失败。摘要算法必须与 checker.rs 里的副本逐字节一致。
    let source = fs::read(shader).unwrap_or_else(|error| panic!("读取 {shader:?} 失败：{error}"));
    let mut digest = File::create(out_dir.join("shader_source_digest.txt"))
        .unwrap_or_else(|error| panic!("创建源摘要文件失败：{error}"));
    digest
        .write_all(format!("{:016x}", fnv1a64(&source)).as_bytes())
        .unwrap_or_else(|error| panic!("写入源摘要失败：{error}"));
}

/// 把 `app.manifest` 准备好交给链接器嵌入。清单决定 Windows 是否按主题绘制通用控件（按钮、
/// 列表、组合框、滚动条），也是长路径支持的开关：缺它时进程加载 comctl32 v5，控件退回经典立体
/// 边框。MSVC 仍由 link.exe 嵌入清单，图标和版本信息由资源编译器一并处理。
fn embed_application_manifest() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    let source =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("Cargo 未提供 CARGO_MANIFEST_DIR"))
            .join("app.manifest");
    let text = fs::read_to_string(&source)
        .unwrap_or_else(|error| panic!("读取应用清单 {source:?} 失败：{error}"));
    let arch = match env::var("CARGO_CFG_TARGET_ARCH")
        .unwrap_or_default()
        .as_str()
    {
        "x86" => "x86",
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => panic!("应用清单不认识的构建目标架构：{other:?}"),
    };
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo 未提供 OUT_DIR"));
    let prepared = out_dir.join("pixstride.manifest");
    fs::write(&prepared, text.replace("@ARCH@", arch))
        .unwrap_or_else(|error| panic!("写入 {prepared:?} 失败：{error}"));
    // 两个开关必须成对：只给 INPUT 时 link.exe 把清单写在 exe 旁边（.exe.manifest），
    // 那种外置文件在拷贝单个 exe 给用户的发布方式下会丢，控件又会退回 v5。
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", prepared.display());
}

/// FNV-1a 64 位散列。与 `src/checker.rs` 里的同名副本必须完全一致，两边任何改动都要同步。
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn find_fxc() -> Option<PathBuf> {
    if let Some(path) = env::var_os("PIXSTRIDE_FXC") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }

    find_sdk_tool("fxc.exe")
}

fn find_sdk_tool(name: &str) -> Option<PathBuf> {
    for variable in ["WindowsSdkBinPath", "WindowsSdkDir"] {
        if let Some(root) = env::var_os(variable) {
            let root = PathBuf::from(root);
            for path in [root.join("x64").join(name), root.join("bin/x64").join(name)] {
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }

    let root = PathBuf::from(env::var_os("ProgramFiles(x86)")?)
        .join("Windows Kits")
        .join("10")
        .join("bin");
    let mut versions: Vec<_> = fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    versions.sort();
    versions.reverse();

    versions
        .into_iter()
        .map(|version| version.join("x64").join(name))
        .find(|path| path.is_file())
}

/// 资源脚本只含 ASCII 相对路径，避免 rc.exe 按系统代码页解释工作树路径。
fn compile_windows_resources(fxc: &Path, out_dir: &Path) {
    let sibling = fxc.with_file_name("rc.exe");
    let rc = if sibling.is_file() {
        sibling
    } else {
        find_sdk_tool("rc.exe").expect("找不到 rc.exe，请安装 Windows 10/11 SDK 的资源编译器")
    };
    let mut declarations = String::new();
    for (id, name) in [
        (icons::APP, "pixstride"),
        (icons::IMAGE, "image"),
        (icons::JPEG, "jpeg"),
        (icons::PNG, "png"),
        (icons::GIF, "gif"),
        (icons::WEBP, "webp"),
        (icons::BMP, "bmp"),
        (icons::TIFF, "tiff"),
        (icons::APNG, "apng"),
    ] {
        let file = format!("assets/icons/{name}.ico");
        println!("cargo:rerun-if-changed={file}");
        declarations.push_str(&format!("{id} ICON \"{file}\"\n"));
    }
    // 固定版本字段的每一段都是 16 位无符号数，字符串字段保留完整的 Cargo 版本。
    let component = |value: &str| {
        value
            .parse::<u16>()
            .expect("Windows 版本号的每一段须在 0 至 65535 之间")
    };
    let major = component(env!("CARGO_PKG_VERSION_MAJOR"));
    let minor = component(env!("CARGO_PKG_VERSION_MINOR"));
    let patch = component(env!("CARGO_PKG_VERSION_PATCH"));
    let version = env!("CARGO_PKG_VERSION");
    let license = env!("CARGO_PKG_LICENSE");
    declarations.push_str(&format!(
        r#"
LANGUAGE 0, 0
1 VERSIONINFO
 FILEVERSION {major},{minor},{patch},0
 PRODUCTVERSION {major},{minor},{patch},0
 FILEOS 0x40004
 FILETYPE 1
BEGIN
 BLOCK "StringFileInfo"
 BEGIN
  BLOCK "000004B0"
  BEGIN
   VALUE "FileDescription", "Pixstride"
   VALUE "FileVersion", "{version}"
   VALUE "ProductName", "Pixstride"
   VALUE "ProductVersion", "{version}"
   VALUE "OriginalFilename", "pixstride.exe"
   VALUE "LegalCopyright", "Copyright (c) 2026 pachi-qwq"
   VALUE "Comments", "{license}"
  END
 END
 BLOCK "VarFileInfo"
 BEGIN
  VALUE "Translation", 0, 1200
 END
END
"#
    ));
    let script = out_dir.join("pixstride.rc");
    let resource = out_dir.join("pixstride.res");
    fs::write(&script, declarations).expect("写入 Windows 资源声明失败");
    let result = Command::new(rc)
        .args(["/nologo", "/fo"])
        .arg(&resource)
        .arg(&script)
        .output()
        .unwrap_or_else(|error| panic!("启动 rc.exe 失败：{error}"));
    if !result.status.success() {
        panic!(
            "编译 Windows 资源失败：{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    println!("cargo:rustc-link-arg={}", resource.display());
}

fn compile_shader(fxc: &Path, source: &Path, output: &Path, entry: &str, profile: &str) {
    let result = Command::new(fxc)
        .arg("/nologo")
        .arg("/T")
        .arg(profile)
        .arg("/E")
        .arg(entry)
        .arg("/O3")
        .arg("/Ges")
        .arg("/Fo")
        .arg(output)
        .arg(source)
        .output()
        .unwrap_or_else(|error| panic!("启动 fxc.exe 失败：{error}"));

    if !result.status.success() {
        let stdout = String::from_utf8_lossy(&result.stdout);
        let stderr = String::from_utf8_lossy(&result.stderr);
        panic!("fxc.exe 编译 {entry} ({profile}) 失败：\n{stdout}\n{stderr}");
    }
}
