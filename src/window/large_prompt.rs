//! 首次打开「缓存超过磁盘上限」的大图时那一次询问。
//!
//! 为什么要有这一步：磁盘上限以前只在配置层说话（默认 2 GiB，超了就直接拒绝构建），
//! 界面上只留一句「大图缓存构建失败」。用户看不出这是额度挡住了、这张图要占多少、
//! 能挪去哪块盘，于是把一次正常的额度判断读成程序坏了。这里把那组数字变成一个
//! 可以当场回答的问题：建、去改设置、还是这次不建。
//!
//! 三条设计约束写在这里，免得后来人当它们是随意的：
//!
//! 1. **默认落点是「按推荐建立」**，因为用户此刻的意图就是看这张图；而它只抬本次这张图
//!    的上限，不改设置、不换目录，所以点错也不会留下需要还原的状态。
//! 2. **「以后不再询问」必须同时进设置页**。只在对话框里给勾选、页面上没有反悔的地方，
//!    等于把用户的开关做成单向的（见 `src/window/settings.rs` 的 `CHK_CACHE_ASK` 一行）。
//! 3. **数字全部来自 `page_text` 现拼**，本模块不自己格式化数字：失败卡片与对话框共用
//!    同一份 `OverBudget`，两处各算一遍迟早会算出不一样的数。

use std::path::Path;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Controls::{
    TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TDF_ALLOW_DIALOG_CANCELLATION, TaskDialogIndirect,
};
use windows::Win32::UI::WindowsAndMessaging::IDCANCEL;
use windows::core::BOOL;

use crate::i18n::WideString;
use crate::large::cache::OverBudget;
use crate::page_text;

/// 一 GiB 的字节数。本模块只用来把字节换算成整数 GiB 档位；
/// 给用户看的句子一律由 `page_text` 格式化。
const GIB: u64 = 1024 * 1024 * 1024;

/// 三个动作的按钮号。刻意不用 `IDYES`/`IDNO`：这里不是二选一，
/// 而且「这次不用」必须和「关对话框（Esc / ✕）」落到同一条支路上。
const BUTTON_BUILD: i32 = 101;
const BUTTON_SETTINGS: i32 = 102;
const BUTTON_SKIP: i32 = 103;
/// 用户按 Esc 或点 ✕ 时 `TaskDialogIndirect` 交回的号。与「这次不用」同义，
/// 单独列出来是为了让「关闭就是拒绝」这条约定在代码里看得见，而不是藏在 `_` 分支里。
const CANCEL: i32 = IDCANCEL.0;

/// 用户在对话框里的选择。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    /// 把**这一次**构建的上限提到 `gib` 再建，不写回设置。
    Build { gib: u64 },
    /// 跳到设置窗并停在「大图缓存」页。
    OpenSettings,
    /// 什么都不改，保留失败卡片。
    Skip,
}

/// 一次询问的结果：选了哪个动作，以及勾选框有没有勾上。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Outcome {
    pub(crate) choice: Choice,
    /// 只有 `true` 才允许把 `ask_before_large_cache` 写成 `false`。
    pub(crate) dont_ask: bool,
}

/// 把需要量向上取整成整数 GiB，作为「按推荐建立」的本次上限。
///
/// 返回 `None` 的两种情况都必须让调用方**退回非模态卡片**而不是硬弹一个框：
/// 取整后为 0（需要量小于一 GiB，理论上不会走到这里，因为小于上限就不会被拒）、
/// 或者超过本次专用的上限档位。弹一个「按推荐建立」然后立刻失败的框，
/// 比不弹更让用户困惑。
pub(crate) fn raise_gib(needed_bytes: u64) -> Option<u64> {
    let whole = needed_bytes / GIB;
    let raised = if needed_bytes.is_multiple_of(GIB) {
        whole
    } else {
        whole.checked_add(1)?
    };
    (1..=crate::large::worker::THIS_BUILD_GIB_MAX)
        .contains(&raised)
        .then_some(raised)
}

/// 关掉询问以后，能不能按推荐上限自动建。
///
/// 条件是「那一卷确实装得下，而且留得出一成半余量」。读不到可用空间时算**不满足**：
/// 我们不知道会不会写到一半盘满，那种失败比先在卡片上写清数字更难解释。
pub(crate) fn auto_build_fits(facts: &OverBudget) -> bool {
    let Some(free) = facts.volume_free_bytes else {
        return false;
    };
    // 需要量 × 1.25，全程 checked，避免极大值回绕成一个小数把闸门打开。
    let margin = facts.needed_bytes / 4;
    let Some(need) = facts.needed_bytes.checked_add(margin) else {
        return false;
    };
    free >= need
}

/// 这条超限答复要不要由询问流程接管：要么弹窗，要么（用户已关掉询问时）直接按推荐建。
///
/// 关掉询问那一支不看 `modal_active`：它不弹任何窗口，只是补发一个构建任务，
/// 不会跟别的模态框抢焦点。
pub(crate) fn ask_enabled_and_not_spent(
    ask_before: bool,
    modal_active: bool,
    prompted: Option<(u64, &Path)>,
    generation: u64,
    path: &Path,
) -> bool {
    let already =
        matches!(prompted, Some((seen, seen_path)) if seen == generation && seen_path == path);
    if already {
        return false;
    }
    if ask_before {
        // 有别的模态在跑就先不弹，也**不记入已问过**（调用方只在真接管时才记账）。
        return !modal_active;
    }
    true
}

/// 把 `TaskDialogIndirect` 按下的按钮号翻成决策。
///
/// `IDCANCEL`（Esc、✕、以及系统关闭）与「这次不用」同义：都是不改任何东西。
/// 未知按钮号一律按 `Skip` 处理——宁可什么都不做，也不要替用户建一个他没要的缓存。
/// `raise` 为 `None` 时「按推荐建立」退回 `Skip`，与 [`raise_gib`] 的约定对齐。
pub(crate) fn choice_for(pressed: i32, raise: Option<u64>) -> Choice {
    if pressed == CANCEL || pressed == BUTTON_SKIP {
        return Choice::Skip;
    }
    match pressed {
        BUTTON_BUILD => raise.map_or(Choice::Skip, |gib| Choice::Build { gib }),
        BUTTON_SETTINGS => Choice::OpenSettings,
        // 认不出来的按钮号不许替用户建缓存。
        _ => Choice::Skip,
    }
}

/// 弹那一次询问。返回 `None` 表示对话框没能创建（`TaskDialogIndirect` 失败），
/// 调用方据此保留失败卡片并照常收尾——**不能**把「弹不出来」当成「用户点了不建」，
/// 那会让下一次同样的超限又静默地什么都不发生。
///
/// 调用方负责用 `animation_dialog(true)` / `end_dialog` 把这里括起来：
/// 期间在泵消息，必须让别处知道 UI 线程正被一个模态框占着。
pub(crate) fn show(owner: HWND, facts: &OverBudget, raise: u64) -> Option<Outcome> {
    let title = WideString::new(page_text::p(page_text::PageKey::LargePromptTitle));
    let heading = WideString::new(&page_text::over_budget_prompt_heading(facts));
    let body = WideString::new(&page_text::over_budget_prompt_body(facts, raise));
    let build = WideString::new(page_text::p(page_text::PageKey::LargePromptBuild));
    let open_settings = WideString::new(page_text::p(page_text::PageKey::LargePromptOpenSettings));
    let skip = WideString::new(page_text::p(page_text::PageKey::LargePromptSkip));
    let dont_ask = WideString::new(page_text::p(page_text::PageKey::LargePromptDontAskAgain));
    let buttons = [
        TASKDIALOG_BUTTON {
            nButtonID: BUTTON_BUILD,
            pszButtonText: build.pcwstr(),
        },
        TASKDIALOG_BUTTON {
            nButtonID: BUTTON_SETTINGS,
            pszButtonText: open_settings.pcwstr(),
        },
        TASKDIALOG_BUTTON {
            nButtonID: BUTTON_SKIP,
            pszButtonText: skip.pcwstr(),
        },
    ];
    let config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        pszWindowTitle: title.pcwstr(),
        pszMainInstruction: heading.pcwstr(),
        pszContent: body.pcwstr(),
        pButtons: buttons.as_ptr(),
        cButtons: buttons.len() as u32,
        // 三个动作都是这一屏的正当选项，所以不用任何通用按钮；
        // 默认焦点落在「按推荐建立」，因为用户此刻的意图就是看这张图。
        nDefaultButton: BUTTON_BUILD,
        pszVerificationText: dont_ask.pcwstr(),
        // 允许没有「取消」按钮也能关窗：否则 Esc 被吞掉，键盘用户走不出去。
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION,
        ..Default::default()
    };
    let mut pressed = 0i32;
    let mut verified = BOOL(0);
    // SAFETY: config 与 buttons 里所有宽字符串指针在本次同步调用期间保持有效
    // （它们都由本函数持有，直到 TaskDialogIndirect 返回）；pressed 与 verified 是
    // 栈上可写位置，生命周期同样覆盖调用。
    let hr = unsafe {
        TaskDialogIndirect(
            &raw const config,
            Some(&raw mut pressed),
            None,
            Some(&raw mut verified),
        )
    };
    if hr.is_err() {
        return None;
    }
    Some(Outcome {
        choice: choice_for(
            pressed,
            // 用户点了建立就必须给得出本次上限；给不出说明取整越界，退回 Skip。
            Some(raise),
        ),
        dont_ask: verified.as_bool(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::large::volume::MediaKind;
    use std::path::PathBuf;

    fn facts(needed: u64, limit: u64) -> OverBudget {
        OverBudget {
            needed_bytes: needed,
            limit_bytes: limit,
            cache_dir: PathBuf::from("cache"),
            volume_free_bytes: Some(500 * GIB),
            free_space_error: None,
            suggestion: Some(crate::large::cache::VolumeSuggestion {
                letter: 'E',
                media: MediaKind::SolidState,
                free_bytes: Some(500 * GIB),
            }),
        }
    }

    #[test]
    fn raise_rounds_up_to_whole_gibibytes() {
        // 恰好整倍：不再加一档。
        assert_eq!(raise_gib(3 * GIB), Some(3));
        // 差一个字节也要多给一整 GiB，否则照样超限。
        assert_eq!(raise_gib(3 * GIB + 1), Some(4));
        assert_eq!(raise_gib(8_224_825_689), Some(8));
    }

    #[test]
    fn raise_refuses_zero_and_out_of_range_without_panicking() {
        assert_eq!(raise_gib(0), None);
        // 小于 1 GiB 的需要量走不到超限这一档（磁盘上限最小就是 1 GiB），
        // 但万一走到也只能给 1 档：给 0 会被预算闸判非法，于是「按推荐建立」必然失败。
        assert_eq!(raise_gib(GIB - 1), Some(1));
        // 接近 u64 上界时不得回绕成一个小值。
        assert_eq!(raise_gib(u64::MAX), None);
        assert_eq!(raise_gib(u64::MAX - 1), None);
        // 超出本次专用档位（1 Mi GiB 量级）同样拒出去。
        assert_eq!(
            raise_gib(crate::large::worker::THIS_BUILD_GIB_MAX * GIB + 1),
            None
        );
    }

    #[test]
    fn taking_over_is_decided_by_opt_out_and_not_by_modality_when_auto() {
        let path = Path::new(concat!("C:", "\\images\\big.png"));
        // 开着询问、无模态、没问过：接管（会弹窗）。
        assert!(ask_enabled_and_not_spent(true, false, None, 7, path));
        // 开着询问但有模态：不接管，也轮不到记账。
        assert!(!ask_enabled_and_not_spent(true, true, None, 7, path));
        // 同一代际同一路径问过第二次：两条路都不再接管，避免重复弹窗与重复建任务。
        let spent = Some((7, path));
        assert!(!ask_enabled_and_not_spent(true, false, spent, 7, path));
        assert!(!ask_enabled_and_not_spent(false, false, spent, 7, path));
        // 关掉询问后第一张超限图仍要接管，此时不弹窗、不记账之外不再看模态状态。
        assert!(ask_enabled_and_not_spent(false, true, None, 7, path));
        // 真又开了一次这张图（新代际）要再接管；换图也是。
        assert!(ask_enabled_and_not_spent(true, false, spent, 8, path));
        let other = Path::new(concat!("C:", "\\images\\other.png"));
        assert!(ask_enabled_and_not_spent(true, false, spent, 7, other));
    }

    #[test]
    fn auto_build_needs_room_it_can_count() {
        let mut sample = facts(8 * GIB, 2 * GIB);
        // 装得下且留出一成半余量：可以自动建。
        sample.volume_free_bytes = Some(20 * GIB);
        assert!(auto_build_fits(&sample));
        // 刚好等于需要量（余量不足）：不自动建。
        sample.volume_free_bytes = Some(8 * GIB);
        assert!(!auto_build_fits(&sample));
        // 读不出来：不算「有空间」，交回失败卡片把数字说清楚。
        sample.volume_free_bytes = None;
        assert!(!auto_build_fits(&sample));
        // 需要量大到乘 1.25 会溢出时也不得放行。
        sample.needed_bytes = u64::MAX - 1;
        sample.volume_free_bytes = Some(u64::MAX);
        assert!(!auto_build_fits(&sample));
    }

    #[test]
    fn cancel_and_unknown_buttons_change_nothing() {
        let raised = Some(raise_gib(8 * GIB).unwrap());
        assert_eq!(choice_for(BUTTON_BUILD, raised), Choice::Build { gib: 8 });
        assert_eq!(choice_for(BUTTON_SETTINGS, raised), Choice::OpenSettings);
        assert_eq!(choice_for(BUTTON_SKIP, raised), Choice::Skip);
        assert_eq!(choice_for(IDCANCEL.0, raised), Choice::Skip);
        // 认不出来的按钮号不许替用户建缓存。
        assert_eq!(choice_for(4242, raised), Choice::Skip);
        // 本次上限给不出时，点「建立」退回不改任何东西。
        assert_eq!(choice_for(BUTTON_BUILD, None), Choice::Skip);
    }

    #[test]
    fn dialog_text_comes_from_the_same_facts_as_the_card() {
        // 标题与正文都只吃这一份 OverBudget：卡片上的数字和对话框里的数字同源，
        // 谁也不许自己再格式化一遍。
        let sample = facts(8 * GIB + 1, 2 * GIB);
        let heading = crate::i18n::with_locale(crate::i18n::Locale::En, || {
            page_text::over_budget_prompt_heading(&sample)
        });
        assert!(heading.contains("8.0"), "{heading}");
        assert!(heading.contains("2"), "{heading}");
        let body = crate::i18n::with_locale(crate::i18n::Locale::En, || {
            page_text::over_budget_prompt_body(&sample, 9)
        });
        assert!(body.contains('9'), "{body}");
        assert!(body.contains('E'), "{body}");
    }
}
