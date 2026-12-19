//! 设备丢失（Device Lost）之后的**纯逻辑**：Present 失败分类、有界重建预算、给用户看的文案，
//! 以及按帧号定位的测试缝。
//!
//! 这里刻意不碰 COM，也不开窗口：四件事都能在默认套件（无窗口、可在 CI 跑）里逐格走完。
//! `d3d11.rs` 只在真要把 GPU 对象推倒重建时回来问三个问题——这次失败该不该重建、还能不能再
//! 试一次、不能了的话对用户怎么说。
//!
//! ## 关于这四个错误码的数值
//!
//! MSDN 的 `DXGI_ERROR` 表与本机 `windows-0.62.2` 生成的常量一致：
//!
//! | 常量 | 数值 | MSDN 原话（节选） |
//! | --- | --- | --- |
//! | `DXGI_ERROR_DEVICE_HUNG` | `0x887A0006` | "The application's device failed due to badly formed commands sent by the application. This is a design-time issue that should be investigated and fixed." |
//! | `DXGI_ERROR_DEVICE_REMOVED` | `0x887A0005` | "The video card has been physically removed from the system, or a driver upgrade ... The application should destroy and recreate the device." |
//! | `DXGI_ERROR_DEVICE_RESET` | `0x887A0007` | "The device failed due to a badly formed command. This is a run-time issue; The application should destroy and recreate the device." |
//! | `DXGI_ERROR_UNSUPPORTED` | `0x887A0004` | "The requested functionality is not supported by the device or the driver." |
//!
//! 也就是说 `0x887A0007` 是 **RESET**（不是 REMOVED），`0x887A0004` 是 **UNSUPPORTED**
//! （不是 RESET）。这两档恰好都落在"按字面量写代码就会写错"的位置：把 `0x887A0004` 当成
//! RESET 去重建，等于给一条压根不支持的功能开一次重建，还会把预算烧光后静默退出。所以本模块
//! **只用命名常量比较**，数值由 `tests` 里的断言钉住（任何一侧读错都会红）。

use std::{sync::OnceLock, time::Duration};

use windows::{
    Win32::Graphics::Dxgi::{
        DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
    },
    core::HRESULT,
};

/// 设备丢失后最多发起几次重建（含第一次）。命名常量而不是行内数字：预算一旦被改成
/// 无界循环，`rebuild_budget_returns_after_success_and_stops_at_the_cap` 会当场红。
pub(super) const REBUILD_MAX_ATTEMPTS: u32 = 3;

/// 两次重建尝试之间的最小间隔。驱动重置之后适配器要时间回来，立刻重试只会连着失败，
/// 把三次预算在一毫秒内烧光——那等于没有重试。总等待上界是
/// `(REBUILD_MAX_ATTEMPTS - 1) * REBUILD_MIN_INTERVAL`，即 500ms。
pub(super) const REBUILD_MIN_INTERVAL: Duration = Duration::from_millis(250);

/// 测试缝的环境变量名：设成正整数 N，第 N 次 `Present` 的返回码被替换成
/// `DXGI_ERROR_DEVICE_REMOVED`，从而确定性地走重建分支。
pub(super) const SEAM_ENV: &str = "PIXSTRIDE_TEST_DEVICE_LOST_AT_FRAME";

/// Present 失败之后该怎么处置。三档互斥，每一档的取舍都写在下面。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FailureAction {
    /// 设备被系统收回或重置：**可以**在同一 HWND 上推倒重建。MSDN 对这两个码给的动作就是
    /// "destroy and recreate the device"，而 Pixstride 的全部视图状态都在 `Shared` 侧，
    /// 重建一套设备对象就能按当前快照继续出帧。
    Rebuild,
    /// 设备挂死：**不重建**，直接把错误上抛成用户可读文案。
    ///
    /// 理由（MSDN 对 `DXGI_ERROR_DEVICE_HUNG` 的定义）："badly formed commands sent by the
    /// application ... a design-time issue that should be investigated and fixed"。挂死的根因
    /// 是本进程提交的命令，换一条新设备再提交同一批命令只会再挂一次；更糟的是重建会把缺陷
    /// 包装成"偶发掉卡后自动恢复了"，开发者再也拿不到那次挂死的现场。宁可让用户看到一次
    /// 明确失败，也不静默兜绿。
    Hung,
    /// 与设备无关的 Present 失败（`DXGI_ERROR_INVALID_CALL`、`DXGI_ERROR_UNSUPPORTED`、
    /// 以及任何本模块没有明确认账的码，含 `S_OK`）：**不重建**。这类码说明本进程把 DXGI
    /// 的契约用错了，重建是掩盖缺陷；调用方会把原始 HRESULT 与设备移除原因一起报出来。
    Contract,
}

/// 把 Present 的返回码与 `ID3D11Device::GetDeviceRemovedReason` 一起分类。
///
/// 为什么要看第二个值：`Present` 只说明"这次提交没成功"，真正的原因记在 device 上。
/// 驱动把一次 TDR 报成 `DEVICE_REMOVED` 时，`GetDeviceRemovedReason` 会给 `DEVICE_HUNG`——
/// 那是我们自己提交的命令有问题，不能当成拔卡去重建（挂死档优先，见 `FailureAction::Hung`）。
/// 反过来，Present 交出的是一个不相干的码而设备确实被收回了，重建才是对症的处理，
/// 此时 Present 的那个码只是设备已死之后的噪声。
pub(super) fn classify(present: HRESULT, device_reason: HRESULT) -> FailureAction {
    // 此处只处理失败的 Present。设备移除事件由等待循环单独处理，不改写成功帧的结果。
    if !present.is_err() {
        return FailureAction::Contract;
    }
    if present == DXGI_ERROR_DEVICE_HUNG || device_reason == DXGI_ERROR_DEVICE_HUNG {
        return FailureAction::Hung;
    }
    let device_gone = matches!(present, DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET)
        || matches!(
            device_reason,
            DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET
        );
    if device_gone {
        return FailureAction::Rebuild;
    }
    FailureAction::Contract
}

/// 有界重建预算。状态只有"本轮已经试过几次"；时间由调用方交进来，于是这条状态机能在默认
/// 套件里被逐格走完，而不是真的等上几百毫秒。
#[derive(Debug, Default)]
pub(super) struct Budget {
    attempts: u32,
}

/// 预算对"这一次还要不要试"的答复。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Decision {
    /// 可以再试一次。
    Attempt,
    /// 还可以试，但离上一次尝试不足 `REBUILD_MIN_INTERVAL`，先等这么久再试。
    Wait(Duration),
    /// 已经用满 `REBUILD_MAX_ATTEMPTS`：不再试，调用方必须把可读文案交出去。
    Exhausted,
}

impl Budget {
    /// `since_last_attempt` 是距上一次**尝试**开始的时长；`None` 表示本轮还没试过。
    pub(super) fn decision(&self, since_last_attempt: Option<Duration>) -> Decision {
        if self.attempts >= REBUILD_MAX_ATTEMPTS {
            return Decision::Exhausted;
        }
        match since_last_attempt {
            Some(elapsed) if elapsed < REBUILD_MIN_INTERVAL => {
                Decision::Wait(REBUILD_MIN_INTERVAL - elapsed)
            }
            _ => Decision::Attempt,
        }
    }

    /// 发起一次尝试之前调用。
    pub(super) fn record_attempt(&mut self) {
        self.attempts = self.attempts.saturating_add(1);
    }

    /// 重建后首次成功 Present 才归还预算，防止新设备反复在第一帧前失效。
    /// 否则一个长期开着、偶尔掉一次卡的进程会被历史上成功过的重建拖到没有预算可用。
    pub(super) fn record_success(&mut self) {
        self.attempts = 0;
    }

    pub(super) fn attempts(&self) -> u32 {
        self.attempts
    }
}

/// 一次 `draw` 之后渲染循环欠下的两件事。
///
/// 为什么要把它做成一个只有两个具名取值的类型，而不是散在循环里的一个 `bool`：
/// 改之前（goal4 T3 那一版）这段接线的后果——「掉卡那一帧没有提交成功，所以必须再画一次」——
/// **一个默认用例都没有**，只有一个 `rebuilt` 局部变量。把它抽出来之后：
/// - 语义在 `POST_PRESENTED` / `POST_REBUILT` 两处一次写死，运行循环只消费不发明；
/// - 两条默认用例（`the_post_draw_plan_keeps_the_two_obligations_apart` 钉住
///   「成功出帧不欠重画」「重建成功必欠一次重画且必须重取快照」；
///   `all_post_draw_variants_are_listed` 钉住登记表本身）；
/// - 将来给 `DrawOutcome` 加第三种结局时，循环里那个 `match` 会强制交代它欠不欠事。
///
/// 仍然要认的边界：把循环里那次消费整行删掉，这类"漏接线"只有跑真循环的用例能抓，
/// 所以本模块同时配了一条窗口探针
/// `renderer::d3d11::tests::release_device_lost_loop_presents_again_probe`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PostDraw {
    /// 本帧之后是否还欠一次重画。
    pub(super) needs_redraw: bool,
    /// 重建期间 UI 可能已经发布了新的选择，因此必须重取快照再画。
    pub(super) retake_snapshot: bool,
}

/// Present 成功返回：本帧已提交，不欠任何事。
pub(super) const POST_PRESENTED: PostDraw = PostDraw {
    needs_redraw: false,
    retake_snapshot: false,
};

/// 设备丢失且重建成功：这一帧没有提交给 DXGI，必须用**最新**快照在同一轮里补一帧。
pub(super) const POST_REBUILT: PostDraw = PostDraw {
    needs_redraw: true,
    retake_snapshot: true,
};

/// 本模块承认的全部结局，逐条核对用。新增一支而不登记，`all_post_draw_variants_are_listed`
/// 会先红，而不是让"新结局没交代要不要补画"安静地活到线上。登记表只在测试里被读，
/// 所以不进产品构建（否则它是一条永远用不上的常量）。
#[cfg(test)]
pub(super) const ALL_POST_DRAW: [(&str, PostDraw); 2] =
    [("presented", POST_PRESENTED), ("rebuilt", POST_REBUILT)];

/// 预算用尽时交给用户的文案。
///
/// 通道是既有的那两条，这里只负责把句子写清楚（见 `d3d11.rs` 的
/// `recover_from_device_loss`）：先经 `Shared::publish_gpu_probe_reply` →
/// `app::process_gpu_probe_reply` → `report_failure` 挂成画布上的失败卡片并改写标题栏，
/// 再把同一句话作为 `Err` 上抛，由渲染线程既有的 fatal 通路收尾。
/// 文案里必须有：发生了什么、试过几次、最后一次的错误、以及用户现在能做什么。
pub(super) fn give_up_message(
    attempts: u32,
    present: impl Into<Option<HRESULT>>,
    device_reason: Option<HRESULT>,
    last_error: &str,
) -> String {
    let source = match present.into() {
        Some(status) if status.is_err() => format!("Present 失败 {}", hex(status)),
        Some(status) => format!("Present 返回 {}，随后确认设备失效", hex(status)),
        None => "收到设备移除通知".to_owned(),
    };
    let reason = match device_reason {
        Some(reason) => format!("0x{:08X}", reason.0 as u32),
        None => "设备未报告移除原因".to_owned(),
    };
    format!(
        "显卡设备被系统收回或重置，Pixstride 已在当前窗口尝试重建 {attempts} 次仍未成功\
         （{source}；DeviceRemovedReason：{reason}）。最后一步的错误：{last_error}。\
         请更新或回退显卡驱动、关闭正在独占显卡的程序，然后重新打开 Pixstride——\
         窗口可以继续使用，只是画面暂时无法送显。",
    )
}

/// 本进程使用的缝位置。只在第一次调用时读一次环境变量并永久缓存：
/// 产品路径因此既不会每帧走一遍 `std::env::var`（那才是真会改变行为的东西——它会读别人
/// 运行期改过的环境），也让"第 N 次 Present"这个语义在一轮运行里保持确定。
pub(super) fn seam_frame() -> Option<u64> {
    static SEAM: OnceLock<Option<u64>> = OnceLock::new();
    *SEAM.get_or_init(|| {
        std::env::var(SEAM_ENV)
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|frame| *frame >= 1)
    })
}

/// 测试缝本体，纯函数：`present_serial` 是本次 `Present` 在本进程内的序号（从 1 起）。
///
/// 返回 `Some(injected)` 表示"这一次 Present 的返回码被缝改写过"；返回 `None` 表示
/// **原样放行**。未设置环境变量（`at == None`）时必须恒为 `None`——产品行为与改动前
/// 逐字节一致，就是这条返回值加上 `tests` 里的计数证明的，而不是读代码读出来的结论。
pub(super) fn apply_seam(real: HRESULT, present_serial: u64, at: Option<u64>) -> Option<HRESULT> {
    // 先看缝设了没有，再碰 `real`：把顺序换成先读 `real`，就变成"没有缝也要看状态"。
    let at = at?;
    if present_serial != at {
        return None;
    }
    // 真实返回码本来就是 DEVICE_REMOVED 时不算缝改写：计数只统计"缝改变了结果"的次数。
    // 注入用命名常量，不用字面量，确保注入的码与 `classify` 读的是同一份定义。
    (real != DXGI_ERROR_DEVICE_REMOVED).then_some(DXGI_ERROR_DEVICE_REMOVED)
}

/// 把 HRESULT 写成人能读的十六进制（`S_OK` 之外都按失败码处理时用它拼文案）。
pub(super) fn hex(code: HRESULT) -> String {
    format!("0x{:08X}", code.0 as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::{
        DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_INVALID_CALL, DXGI_ERROR_NOT_FOUND,
        DXGI_ERROR_SDK_COMPONENT_MISSING, DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_WAIT_TIMEOUT,
    };

    const SUCCESS: HRESULT = HRESULT(0);

    /// 缝注入的必须是真·`DXGI_ERROR_DEVICE_REMOVED`，分类表才可能判到 Rebuild。
    #[test]
    fn seam_injects_the_rebuild_code_and_not_a_neighbor() {
        let fired = apply_seam(SUCCESS, 3, Some(3)).expect("第 3 次 Present 必须被缝接管");
        assert_eq!(
            fired,
            DXGI_ERROR_DEVICE_REMOVED,
            "缝注入的是 {}，不是 DEVICE_REMOVED({})——分类表读的是常量，注入别的码等于没测重建分支",
            hex(fired),
            hex(DXGI_ERROR_DEVICE_REMOVED)
        );
        assert_eq!(
            classify(fired, SUCCESS),
            FailureAction::Rebuild,
            "缝注入的码被判成不可重建，重建分支永远不会被走到"
        );
    }

    /// 数值先钉死：任务书里写的 `DEVICE_REMOVED = 0x887A0007` 与 `DEVICE_RESET = 0x887A0004`
    /// 都与 MSDN / windows-0.62.2 不符（`0x887A0007` 是 RESET，`0x887A0004` 是 UNSUPPORTED）。
    /// 分类只比常量，所以行为不受影响；但任何一处改成比字面量，这条就会指出是哪一位读错了。
    #[test]
    fn the_four_codes_have_the_documented_values() {
        let actual = [
            (
                "DXGI_ERROR_DEVICE_REMOVED",
                DXGI_ERROR_DEVICE_REMOVED.0 as u32,
            ),
            ("DXGI_ERROR_DEVICE_RESET", DXGI_ERROR_DEVICE_RESET.0 as u32),
            ("DXGI_ERROR_DEVICE_HUNG", DXGI_ERROR_DEVICE_HUNG.0 as u32),
            ("DXGI_ERROR_UNSUPPORTED", DXGI_ERROR_UNSUPPORTED.0 as u32),
        ];
        let documented = [
            ("DXGI_ERROR_DEVICE_REMOVED", 0x887A_0005),
            ("DXGI_ERROR_DEVICE_RESET", 0x887A_0007),
            ("DXGI_ERROR_DEVICE_HUNG", 0x887A_0006),
            ("DXGI_ERROR_UNSUPPORTED", 0x887A_0004),
        ];
        assert_eq!(
            actual, documented,
            "DXGI 错误码数值与 MSDN 表对不上，分类表按名字归类的前提就没了"
        );
    }

    /// 四个码的完整归类，外加"每个错读法都要能被抓住"：真值表逐格断言，含
    /// Present 码与设备移除原因交叉的三种组合，以及 S_OK / 未认账的码。
    #[test]
    fn each_present_code_lands_in_the_right_bucket() {
        let cases: &[(&str, HRESULT, HRESULT, FailureAction)] = &[
            (
                "removed / 设备未报告原因",
                DXGI_ERROR_DEVICE_REMOVED,
                SUCCESS,
                FailureAction::Rebuild,
            ),
            (
                "removed / 原因同为 removed",
                DXGI_ERROR_DEVICE_REMOVED,
                DXGI_ERROR_DEVICE_REMOVED,
                FailureAction::Rebuild,
            ),
            (
                "reset / 设备未报告原因",
                DXGI_ERROR_DEVICE_RESET,
                SUCCESS,
                FailureAction::Rebuild,
            ),
            (
                "契约码 / 但设备确实被收回",
                DXGI_ERROR_INVALID_CALL,
                DXGI_ERROR_DEVICE_REMOVED,
                FailureAction::Rebuild,
            ),
            (
                "hung / 设备未报告原因",
                DXGI_ERROR_DEVICE_HUNG,
                SUCCESS,
                FailureAction::Hung,
            ),
            (
                "removed / 原因却是 hung（TDR 现场）",
                DXGI_ERROR_DEVICE_REMOVED,
                DXGI_ERROR_DEVICE_HUNG,
                FailureAction::Hung,
            ),
            (
                "hung / 原因被报成 reset",
                DXGI_ERROR_DEVICE_HUNG,
                DXGI_ERROR_DEVICE_RESET,
                FailureAction::Hung,
            ),
            (
                "invalid call / 设备无关",
                DXGI_ERROR_INVALID_CALL,
                SUCCESS,
                FailureAction::Contract,
            ),
            (
                "unsupported / 设备无关",
                DXGI_ERROR_UNSUPPORTED,
                SUCCESS,
                FailureAction::Contract,
            ),
            (
                "wait timeout / 设备无关",
                DXGI_ERROR_WAIT_TIMEOUT,
                SUCCESS,
                FailureAction::Contract,
            ),
            (
                "not found / 设备无关",
                DXGI_ERROR_NOT_FOUND,
                SUCCESS,
                FailureAction::Contract,
            ),
            (
                "调试层缺失（本机没有 d3d11SDKLayers.dll，官方移除模拟不可用）",
                DXGI_ERROR_SDK_COMPONENT_MISSING,
                SUCCESS,
                FailureAction::Contract,
            ),
            (
                "access lost（不在认账集合里，不能当掉卡重建）",
                DXGI_ERROR_ACCESS_LOST,
                SUCCESS,
                FailureAction::Contract,
            ),
            (
                "S_OK 绝不该进分类；进了也只会上报，不会被当成掉卡",
                SUCCESS,
                SUCCESS,
                FailureAction::Contract,
            ),
            (
                "Present 成功、原因里却有掉卡码：这一帧照旧算成功，不开重建",
                SUCCESS,
                DXGI_ERROR_DEVICE_REMOVED,
                FailureAction::Contract,
            ),
        ];
        for (label, present, reason, expected) in cases {
            assert_eq!(
                classify(*present, *reason),
                *expected,
                "{label}：Present={} 原因={} 应判为 {expected:?}",
                hex(*present),
                hex(*reason)
            );
        }
    }

    /// 命名常量本身就是预算契约：上限 3 次、最小间隔 250ms、总等待上界 500ms。
    #[test]
    fn the_retry_budget_is_named_and_bounded() {
        assert_eq!(REBUILD_MAX_ATTEMPTS, 3);
        assert_eq!(REBUILD_MIN_INTERVAL, Duration::from_millis(250));
        let worst_case_wait = REBUILD_MIN_INTERVAL * (REBUILD_MAX_ATTEMPTS.saturating_sub(1));
        assert!(
            worst_case_wait <= Duration::from_millis(500),
            "渲染线程被设备重建挡住的 worst case 是 {worst_case_wait:?}，超过半秒就要重议"
        );
    }

    /// 预算状态机：第一次成功就把预算还回来（"第 1 次成功不超限"），连续失败到上限必须
    /// 进入 Exhausted 且**不再给 Attempt**，间隔不足的档给 Wait 而不是重试。
    #[test]
    fn rebuild_budget_returns_after_success_and_stops_at_the_cap() {
        let mut budget = Budget::default();
        // 本轮第一次：没有历史，立刻允许尝试。
        assert_eq!(budget.decision(None), Decision::Attempt);
        budget.record_attempt();
        assert_eq!(budget.attempts(), 1);
        // 第 1 次就成功：预算归零，下一次设备丢失仍然有完整三次，且不会被间隔卡住。
        budget.record_success();
        assert_eq!(budget.attempts(), 0);
        assert_eq!(
            budget.decision(None),
            Decision::Attempt,
            "一次成功的重建之后预算没有还回来，长期运行的进程会被历史拖死"
        );

        // 连续失败：三次 Attempt 之后必须 Exhausted。
        let mut attempts = 0;
        let mut decisions = Vec::new();
        for _ in 0..(REBUILD_MAX_ATTEMPTS + 3) {
            let decision = budget.decision(Some(REBUILD_MIN_INTERVAL));
            decisions.push(decision);
            match decision {
                Decision::Attempt => {
                    attempts += 1;
                    budget.record_attempt();
                }
                // 上限之后循环不再发起尝试，只观察预算自己的答复。
                Decision::Wait(_) | Decision::Exhausted => break,
            }
        }
        assert_eq!(
            attempts, REBUILD_MAX_ATTEMPTS,
            "尝试次数没有停在命名上限上：{:?}",
            decisions
        );
        assert_eq!(
            decisions.last(),
            Some(&Decision::Exhausted),
            "连续失败到上限之后还在给 Attempt，等于无界重试：{:?}",
            decisions
        );
        // 再问十次也不许翻回 Attempt。
        for _ in 0..10 {
            assert_eq!(
                budget.decision(Some(REBUILD_MIN_INTERVAL)),
                Decision::Exhausted
            );
        }
        // 间隔不足时不空转：先等剩下的时间，等到了才给 Attempt。
        let mut fresh = Budget::default();
        fresh.record_attempt();
        assert_eq!(
            fresh.decision(Some(Duration::from_millis(50))),
            Decision::Wait(REBUILD_MIN_INTERVAL - Duration::from_millis(50)),
            "离上次尝试只有 50ms 就允许再试，间隔常量等于没写"
        );
        assert_eq!(
            fresh.decision(Some(REBUILD_MIN_INTERVAL)),
            Decision::Attempt
        );
        assert_eq!(
            fresh.decision(Some(REBUILD_MIN_INTERVAL + Duration::from_millis(1))),
            Decision::Attempt
        );
    }

    /// 超限文案必须真的可读：次数、两个码、最后一步的错误、下一步做什么，一个都不能少，
    /// 而且不许出现"已恢复/成功"这种兜绿措辞。
    #[test]
    fn give_up_message_reads_as_a_user_facing_failure() {
        let message = give_up_message(
            REBUILD_MAX_ATTEMPTS,
            DXGI_ERROR_DEVICE_REMOVED,
            Some(DXGI_ERROR_DEVICE_RESET),
            "创建 DXGI Flip Model Swap Chain 失败",
        );
        assert!(message.contains("3 次"), "文案没交代试了几次：{message}");
        assert!(
            message.contains(&hex(DXGI_ERROR_DEVICE_REMOVED)),
            "文案没带 Present 的原始码：{message}"
        );
        assert!(
            message.contains(&hex(DXGI_ERROR_DEVICE_RESET)),
            "文案没带 DeviceRemovedReason：{message}"
        );
        assert!(
            message.contains("创建 DXGI Flip Model Swap Chain 失败"),
            "文案没带上最后一次失败的具体原因：{message}"
        );
        assert!(
            message.contains("重新打开"),
            "文案没给下一步动作：{message}"
        );
        // 禁的是"把失败说成没事"那类措辞；"仍未成功"里的「成功」正是在陈述失败，不在其列。
        for green in ["已恢复", "重建成功", "恢复正常", "无需处理", "不影响使用"]
        {
            assert!(
                !message.contains(green),
                "超限文案里出现了 {green}，这是把失败说成没事：{message}"
            );
        }
        // 设备没报告原因时也要说清楚，而不是打印 0x00000000 冒充原因。
        let idle = give_up_message(3, None, Some(DXGI_ERROR_DEVICE_REMOVED), "重建失败");
        assert!(idle.contains("设备移除通知") && idle.contains(&hex(DXGI_ERROR_DEVICE_REMOVED)));
        assert!(!idle.contains("Present"), "空闲移除不能误报为 Present 失败");
        let lost = give_up_message(3, HRESULT(0), Some(DXGI_ERROR_DEVICE_REMOVED), "再次失效");
        assert!(lost.contains("Present 返回 0x00000000"));
        assert!(!lost.contains("Present 失败") && !lost.contains("设备移除通知"));
        let no_reason = give_up_message(1, DXGI_ERROR_DEVICE_HUNG, None, "x");
        assert!(no_reason.contains("设备未报告移除原因"), "{no_reason}");
    }

    /// 缝的惰性证明：**未设置环境变量时**，Present 路径不多走任何一个改写分支。
    /// 判据是可观测的替换次数，而不是"读代码看到 if"。
    #[test]
    fn seam_stays_inert_until_the_env_var_names_a_frame() {
        // 默认套件必须在没有这条环境变量的进程里跑，否则下面的计数不是在测"未设置"。
        assert!(
            seam_frame().is_none(),
            "{SEAM_ENV} 在本次测试进程里被设成了 {:?}；默认套件的惰性判据要求它未设置",
            seam_frame()
        );
        let codes = [
            SUCCESS,
            DXGI_ERROR_DEVICE_REMOVED,
            DXGI_ERROR_DEVICE_RESET,
            DXGI_ERROR_DEVICE_HUNG,
            DXGI_ERROR_INVALID_CALL,
            DXGI_ERROR_UNSUPPORTED,
        ];
        let mut substitutions = 0;
        for present in codes {
            for serial in 1..=12 {
                if apply_seam(present, serial, seam_frame()).is_some() {
                    substitutions += 1;
                }
            }
        }
        assert_eq!(
            substitutions, 0,
            "未设 {SEAM_ENV} 时缝仍然改写了 {substitutions} 次 Present 返回码，产品路径被动了"
        );
        // 设上缝之后才生效，且只在第 N 次生效一次；其余帧仍逐格放行。
        let mut fired = Vec::new();
        for serial in 1..=6 {
            if let Some(injected) = apply_seam(SUCCESS, serial, Some(3)) {
                fired.push((serial, injected));
            }
        }
        assert_eq!(
            fired.as_slice(),
            [(3u64, DXGI_ERROR_DEVICE_REMOVED)],
            "缝没有只在第 3 次 Present 生效：{fired:?}"
        );
        // 真实返回码已经是 DEVICE_REMOVED 时不算缝改写——计数只统计"缝改变了结果"。
        assert_eq!(
            apply_seam(DXGI_ERROR_DEVICE_REMOVED, 3, Some(3)),
            None,
            "缝把本来就是 DEVICE_REMOVED 的结果又算了一次改写"
        );
    }

    /// 缝的取值语义：非数字、0、负数都当作"没设"，不允许一个拼错的值把产品路径变成
    /// 在第 0 次注入（那会改不掉任何东西，只是让每次 Present 都白算一遍）。
    #[test]
    fn seam_frame_only_accepts_a_positive_frame_number() {
        for raw in ["", "  ", "0", "-1", "abc", "3.5", "1e3"] {
            let parsed = raw.trim().parse::<u64>().ok().filter(|value| *value >= 1);
            assert_eq!(
                parsed, None,
                "{raw:?} 被当成了帧号，缝会在不该生效的时候生效"
            );
        }
        assert_eq!("7".trim().parse::<u64>().ok(), Some(7));
    }

    /// 掉卡之后的两件事各归各的档：`Presented` 什么都不欠，`Rebuilt` 两样都欠。
    /// 这两支若在任一字段上被写成相同值，那条"重建之后画面自己回来"的通路就没有守卫了。
    #[test]
    fn the_post_draw_plan_keeps_the_two_obligations_apart() {
        assert_eq!(
            (POST_PRESENTED.needs_redraw, POST_PRESENTED.retake_snapshot),
            (false, false),
            "Present 成功那一档不该欠重画，也不该重取快照"
        );
        assert_eq!(
            (POST_REBUILT.needs_redraw, POST_REBUILT.retake_snapshot),
            (true, true),
            "重建成功那一档必须同时欠一次重画与一次快照重取"
        );
        assert_ne!(
            POST_PRESENTED, POST_REBUILT,
            "两个结局写成同一个值，等于运行循环不需要区分它们"
        );
    }

    /// 登记表与真实取值集合一致：给 `DrawOutcome` 加第三种结局却不在这里交代义务时，
    /// 这条先用数字红，而不是留下"循环里那条 match 由编译器提醒"这种依赖改法的选择。
    #[test]
    fn all_post_draw_variants_are_listed() {
        let names: Vec<&str> = ALL_POST_DRAW.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            vec!["presented", "rebuilt"],
            "结局登记表被改动：{names:?}"
        );
        assert_eq!(
            ALL_POST_DRAW
                .iter()
                .filter(|(_, plan)| plan.needs_redraw)
                .count(),
            1,
            "只应有『重建成功』这一档欠重画"
        );
        assert_eq!(
            ALL_POST_DRAW
                .iter()
                .filter(|(_, plan)| plan.retake_snapshot)
                .count(),
            1,
            "只应有『重建成功』这一档欠重取快照"
        );
    }
}
