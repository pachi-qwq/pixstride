"""应用清单（app.manifest）的契约回归：Windows 10/11 启动外形与 DPI 前置条件。

清单是**链接期**才生效的东西，写错了不会编译失败，只会在用户的机器上以三种方式表现出来：
控件退回经典立体边框、超过 260 字符的路径打不开、或者 `SetProcessDpiAwarenessContext`
在启动时直接报错（清单抢先声明了 dpiAware）。这三种都没有 Rust 侧的断言能抓住，
所以按 `app.manifest` 自己注释里写下的作用边界逐条钉住。

这个测试只读文件，不启动进程、不碰注册表、不建窗口。
"""

from pathlib import Path
import re
import unittest
import xml.etree.ElementTree as ET

REPO = Path(__file__).resolve().parents[2]
MANIFEST = REPO / "app.manifest"
BUILD_RS = REPO / "build.rs"
CARGO_TOML = REPO / "Cargo.toml"
APP_RS = REPO / "src" / "app.rs"

ASM_NS = "urn:schemas-microsoft-com:asm.v1"
ASM_V3_NS = "urn:schemas-microsoft-com:asm.v3"
WIN_SETTINGS_NS = "http://schemas.microsoft.com/SMI/2016/WindowsSettings"
COMPAT_NS = "urn:schemas-microsoft-com:compatibility.v1"

# Windows 10 / 11 的 compatibility GUID（同一 Id 覆盖 10 与 11 两代）。
WINDOWS_10_GUID = "{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"
COMMON_CONTROLS_TOKEN = "6595b64144ccf1df"


def manifest_text() -> str:
    return MANIFEST.read_text(encoding="utf-8")


def manifest_markup() -> str:
    """去掉注释后的清单正文。

    注释里写的是**作用边界**（包括"这里刻意不声明 dpiAware"这句话本身），
    拿它去核对禁区会把解释文字当成违规。契约只对真正生效的 XML 内容成立。
    """
    return re.sub(r"<!--.*?-->", "", manifest_text(), flags=re.S)


def manifest_root() -> ET.Element:
    return ET.fromstring(manifest_text())


class ManifestContractTest(unittest.TestCase):
    def test_manifest_is_well_formed_xml(self):
        """清单必须能被解析——link.exe 拒绝半截 XML，用户看到的却是"启动即退"。"""
        root = manifest_root()
        self.assertEqual(f"{{{ASM_NS}}}assembly", root.tag)

    def test_identity_name_and_arch_placeholder(self):
        """程序名固定，架构占位符由 build.rs 换成当前目标架构，且只出现一次。"""
        identity = manifest_root().find(f"{{{ASM_NS}}}assemblyIdentity")
        self.assertIsNotNone(identity, "清单缺少 assemblyIdentity")
        self.assertEqual("Pixstride.Viewer", identity.get("name"))
        self.assertEqual("win32", identity.get("type"))
        text = manifest_markup()
        self.assertEqual(
            1,
            text.count("@ARCH@"),
            "架构占位符应当只有一处，多了说明有人在清单里硬编码了架构",
        )
        self.assertIn("@ARCH@", identity.get("processorArchitecture"))
        # build.rs 必须真的替换这个占位符，并覆盖三种受支持架构。
        build = BUILD_RS.read_text(encoding="utf-8")
        self.assertIn("@ARCH@", build, "build.rs 不再替换 @ARCH@，清单会带着占位符进 PE")
        for arch in ("x86", "amd64", "arm64"):
            self.assertIn(arch, build, f"build.rs 没有覆盖 {arch} 架构的替换")

    def test_manifest_version_follows_the_package_version(self):
        """「关于」页与 PE 版本资源都读这一行；清单版本落后于 Cargo 版本就是报错误导。"""
        identity = manifest_root().find(f"{{{ASM_NS}}}assemblyIdentity")
        version = identity.get("version")
        cargo = CARGO_TOML.read_text(encoding="utf-8")
        package = re.search(r'^version\s*=\s*"([^"]+)"', cargo, re.MULTILINE)
        self.assertIsNotNone(package, "Cargo.toml 里找不到 package.version")
        self.assertEqual(
            f"{package.group(1)}.0",
            version,
            "app.manifest 的 assemblyIdentity version 与 Cargo 版本不同步",
        )

    def test_runs_as_invoker_without_ui_access(self):
        """不申请提权、不要 UIAccess：两者任一被打开都会让程序在标准用户下无法启动或被拒。"""
        privileges = manifest_root().findall(
            f".//{{{ASM_V3_NS}}}requestedExecutionLevel"
        )
        self.assertEqual(1, len(privileges), "requestedExecutionLevel 应当只有一条")
        self.assertEqual("asInvoker", privileges[0].get("level"))
        self.assertEqual("false", privileges[0].get("uiAccess"))

    def test_long_path_awareness_is_declared(self):
        """长路径放宽：翻图与图片信息要能处理超过 260 字符的真实路径。"""
        settings = manifest_root().find(f".//{{{WIN_SETTINGS_NS}}}longPathAware")
        self.assertIsNotNone(settings, "清单缺少 longPathAware")
        self.assertEqual("true", (settings.text or "").strip())

    def test_common_controls_six_is_required(self):
        """Common-Controls 6.0 决定控件走主题绘制；缺了它按钮会退回经典立体边框。"""
        dependency = manifest_root().find(f".//{{{ASM_NS}}}dependentAssembly")
        self.assertIsNotNone(dependency, "清单缺少 Common-Controls 依赖")
        dep_identity = dependency.find(f"{{{ASM_NS}}}assemblyIdentity")
        self.assertEqual(
            "Microsoft.Windows.Common-Controls", dep_identity.get("name")
        )
        self.assertEqual("6.0.0.0", dep_identity.get("version"))
        self.assertEqual(COMMON_CONTROLS_TOKEN, dep_identity.get("publicKeyToken"))
        self.assertEqual("*", dep_identity.get("processorArchitecture"))

    def test_no_dpi_declaration_in_the_manifest(self):
        """清单**不许**声明 dpiAware / dpiAwareness。

        进程在创建任何窗口之前用 `SetProcessDpiAwarenessContext` 设 Per-Monitor V2；
        清单抢先设好会让那次调用以"已设置"失败，启动直接报错。这条是清单与 app.rs
        之间的分工，任何一侧改动都必须同时核对另一侧。
        """
        text = manifest_markup()
        for banned in ("dpiAware", "dpiAwareness"):
            self.assertNotIn(
                banned,
                text,
                f"清单里出现了 {banned}，会让 app.rs 的 SetProcessDpiAwarenessContext 失败",
            )
        # 双向核对：解析后的任何元素名或属性名带 dpi 都算违规（注释里提一句不算）。
        for element in manifest_root().iter():
            lowered = element.tag.lower()
            self.assertNotIn("dpi", lowered, f"清单元素 {element.tag} 声明了 DPI 归属")
            for name in element.attrib:
                self.assertNotIn(
                    "dpi", name.lower(), f"清单属性 {name} 声明了 DPI 归属"
                )
        app = APP_RS.read_text(encoding="utf-8")
        self.assertIn(
            "DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2",
            app,
            "app.rs 不再自己声明 Per-Monitor V2，DPI 归属必须重新核对",
        )
        self.assertIn(
            "SetProcessDpiAwarenessContext",
            app,
            "app.rs 缺少 SetProcessDpiAwarenessContext 调用",
        )
        # 设置点必须在建窗之前，否则 Per-Monitor V2 不生效（进程 DPI 归属在首窗创建时定死）。
        lines = app.splitlines()
        set_line = next(
            (
                index
                for index, line in enumerate(lines)
                if "SetProcessDpiAwarenessContext(" in line
                and not line.strip().startswith("use ")
            ),
            None,
        )
        self.assertIsNotNone(set_line, "app.rs 里找不到 DPI 归属设置点")
        window_line = next(
            (
                index
                for index, line in enumerate(lines)
                if "create_main_window(" in line or "CreateWindowExW(" in line
            ),
            None,
        )
        self.assertIsNotNone(
            window_line,
            "app.rs 里找不到主窗口创建点，这条顺序契约无法核对（换入口名时请同步本用例）",
        )
        self.assertLess(
            set_line,
            window_line,
            "DPI 归属设置落在建窗之后，Per-Monitor V2 不会生效",
        )

    def test_supported_os_covers_windows_10_and_11(self):
        """compatibility 段必须声明受支持系统；缺了它通用控件会按旧版本行为绘制。"""
        supported = manifest_root().findall(f".//{{{COMPAT_NS}}}supportedOS")
        self.assertEqual(1, len(supported), "supportedOS 应当只声明 Windows 10/11 一条")
        self.assertEqual(WINDOWS_10_GUID, supported[0].get("Id"))

    def test_manifest_is_wired_into_the_link_step(self):
        """清单要真的被 build.rs 交给 link.exe（/MANIFESTINPUT），否则前面全是纸面契约。"""
        build = BUILD_RS.read_text(encoding="utf-8")
        self.assertTrue(
            "MANIFESTINPUT" in build or "manifestinput" in build.lower(),
            "build.rs 没有把清单交给链接器",
        )
        self.assertIn("app.manifest", build)
        self.assertIn(
            "cargo:rerun-if-changed=app.manifest",
            build,
            "改清单不会触发重建，用户可能拿到旧 PE",
        )


if __name__ == "__main__":
    unittest.main()
