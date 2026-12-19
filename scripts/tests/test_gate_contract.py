"""门禁脚本自身的回归：步骤清单、证据校验、以及"绝不影响宿主"的禁区。

存在的理由有两条，都是这一条分支上真踩过的：

1. `verify_pr.ps1` 曾有两条 GPU 探针路径写错，`cargo test` 过滤器没匹配到任何用例时仍然
   成功退出，于是那两步长期"零用例 PASS"（台账 P08-B 与 P4 第 86 行都记过这个形状）。
   今天加的六步也一样：把探针名改错、把 `-RequireTested` 删掉、或者把证据校验整段拿掉，
   门禁自己照样能打 19/19，所以必须由一个不跑门禁的测试来钉。
2. 双语门禁契约写在 `docs/{en,zh-CN}/verification.md` 里。文档与脚本各改各的没人会发现，
   所以这里按步骤名双向对齐一次。

这个测试**不运行门禁**，只读脚本与文档。
"""

from pathlib import Path
import re
import unittest

REPO = Path(__file__).resolve().parents[2]
GATE = REPO / "scripts" / "verify_pr.ps1"
FOCUS_WRAPPER = REPO / "scripts" / "gate_nofocus.ps1"
# 文档重写后门禁契约落在 verification 篇（按产品能力分篇，不再按开发阶段分篇）。
DOC_EN = REPO / "docs" / "en" / "verification.md"
DOC_ZH = REPO / "docs" / "zh-CN" / "verification.md"

# 步骤清单就是契约本身。增删步骤必须同时改这里、两份文档与 document-pairs.json 的 revision；
# 任何一处漏改，下面的用例都会红，而不是留下"门禁还是绿的但没人验方向"这种状态。
STEPS = [
    "cargo-fmt",
    "cargo-clippy",
    "cargo-test",
    "docs-check",
    "docs-tests",
    "cargo-build-release",
    "probe-a1-recovery",
    "probe-a1-unattended-viewer",
    "probe-tile-gpu-readback",
    "probe-checker-background-gpu-pixels",
    "probe-view-transform-gpu-pixels",
    "probe-fullscreen-gpu-pixels",
    "probe-fullscreen-viewer",
    "probe-tile-rotation-gpu-readback",
    "probe-tile-jpeg-gpu-readback",
    "probe-tile-exif-gpu-readback",
    "probe-webp-gpu-frames",
    "probe-webp-animation-memory",
    "probe-apng-animation-memory",
    "probe-apng-gpu-frames",
    "probe-streaming-memory",
    "probe-wic-band-memory",
    "probe-jump-resize",
    "probe-avif-heic-wic-codec",
    "probe-device-lost-rebuild",
]

STEP_RE = re.compile(r"Invoke-GateStep\s+'([^']+)'")
# 每一步的调用文本（从步骤名到下一个步骤名之间），用来查该步自己带没带守卫。
PROBE_STEPS = [name for name in STEPS if name.startswith("probe-")]

# 探针步骤必须核对的**打印字段**。左边的探针一旦把这些 println 删掉或改口径，门禁就红；
# 这是"跑过不等于证明过"的那道门。
EVIDENCE = {
    "probe-tile-rotation-gpu-readback": ["orientation=90CW", "uv_axis_swap=shader", " passed"],
    "probe-tile-jpeg-gpu-readback": ["worst_delta=0 bad_channels=0"],
    "probe-tile-exif-gpu-readback": ["worst_delta=0", "swap=true", "swap=false"],
    "probe-webp-gpu-frames": ["exact_pixels=96", "exact_pixels=24", "credit_peak=2 final_credits=0"],
    "probe-webp-animation-memory": ["credit_peak=2", "queued_peak=2", "final_credits=0"],
    "probe-apng-animation-memory": [
        "animation_peak=2097152",
        "animation_peak=2621440",
        "animation_peak=33554432",
    ],
    # 98304 = 256×128 × 3 帧（large-rectangles，P6 审阅 F5 并入本步：局部矩形 + OVER + PREVIOUS）。
    "probe-apng-gpu-frames": [
        "exact_pixels=24",
        "exact_pixels=48",
        "exact_pixels=98304",
        "transparent_pixels=",
    ],
    "probe-streaming-memory": ["owned_row_bytes=4161536", "owned_row_bytes=12615680"],
    # 条带内存的判据是产品自报的条带字节数：1024 档 524,288 = 4,096×128，3072 档 1,572,864 =
    # 12,288×128，两档行数同被 128 夹住，所以面积 9 倍只让条带涨 3 倍——钉死这两个数就是钉住
    # "没有物化整帧"。peak_working_set= 仍留一条：它只证明采样脚本确实跑了、读数仍然可见，
    # 但这个全进程指标首轮与后续轮差一个量级（台账 P5），门禁不再拿它的数值设门。
    # 这一组的每条都带上了脚本里的单引号：EVIDENCE 只做子串匹配，不加引号时
    # "owned_row_bytes=1572864" 会被那条更长的组合格式串顺带满足，删掉单独一条校验也不会红
    # （守卫变异实测过：删掉后 50 条用例照样 OK）。带引号才是"一条模式 = 一条 Require-Pattern"。
    "probe-wic-band-memory": [
        "'full_frame_bytes=37748736'",
        "'owned_row_bytes=524288'",
        "'owned_row_bytes=1572864'",
        "'edge=1024 full_frame_bytes=4194304 owned_row_bytes=524288 peak_working_set=\\d+'",
        "'peak_working_set='",
    ],
    # 只钉与 DPI/系统字体无关的两件事实：四档都量到全部 10 个控件，且列表高度逐档递增。
    "probe-jump-resize": ["控件数=10", "列表=", "计数行 y="],
    # AVIF/HEIC 这条在 CI 上走「缺组件」分支，所以只钉与组件是否在场无关的读数：
    # 两份夹具各出现一次 SAMPLE 行、汇总行声明它确实处理了 2 个样本。
    "probe-avif-heic-wic-codec": [
        "'SAMPLE formats-avif-64x48\\.avif open='",
        "'SAMPLE formats-heic-64x48\\.heic open='",
        "'WIC-CODEC-PROBE samples=2 decoded=(\\d+) missing_codec=(\\d+)'",
    ],
    # 设备丢失这条钉的是「像素级等价」而不是「重建没报错」：能出帧不代表新设备装对了东西。
    # seam_fired=1 证明缝只打中一次，present=0x887A0005 证明打中的码正是分类表认账的那个。
    "probe-device-lost-rebuild": [
        "'pixels_compared=1024 equal_against_fresh_renderer=true'",
        "'seam_fired=1 present=0x887A0005'",
        "'Device lost recovery: rebuilt device and swap chain on the same HWND after 1 attempt'",
        # 「旧链必须先销毁」的设备侧读回：两条反向对照都交出原始码，新链确实取得到 back buffer。
        "'SECOND_CHAIN_ON_LIVE_HWND rejected 0x'",
        "'RETAINED_OLD_CHAIN_BLOCKS_CREATE rejected 0x'",
        "'NEW_CHAIN_BACK_BUFFER ok=1'",
    ],
}


class GateContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.text = GATE.read_text(encoding="utf-8")
        cls.steps = STEP_RE.findall(cls.text)

    def test_step_list_matches_contract_exactly_and_in_order(self):
        self.assertEqual(self.steps, STEPS, "verify_pr.ps1 的步骤清单与契约不一致")

    def test_step_count_is_documented_in_both_languages(self):
        count = len(STEPS)
        for path in (DOC_EN, DOC_ZH):
            body = path.read_text(encoding="utf-8")
            # 只钉「数字与契约一致」，不钉措辞：文档可以写 runs / has / in sequence，
            # 但步数变了而文档没跟上，这里必须红。
            # 用 .{0,60} 而不是 [^.]，因为句子中间会出现 `verify_pr.ps1` 这种带句点的文件名。
            if path == DOC_EN:
                pattern = rf"(?is)gate.{{0,60}}\b(?:has|runs|contains)\b {count} steps"
            else:
                pattern = rf"门禁.{{0,60}}(?:共|跑|包含) {count} 步"
            self.assertRegex(body, pattern, f"{path.name} 没写门禁现在是 {count} 步")

    def test_every_step_name_is_named_in_both_documents(self):
        en = DOC_EN.read_text(encoding="utf-8")
        zh = DOC_ZH.read_text(encoding="utf-8")
        for step in STEPS:
            self.assertIn(step, en, f"英文文档没点名步骤 {step}")
            self.assertIn(step, zh, f"中文文档没点名步骤 {step}")

    def test_every_probe_step_requires_executed_tests(self):
        # RequireTested 缺失 = 探针名写错时该步会"零用例 PASS"（分支上真实发生过）。
        # 重复同样不行：PowerShell 调用里同一个开关写两遍会在运行时抛错，
        # 而重复是"照着上一行的样子补守卫"时最容易顺手做出来的动作——本轮自己就做过一次。
        blocks = self._blocks()
        for step in PROBE_STEPS:
            calls = re.findall(r"Invoke-GateStep\s+'" + re.escape(step) + r"'[^\n]*", self.text)
            self.assertEqual(len(calls), 1, f"{step} 被调用了 {len(calls)} 次")
            for call in calls:
                count = call.count("-RequireTested")
                self.assertEqual(count, 1, f"{step} 的 RequireTested 出现了 {count} 次（应为恰好 1 次）")

    def test_probe_steps_are_ignored_tests_not_default_suite(self):
        # 探针必须保持 #[ignore]：否则 `cargo-test` 那一步会把窗口/GUI 探针混进默认套件。
        blocks = self._blocks()
        for step in PROBE_STEPS:
            self.assertIn("--ignored", blocks[step], f"{step} 没有 --ignored，探针会漏进默认套件")
            self.assertIn("--exact", blocks[step], f"{step} 没有 --exact，过滤器可能顺带跑别人")

    def test_new_probe_steps_check_printed_evidence(self):
        blocks = self._blocks()
        for step, patterns in EVIDENCE.items():
            for pattern in patterns:
                self.assertIn(
                    pattern,
                    blocks[step],
                    f"{step} 没有核对打印字段 {pattern!r}；该步退化成\"跑过就算\"",
                )

    def test_band_memory_step_gates_self_reported_bytes_not_process_peak(self):
        # 台账 P5：`peak_working_set` 是子进程的**全进程**指标，同一份代码连跑六轮，首轮 3072 档能
        # 读到 25,169,920、后续轮读到 13,807,616（红轮自报的 owned_row_bytes 与绿轮逐字节相同），
        # 拿它设门就是一条随机变红的判据。所以这一步的判据必须落在自报字节数上，峰值只许打印。
        block = self._blocks()["probe-wic-band-memory"]
        self.assertIn(
            "Require-Pattern $bandMemory 'owned_row_bytes=1572864' 2",
            block,
            "probe-wic-band-memory 没有按最小次数核对 3072 档自报条带字节，判据退化",
        )
        for forbidden in ("$peaks", "Measure-Object -Maximum", "[int64]$_.Groups"):
            self.assertNotIn(
                forbidden,
                block,
                f"probe-wic-band-memory 又把进程峰值抽成数值拿来设门（{forbidden}）；它只能作为信息打印",
            )

    def test_host_side_effect_probes_stay_out_of_the_gate(self):
        # 负责人定的常驻禁区：剪贴板与回收箱探针既不进门禁也不在门禁脚本里被引用。
        for forbidden in ("release_clipboard", "release_recycle"):
            self.assertNotIn(forbidden, self.text, f"门禁引用了宿主副作用探针 {forbidden}")

    def test_verification_root_must_stay_outside_the_repository(self):
        # 探针往 PIXSTRIDE_TEST_ROOT 写合成文件，落在仓库内会污染工作树与快照。
        self.assertIn("Verification root must be outside this repository", self.text)
        self.assertIn("Verification root must not contain reparse points", self.text)

    def test_focus_wrapper_holds_the_lock_and_delegates(self):
        wrapper = FOCUS_WRAPPER.read_text(encoding="utf-8")
        self.assertIn("LockSetForegroundWindow", wrapper)
        self.assertIn("LSFW_LOCK", wrapper)
        self.assertIn("LSFW_UNLOCK", wrapper)
        self.assertIn("verify_pr.ps1", wrapper)
        # 解锁调用必须在 finally 里，否则一次异常就让前台一直锁着。
        # 注意不能只找 "LSFW_UNLOCK" 第一次出现的位置——那是常量声明，本来就在 try 之前；
        # 这里找的是真正那次调用。
        unlock = re.search(r"LockSetForegroundWindow\(\[ForegroundLock\]::LSFW_UNLOCK\)", wrapper)
        self.assertIsNotNone(unlock, "没找到解锁调用")
        self.assertLess(wrapper.index("} finally"), unlock.start(),
                        "解锁不在 finally 里")

    def _blocks(self):
        positions = []
        for step in STEPS:
            match = re.search(r"Invoke-GateStep\s+'" + re.escape(step) + "'", self.text)
            self.assertIsNotNone(match, f"找不到步骤 {step}")
            positions.append((step, match.start()))
        blocks = {}
        for index, (step, start) in enumerate(positions):
            end = positions[index + 1][1] if index + 1 < len(positions) else len(self.text)
            blocks[step] = self.text[start:end]
        return blocks


if __name__ == "__main__":
    unittest.main()
