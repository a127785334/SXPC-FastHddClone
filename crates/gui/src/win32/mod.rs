//! 原生 Win32/GDI 主視窗、雙緩衝繪製、事件派送與對烤背景工作執行緒。
//!
//! 安全性與穩定性設計重點：
//! - `PANEL_BRUSH` 獨立於 `APP_STATE` 之外，確保 `WM_CTLCOLORSTATIC` 永遠不借用 `APP_STATE`。
//! - 所有 `APP_STATE` 借用一律使用 `try_borrow` / `try_borrow_mut`，並在呼叫任何可能觸發
//!   同步訊息派送的 Win32 API（`MoveWindow`、`SendMessageW`、`EnableWindow`、`MessageBoxW`、
//!   `InvalidateRect` 等）**之前**釋放借用，徹底杜絕 `RefCell` 重入閃退。
//! - `wnd_proc` 全程以 `catch_unwind` 包覆，並安裝全域 panic hook 寫入 `%TEMP%\SXPC-FastHddClone-crash.log`
//!   及顯示錯誤對話框（非 `--smoke-test` 模式），絕不靜默閃退。

mod about_dialog;
mod banner;
mod controls;
mod disk_canvas;
mod m2_tools;
mod qr_sxpc;
mod theme;
mod winpe_dialog;

use about_dialog::{decode_business_card_bgra, show_about_dialog_window};
use banner::draw_hero_banner;
use controls::{draw_bottom_panel, ProgressView};
use disk_canvas::{draw_disk_canvas, hit_test_disk_card, total_content_height};
use fast_hdd_clone_core::disk::windows_disk::{
    enumerate_physical_disks, is_running_as_admin, is_winpe_environment, WindowsRawDisk,
};
use fast_hdd_clone_core::disk::{BlockDevice, DiskInfo};
use fast_hdd_clone_core::engine::vss_hot_clone::VssHotSourceDevice;
use fast_hdd_clone_core::engine::windows_boot::{
    extend_ntfs_volume_windows, repair_cloned_disk_boot_windows,
};
use fast_hdd_clone_core::engine::{
    clone_1to1, execute_smart_clone, plan_smart_clone, validate_clone_safety, BadSectorPolicy,
    CloneOptions, CloneReport, SmartCloneMode, SmartCloneOptions, SmartCloneReport,
};
use fast_hdd_clone_core::partition::align_shift::{
    execute_align_shift, plan_align_shift, AlignShiftOptions, AlignShiftReport,
};
use fast_hdd_clone_core::simd::{detect_cpu_isa, CpuIsaInfo};
use fast_hdd_clone_core::text_zhtw::{format_bytes_human, to_utf16_null};
use fast_hdd_clone_core::{verify_brand_integrity, version_badge, APP_FULL_TITLE};
use m2_tools::{
    run_convert_mbr_gpt_workflow, run_create_or_format_workflow, run_init_disk_workflow,
};
use qr_sxpc::qr_matrix_dimensions;
use std::cell::{Cell, RefCell};
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use theme::{
    disable_visual_theme, draw_line, fill_rect_color, get_window_dpi, scale_px, FontSet,
    C_BG_PANEL, C_BG_WINDOW, C_BORDER_SUBTLE, C_TEXT_PRIMARY,
};
use windows_sys::Win32::Foundation::{
    GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC,
    DeleteObject, EndPaint, GetDC, GetDeviceCaps, InvalidateRect, ReleaseDC, SelectObject,
    SetBkColor, SetTextColor, UpdateWindow, HBRUSH, HDC, LOGPIXELSX, PAINTSTRUCT, SRCCOPY,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW, KillTimer,
    LoadCursorW, LoadIconW, MessageBoxW, MoveWindow, PostMessageW, PostQuitMessage,
    RegisterClassExW, SendMessageW, SetTimer, ShowWindow, SystemParametersInfoW, TranslateMessage,
    BM_GETCHECK, BS_AUTOCHECKBOX, BS_PUSHBUTTON, CBN_SELCHANGE, CBS_DROPDOWNLIST, CB_ADDSTRING,
    CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CS_HREDRAW, CS_VREDRAW, IDC_ARROW, IDYES,
    MB_ICONERROR, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_YESNO, MSG, SPI_GETWORKAREA,
    SW_SHOW, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLORSTATIC, WM_DESTROY, WM_ERASEBKGND,
    WM_LBUTTONDOWN, WM_MOUSEWHEEL, WM_PAINT, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CHILD,
    WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use winpe_dialog::show_winpe_dialog_window;

// 控制項 ID 與自訂訊息
const ID_BTN_REFRESH: isize = 1001;
const ID_BTN_START: isize = 1002;
const ID_BTN_CANCEL: isize = 1003;
const ID_BTN_ABOUT: isize = 1004;
const ID_BTN_INIT: isize = 1005;
const ID_BTN_CONVERT: isize = 1006;
const ID_BTN_FORMAT: isize = 1007;
const ID_BTN_REPAIR_BOOT: isize = 1008;
const ID_BTN_ALIGN_4K: isize = 1009;
const ID_CB_SOURCE: isize = 1010;
const ID_CB_TARGET: isize = 1011;
const ID_CB_MODE: isize = 1012;
const ID_BTN_WINPE: isize = 1013;
const ID_CHK_BAD_SECTOR: isize = 1020;
const ID_CHK_VERIFY: isize = 1021;
const ID_CHK_CLEAN_ZERO: isize = 1022;
const ID_CHK_VSS_HOT: isize = 1023;

const TIMER_POLL_PROGRESS: usize = 2001;
const TIMER_SMOKE_EXIT: usize = 2002;
const WM_APP_INITIAL_SCAN: u32 = 0x8001;
const BM_SETCHECK: u32 = 0x00F1;
const WM_SETFONT: u32 = 0x0030;

const BANNER_H_BASE: i32 = 106;
const TOOLBAR_H_BASE: i32 = 44;
const BOTTOM_H_BASE: i32 = 218;
const BST_CHECKED: usize = 1;

static SMOKE_MODE: AtomicBool = AtomicBool::new(false);
static PANIC_OCCURRED: AtomicBool = AtomicBool::new(false);
static SMOKE_OK: AtomicBool = AtomicBool::new(false);
static PAINT_COUNT: AtomicUsize = AtomicUsize::new(0);
static SMOKE_TICKS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
struct ChildHandles {
    hwnd: HWND,
    btn_refresh: HWND,
    btn_start: HWND,
    btn_cancel: HWND,
    btn_init: HWND,
    btn_convert: HWND,
    btn_format: HWND,
    btn_repair_boot: HWND,
    btn_align_4k: HWND,
    btn_winpe: HWND,
    btn_about: HWND,
    cb_source: HWND,
    cb_target: HWND,
    cb_mode: HWND,
    chk_bad_sector: HWND,
    chk_verify: HWND,
    chk_clean_zero: HWND,
    chk_vss_hot: HWND,
}

enum FinishedJob {
    Clone1to1(CloneReport, Vec<String>),
    SmartClone(SmartCloneReport, Vec<String>),
    Align4k(AlignShiftReport),
}

struct SharedWorkerState {
    progress: ProgressView,
    finished_job: Option<FinishedJob>,
    finished_error: Option<String>,
    running: bool,
}

struct AppState {
    handles: ChildHandles,
    dpi: u32,
    fonts: FontSet,
    is_winpe: bool,
    is_admin: bool,
    cpu_isa: CpuIsaInfo,
    disks: Vec<DiskInfo>,
    source_idx: Option<usize>,
    target_idx: Option<usize>,
    scroll_y: i32,
    scan_completed: bool,
    worker: Arc<Mutex<SharedWorkerState>>,
    cancel_flag: Option<Arc<AtomicBool>>,
    progress_view: ProgressView,
}

struct SmokeConfig {
    enabled: bool,
    log_path: PathBuf,
}

thread_local! {
    /// 獨立儲存深色面板畫刷，`WM_CTLCOLORSTATIC` 永不借用 `APP_STATE`，避免重入 panic。
    static PANEL_BRUSH: Cell<HBRUSH> = const { Cell::new(null_mut()) };
    static APP_STATE: RefCell<Option<AppState>> = const { RefCell::new(None) };
    static SMOKE_LOG_PATH: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

fn crash_log_path() -> PathBuf {
    std::env::temp_dir().join("SXPC-FastHddClone-crash.log")
}

fn write_crash_log(detail: &str) {
    let path = crash_log_path();
    let content = format!("{} {}\n{}\n", APP_FULL_TITLE, version_badge(), detail);
    let _ = fs::write(&path, content);
}

fn msg_box(hwnd: HWND, title: &str, body: &str, flags: u32) -> i32 {
    let t = to_utf16_null(title);
    let b = to_utf16_null(body);
    unsafe { MessageBoxW(hwnd, b.as_ptr(), t.as_ptr(), flags) }
}

fn send_font(ctrl: HWND, font: windows_sys::Win32::Graphics::Gdi::HFONT) {
    if !ctrl.is_null() {
        unsafe {
            SendMessageW(ctrl, WM_SETFONT, font as WPARAM, 1);
        }
    }
}

fn create_child(
    parent: HWND,
    hinst: HINSTANCE,
    class: &str,
    text: &str,
    style: u32,
    id: isize,
    font: windows_sys::Win32::Graphics::Gdi::HFONT,
) -> HWND {
    let cls_w = to_utf16_null(class);
    let txt_w = to_utf16_null(text);
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            cls_w.as_ptr(),
            txt_w.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            0,
            0,
            100,
            24,
            parent,
            id as _,
            hinst,
            null(),
        )
    };
    send_font(hwnd, font);
    hwnd
}

fn calc_rects(client: &RECT, dpi: u32) -> (RECT, RECT, RECT, RECT) {
    let banner_h = scale_px(BANNER_H_BASE, dpi);
    let toolbar_h = scale_px(TOOLBAR_H_BASE, dpi);
    let bottom_h = scale_px(BOTTOM_H_BASE, dpi);

    let banner_r = RECT {
        left: 0,
        top: 0,
        right: client.right,
        bottom: banner_h,
    };
    let toolbar_r = RECT {
        left: 0,
        top: banner_h,
        right: client.right,
        bottom: banner_h + toolbar_h,
    };
    let bottom_top = (client.bottom - bottom_h).max(toolbar_r.bottom + scale_px(100, dpi));
    let canvas_r = RECT {
        left: 0,
        top: toolbar_r.bottom,
        right: client.right,
        bottom: bottom_top,
    };
    let bottom_r = RECT {
        left: 0,
        top: bottom_top,
        right: client.right,
        bottom: client.bottom,
    };
    (banner_r, toolbar_r, canvas_r, bottom_r)
}

/// 僅使用 `Copy` 控制項控制代碼調整版面，不在呼叫 `MoveWindow` 時持有 `APP_STATE` 借用。
fn layout_children(handles: ChildHandles, dpi: u32) {
    let mut client: RECT = unsafe { std::mem::zeroed() };
    unsafe {
        GetClientRect(handles.hwnd, &mut client);
    }
    let (_banner_r, toolbar_r, _canvas_r, bottom_r) = calc_rects(&client, dpi);
    let pad = scale_px(16, dpi);
    let btn_h = scale_px(28, dpi);
    let btn_y = toolbar_r.top + (toolbar_r.bottom - toolbar_r.top - btn_h) / 2;

    // 全部使用 bRepaint = 0，完成後統一 InvalidateRect，避免同步重繪觸發訊息重入
    unsafe {
        let mut x = pad;
        let gap = scale_px(6, dpi);
        MoveWindow(handles.btn_refresh, x, btn_y, scale_px(82, dpi), btn_h, 0);
        x += scale_px(82, dpi) + gap;
        MoveWindow(handles.btn_start, x, btn_y, scale_px(100, dpi), btn_h, 0);
        x += scale_px(100, dpi) + gap;
        MoveWindow(handles.btn_cancel, x, btn_y, scale_px(56, dpi), btn_h, 0);
        x += scale_px(56, dpi) + scale_px(8, dpi);

        // M2 / M3 / M4 / M5 磁碟整備與 WinPE 工具按鈕群
        MoveWindow(handles.btn_init, x, btn_y, scale_px(92, dpi), btn_h, 0);
        x += scale_px(92, dpi) + gap;
        MoveWindow(handles.btn_convert, x, btn_y, scale_px(116, dpi), btn_h, 0);
        x += scale_px(116, dpi) + gap;
        MoveWindow(handles.btn_format, x, btn_y, scale_px(86, dpi), btn_h, 0);
        x += scale_px(86, dpi) + gap;
        MoveWindow(
            handles.btn_repair_boot,
            x,
            btn_y,
            scale_px(82, dpi),
            btn_h,
            0,
        );
        x += scale_px(82, dpi) + gap;
        MoveWindow(handles.btn_align_4k, x, btn_y, scale_px(92, dpi), btn_h, 0);
        x += scale_px(92, dpi) + gap;
        MoveWindow(handles.btn_winpe, x, btn_y, scale_px(128, dpi), btn_h, 0);

        let about_w = scale_px(136, dpi);
        MoveWindow(
            handles.btn_about,
            client.right - pad - about_w,
            btn_y,
            about_w,
            btn_h,
            0,
        );

        let cb_x = pad + scale_px(136, dpi);
        let cb_w = (client.right - pad - cb_x).max(scale_px(200, dpi));
        MoveWindow(
            handles.cb_source,
            cb_x,
            bottom_r.top + scale_px(8, dpi),
            cb_w,
            scale_px(260, dpi),
            0,
        );
        MoveWindow(
            handles.cb_target,
            cb_x,
            bottom_r.top + scale_px(40, dpi),
            cb_w,
            scale_px(260, dpi),
            0,
        );
        MoveWindow(
            handles.cb_mode,
            cb_x,
            bottom_r.top + scale_px(72, dpi),
            cb_w,
            scale_px(200, dpi),
            0,
        );

        let chk_y = bottom_r.top + scale_px(108, dpi);
        let chk_h = scale_px(24, dpi);
        MoveWindow(
            handles.chk_bad_sector,
            pad,
            chk_y,
            scale_px(164, dpi),
            chk_h,
            0,
        );
        MoveWindow(
            handles.chk_verify,
            pad + scale_px(172, dpi),
            chk_y,
            scale_px(244, dpi),
            chk_h,
            0,
        );
        MoveWindow(
            handles.chk_clean_zero,
            pad + scale_px(424, dpi),
            chk_y,
            scale_px(282, dpi),
            chk_h,
            0,
        );
        MoveWindow(
            handles.chk_vss_hot,
            pad + scale_px(714, dpi),
            chk_y,
            scale_px(252, dpi),
            chk_h,
            0,
        );
        InvalidateRect(handles.hwnd, null(), 0);
    }
}

fn format_disk_combo_label(d: &DiskInfo) -> String {
    let sys = if d.is_system_disk { " [系統碟]" } else { "" };
    format!(
        "磁碟 {} ({}) — {} [{} / {}]{}",
        d.index,
        d.bus_type.label_zh(),
        d.model,
        format_bytes_human(d.size_bytes),
        d.partition_table.style.label_zh(),
        sys
    )
}

fn set_controls_enabled(handles: ChildHandles, running: bool, is_winpe: bool) {
    let idle = if running { 0 } else { 1 };
    let busy = if running { 1 } else { 0 };
    let vss_idle = if running || is_winpe { 0 } else { 1 };
    unsafe {
        EnableWindow(handles.btn_refresh, idle);
        EnableWindow(handles.btn_start, idle);
        EnableWindow(handles.btn_init, idle);
        EnableWindow(handles.btn_convert, idle);
        EnableWindow(handles.btn_format, idle);
        EnableWindow(handles.btn_repair_boot, idle);
        EnableWindow(handles.btn_align_4k, idle);
        EnableWindow(handles.btn_winpe, idle);
        EnableWindow(handles.cb_source, idle);
        EnableWindow(handles.cb_target, idle);
        EnableWindow(handles.cb_mode, idle);
        EnableWindow(handles.chk_bad_sector, idle);
        EnableWindow(handles.chk_verify, idle);
        EnableWindow(handles.chk_clean_zero, idle);
        EnableWindow(handles.chk_vss_hot, vss_idle);
        EnableWindow(handles.btn_cancel, busy);
    }
}

/// 掃描實體磁碟並更新 UI 狀態；所有 `SendMessageW` / `InvalidateRect` 都在釋放 `APP_STATE` 借用後執行。
fn refresh_disks_unborrowed() {
    let disks = enumerate_physical_disks();
    let labels: Vec<Vec<u16>> = disks
        .iter()
        .map(|d| to_utf16_null(&format_disk_combo_label(d)))
        .collect();

    let mut handles_opt: Option<ChildHandles> = None;
    let mut source_idx: Option<usize> = None;
    let mut target_idx: Option<usize> = None;

    APP_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            if let Some(state) = guard.as_mut() {
                handles_opt = Some(state.handles);
                state.scroll_y = 0;
                state.scan_completed = true;
                if !disks.is_empty() {
                    source_idx = Some(0);
                    target_idx = if disks.len() > 1 { Some(1) } else { None };
                    state.progress_view.status_message = format!(
                        "已掃描到 {} 顆實體硬碟，請選擇來源、目標與對烤模式（支援 1:1 / 小烤大 / 大烤小）。",
                        disks.len()
                    );
                } else {
                    state.progress_view.status_message = if state.is_admin {
                        "目前未偵測到實體硬碟。".to_string()
                    } else {
                        "目前未以系統管理員身分執行，請右鍵「以系統管理員身分執行」以存取實體磁碟。"
                            .to_string()
                    };
                }
                state.source_idx = source_idx;
                state.target_idx = target_idx;
                state.disks = disks;
                state.progress_view.is_error = false;
                state.progress_view.is_done = false;
            }
        }
    });

    if let Some(handles) = handles_opt {
        unsafe {
            SendMessageW(handles.cb_source, CB_RESETCONTENT, 0, 0);
            SendMessageW(handles.cb_target, CB_RESETCONTENT, 0, 0);
            for label in &labels {
                SendMessageW(handles.cb_source, CB_ADDSTRING, 0, label.as_ptr() as LPARAM);
                SendMessageW(handles.cb_target, CB_ADDSTRING, 0, label.as_ptr() as LPARAM);
            }
            if let Some(si) = source_idx {
                SendMessageW(handles.cb_source, CB_SETCURSEL, si, 0);
            }
            if let Some(ti) = target_idx {
                SendMessageW(handles.cb_target, CB_SETCURSEL, ti, 0);
            }
            InvalidateRect(handles.hwnd, null(), 0);
        }
    }
}

fn start_clone_unborrowed() {
    // 第一階段：短暫借用擷取必要資料，隨後立刻釋放借用再顯示 MessageBoxW
    let snap = APP_STATE.with(|cell| {
        let Ok(guard) = cell.try_borrow() else {
            return None;
        };
        let state = guard.as_ref()?;
        Some((
            state.handles,
            state.is_winpe,
            state.source_idx,
            state.target_idx,
            state.source_idx.and_then(|i| state.disks.get(i).cloned()),
            state.target_idx.and_then(|i| state.disks.get(i).cloned()),
            Arc::clone(&state.worker),
        ))
    });

    let Some((handles, is_winpe, si_opt, ti_opt, src_opt, dst_opt, worker_state)) = snap else {
        return;
    };

    if si_opt.is_none() || ti_opt.is_none() {
        msg_box(
            handles.hwnd,
            APP_FULL_TITLE,
            "請先選擇來源硬碟與目標硬碟。",
            MB_OK | MB_ICONWARNING,
        );
        return;
    }
    let (Some(src_info), Some(dst_info)) = (src_opt, dst_opt) else {
        return;
    };

    let mode_sel = unsafe { SendMessageW(handles.cb_mode, CB_GETCURSEL, 0, 0) };
    let smart_mode = match mode_sel {
        1 => Some(SmartCloneMode::SmallToLarge),
        2 => Some(SmartCloneMode::LargeToSmall),
        _ => None,
    };
    let allow_truncate = matches!(smart_mode, Some(SmartCloneMode::LargeToSmall));

    let safety = match validate_clone_safety(&src_info, &dst_info, is_winpe, allow_truncate) {
        Ok(s) => s,
        Err(e) => {
            msg_box(
                handles.hwnd,
                "安全防護攔截",
                &e.to_string(),
                MB_OK | MB_ICONERROR,
            );
            return;
        }
    };

    let skip_bad =
        unsafe { SendMessageW(handles.chk_bad_sector, BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;
    let verify =
        unsafe { SendMessageW(handles.chk_verify, BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;
    let clean_zero =
        unsafe { SendMessageW(handles.chk_clean_zero, BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;
    let use_vss = !is_winpe
        && unsafe { SendMessageW(handles.chk_vss_hot, BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;

    let bad_policy = if skip_bad {
        BadSectorPolicy::SkipAndZero { max_retries: 2 }
    } else {
        BadSectorPolicy::Abort
    };

    let mut confirm = if let Some(sm) = smart_mode {
        let ro_src = match WindowsRawDisk::open_readonly(&src_info.device_path) {
            Ok(d) => d,
            Err(e) => {
                msg_box(
                    handles.hwnd,
                    "開啟來源磁碟失敗",
                    &e.to_string(),
                    MB_OK | MB_ICONERROR,
                );
                return;
            }
        };
        let preview_opts = SmartCloneOptions {
            mode: sm,
            relocate_trailing_winre: true,
            regenerate_target_disk_guid: true,
            chunk_size: src_info.bus_type.recommended_chunk_size(),
            bad_sector_policy: bad_policy,
            repair_windows_boot: false,
        };
        let plan = match plan_smart_clone(
            &ro_src,
            dst_info.size_bytes,
            dst_info.logical_sector_size,
            &preview_opts,
        ) {
            Ok(p) => p,
            Err(e) => {
                msg_box(
                    handles.hwnd,
                    "智慧克隆分析失敗",
                    &e.to_string(),
                    MB_OK | MB_ICONERROR,
                );
                return;
            }
        };
        if !plan.eligible {
            msg_box(
                handles.hwnd,
                "智慧克隆安全攔截",
                &plan.blocking_reasons.join("\n\n"),
                MB_OK | MB_ICONERROR,
            );
            return;
        }
        let mut s = format!(
            "即將執行「智慧對烤：{}」，請確認以下分割區規劃：\n\n\
             【來源】磁碟 {}：{} ({})\n【目標 (將被覆寫！)】磁碟 {}：{} ({})\n\
             預計寫入：{}  |  跳過空白：{}\n\n【分割區搬移明細】\n",
            plan.effective_mode.label_zh(),
            src_info.index,
            src_info.model,
            format_bytes_human(src_info.size_bytes),
            dst_info.index,
            dst_info.model,
            format_bytes_human(dst_info.size_bytes),
            format_bytes_human(plan.estimated_copy_bytes),
            format_bytes_human(plan.estimated_skip_bytes)
        );
        for t in &plan.transfers {
            s.push_str(&format!(
                "• #{} {}：{} → {} [{}]\n",
                t.source.index,
                t.source.name,
                format_bytes_human(t.source.size_bytes),
                format_bytes_human(t.dst_size_bytes),
                t.action_label
            ));
        }
        if !plan.warnings.is_empty() {
            s.push_str("\n【提示】\n");
            for w in &plan.warnings {
                s.push_str(&format!("• {}\n", w));
            }
        }
        s
    } else {
        format!(
            "即將執行「1:1 極速逐扇區對烤」，請最後一次核對磁碟資訊：\n\n\
             【來源硬碟 (讀取)】\n磁碟 {}：{} ({})\n序號：{}\n\n\
             【目標硬碟 (將被完全覆寫！)】\n磁碟 {}：{} ({})\n序號：{}\n\n\
             ※ 目標硬碟上的所有分割區與資料將永久遺失且無法復原！",
            src_info.index,
            src_info.model,
            format_bytes_human(src_info.size_bytes),
            src_info.serial,
            dst_info.index,
            dst_info.model,
            format_bytes_human(dst_info.size_bytes),
            dst_info.serial
        )
    };

    if use_vss {
        confirm.push_str("\n\n【VSS 不重開機熱克隆】\n• 將對來源磁碟上的線上 NTFS 磁碟區建立凍結卷影快照，完成後自動釋放與清除快照。");
    }

    if !safety.warnings.is_empty() {
        confirm.push_str("\n\n【安全注意事項】\n");
        for w in &safety.warnings {
            confirm.push_str(&format!("• {}\n", w));
        }
    }
    confirm.push_str("\n確定要開始對烤嗎？");

    let answer = msg_box(
        handles.hwnd,
        "SXPC 三鈊電腦 — 危險操作確認",
        &confirm,
        MB_YESNO | MB_ICONWARNING,
    );
    if answer != IDYES {
        return;
    }

    let cancel = Arc::new(AtomicBool::new(false));
    let init_progress = ProgressView {
        active: true,
        percent: 0.0,
        processed: 0,
        total: src_info.size_bytes,
        phase_label: "初始化".to_string(),
        status_message: if use_vss {
            "正在建立 Windows VSS 凍結快照並鎖定目標磁碟區…".to_string()
        } else {
            "正在鎖定目標磁碟區並準備 Direct Raw I/O 管線…".to_string()
        },
        ..ProgressView::default()
    };

    APP_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            if let Some(state) = guard.as_mut() {
                state.cancel_flag = Some(Arc::clone(&cancel));
                state.progress_view = init_progress.clone();
            }
        }
    });

    {
        let mut ws = worker_state.lock().unwrap_or_else(|e| e.into_inner());
        ws.running = true;
        ws.finished_job = None;
        ws.finished_error = None;
        ws.progress = init_progress;
    }

    set_controls_enabled(handles, true, is_winpe);
    unsafe {
        SetTimer(handles.hwnd, TIMER_POLL_PROGRESS, 100, None);
        InvalidateRect(handles.hwnd, null(), 0);
    }

    let src_path = src_info.device_path.clone();
    let src_num = src_info.index;
    let dst_path = dst_info.device_path.clone();
    let dst_num = dst_info.index;
    let dst_lss = dst_info.logical_sector_size.max(512) as u64;
    let chunk_size = src_info.bus_type.recommended_chunk_size();

    thread::spawn(move || {
        let result = (|| -> Result<FinishedJob, String> {
            let mut vss_notes: Vec<String> = Vec::new();
            let src_dev: Arc<dyn BlockDevice> = if use_vss {
                let vss = VssHotSourceDevice::open_for_disk(&src_path, src_num)
                    .map_err(|e| e.to_string())?;
                let sum = vss.summary();
                vss_notes.push(format!(
                    "已建立 {} 個 VSS 凍結快照（結束時自動移除）",
                    sum.snapshots.len()
                ));
                vss_notes.extend(sum.skipped_notes.clone());
                Arc::new(vss)
            } else {
                Arc::new(WindowsRawDisk::open_readonly(&src_path).map_err(|e| e.to_string())?)
            };
            let dst_dev: Arc<dyn BlockDevice> = Arc::new(
                WindowsRawDisk::open_readwrite_locked(&dst_path, Some(dst_num))
                    .map_err(|e| e.to_string())?,
            );

            if let Some(sm) = smart_mode {
                let s_opts = SmartCloneOptions {
                    mode: sm,
                    relocate_trailing_winre: true,
                    regenerate_target_disk_guid: true,
                    chunk_size,
                    bad_sector_policy: bad_policy,
                    repair_windows_boot: false,
                };
                let report = execute_smart_clone(src_dev, dst_dev.clone(), &s_opts, cancel, |p| {
                    let pct = if p.total_bytes > 0 {
                        (p.bytes_processed as f64 / p.total_bytes as f64) * 100.0
                    } else {
                        100.0
                    };
                    if let Ok(mut ws) = worker_state.lock() {
                        ws.progress = ProgressView {
                            active: true,
                            percent: pct,
                            processed: p.bytes_processed,
                            total: p.total_bytes,
                            cur_mbps: p.current_speed_mbps,
                            avg_mbps: p.average_speed_mbps,
                            eta_seconds: p.eta_seconds,
                            bad_sectors: p.bad_sector_count,
                            phase_label: ProgressView::from_phase(p.phase),
                            status_message: format!(
                                "{} | 已跳過空白 {}",
                                p.current_partition,
                                format_bytes_human(p.free_bytes_skipped)
                            ),
                            is_error: false,
                            is_done: false,
                        };
                    }
                })
                .map_err(|e| e.to_string())?;

                // 釋放獨佔鎖定後嘗試對擴展之 NTFS 分割區呼叫 Windows 原生 FSCTL_EXTEND_VOLUME
                drop(dst_dev);
                let mut notes = vss_notes;
                for &(p_start, p_size) in &report.expanded_ntfs_partitions {
                    let new_secs = (p_size / dst_lss).saturating_sub(1);
                    match extend_ntfs_volume_windows(dst_num, p_start, new_secs) {
                        Ok(msg) => notes.push(msg),
                        Err(e) => notes.push(format!(
                            "提醒：GPT/MBR 分割區邊界已擴展，原 NTFS 資料完整保留，但線上延伸回傳「{}」（可開機進入目標系統或於磁碟管理/diskpart 執行 extend filesystem 完成）。",
                            e
                        )),
                    }
                }
                Ok(FinishedJob::SmartClone(report, notes))
            } else {
                let options = CloneOptions {
                    chunk_size,
                    queue_depth: 4,
                    target_is_clean_zeroed: clean_zero,
                    bad_sector_policy: bad_policy,
                    verify_after_clone: verify,
                };
                let report = clone_1to1(src_dev, dst_dev, &options, cancel, |p| {
                    let pct = if p.total_bytes > 0 {
                        (p.bytes_processed as f64 / p.total_bytes as f64) * 100.0
                    } else {
                        100.0
                    };
                    if let Ok(mut ws) = worker_state.lock() {
                        ws.progress = ProgressView {
                            active: true,
                            percent: pct,
                            processed: p.bytes_processed,
                            total: p.total_bytes,
                            cur_mbps: p.current_speed_mbps,
                            avg_mbps: p.average_speed_mbps,
                            eta_seconds: p.eta_seconds,
                            bad_sectors: p.bad_sector_count,
                            phase_label: ProgressView::from_phase(p.phase),
                            status_message: "請勿拔除硬碟線材或關閉電源…".to_string(),
                            is_error: false,
                            is_done: false,
                        };
                    }
                })
                .map_err(|e| e.to_string())?;
                Ok(FinishedJob::Clone1to1(report, vss_notes))
            }
        })();

        if let Ok(mut ws) = worker_state.lock() {
            ws.running = false;
            match result {
                Ok(job) => ws.finished_job = Some(job),
                Err(msg) => ws.finished_error = Some(msg),
            }
        }
    });
}

fn start_align_4k_workflow(hwnd: HWND, disk: &DiskInfo, is_winpe: bool) {
    if !is_winpe && disk.is_system_disk {
        msg_box(
            hwnd,
            "安全防護攔截",
            "桌面模式禁止直接對運作中之 Windows 系統碟執行離線 4K 對齊平移，請改由 WinPE 開機救援碟或對非系統磁碟操作。",
            MB_OK | MB_ICONERROR,
        );
        return;
    }

    let opts = AlignShiftOptions {
        partition_index: None,
        prefer_1mib: false,
        block_size: 4 * 1024 * 1024,
        journal_path: Some(
            std::env::temp_dir().join(format!("sxpc-align-disk{}.journal.json", disk.index)),
        ),
    };

    let ro = match WindowsRawDisk::open_readonly(&disk.device_path) {
        Ok(d) => d,
        Err(e) => {
            msg_box(hwnd, "開啟磁碟失敗", &e.to_string(), MB_OK | MB_ICONERROR);
            return;
        }
    };
    let plan = match plan_align_shift(&ro, &opts) {
        Ok(p) => p,
        Err(e) => {
            msg_box(
                hwnd,
                "4K 對齊平移規劃失敗",
                &e.to_string(),
                MB_OK | MB_ICONERROR,
            );
            return;
        }
    };
    drop(ro);

    if !plan.eligible {
        msg_box(
            hwnd,
            "4K 對齊平移安全攔截",
            &plan.blocking_reasons.join("\n\n"),
            MB_OK | MB_ICONERROR,
        );
        return;
    }
    if plan.already_aligned {
        msg_box(
            hwnd,
            "無需平移",
            &format!(
                "磁碟 #{} 的主要分割區皆已完成 4K 對齊（無未對齊項目）。",
                disk.index
            ),
            MB_OK | MB_ICONINFORMATION,
        );
        return;
    }

    let journal_disp = opts
        .journal_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let mut confirm = format!(
        "即將對磁碟 #{}（{}）執行「離線無損 4K 對齊平移」：\n\n\
         目標分割區：#{} {}（{}）\n\
         起始偏移：{} B → {} B（{}，共 {} 區塊）\n\
         斷電保護 WAL 日誌：{}\n\n\
         ※ 支援中止後使用 CLI `resume-align-4k` 續傳；請勿拔除線材或關閉電源！",
        disk.index,
        disk.model,
        plan.partition.index,
        plan.partition.name,
        plan.fs_kind.label_zh(),
        plan.old_start_bytes,
        plan.new_start_bytes,
        plan.direction.label_zh(),
        plan.total_blocks,
        journal_disp
    );
    for w in &plan.warnings {
        confirm.push_str(&format!("\n• {}", w));
    }
    confirm.push_str("\n\n確定開始平移嗎？");
    if msg_box(
        hwnd,
        "SXPC 三鈊電腦 — 離線無損 4K 平移確認",
        &confirm,
        MB_YESNO | MB_ICONWARNING,
    ) != IDYES
    {
        return;
    }

    let snap = APP_STATE.with(|c| {
        c.try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|s| (s.handles, Arc::clone(&s.worker))))
    });
    let Some((handles, worker_state)) = snap else {
        return;
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let init_progress = ProgressView {
        active: true,
        percent: 0.0,
        processed: 0,
        total: plan.size_bytes,
        phase_label: "4K 平移".to_string(),
        status_message: "正在建立 WAL 斷電保護日誌與分割表備份…".to_string(),
        ..ProgressView::default()
    };

    APP_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            if let Some(state) = guard.as_mut() {
                state.cancel_flag = Some(Arc::clone(&cancel));
                state.progress_view = init_progress.clone();
            }
        }
    });
    {
        let mut ws = worker_state.lock().unwrap_or_else(|e| e.into_inner());
        ws.running = true;
        ws.finished_job = None;
        ws.finished_error = None;
        ws.progress = init_progress;
    }

    set_controls_enabled(handles, true, is_winpe);
    unsafe {
        SetTimer(handles.hwnd, TIMER_POLL_PROGRESS, 100, None);
        InvalidateRect(handles.hwnd, null(), 0);
    }

    let dst_path = disk.device_path.clone();
    let dst_num = disk.index;
    thread::spawn(move || {
        let result = (|| -> Result<FinishedJob, String> {
            let dev = WindowsRawDisk::open_readwrite_locked(&dst_path, Some(dst_num))
                .map_err(|e| e.to_string())?;
            let rep = execute_align_shift(&dev, &opts, cancel, |p| {
                let pct = if p.total_bytes > 0 {
                    (p.bytes_moved as f64 / p.total_bytes as f64) * 100.0
                } else {
                    100.0
                };
                if let Ok(mut ws) = worker_state.lock() {
                    ws.progress = ProgressView {
                        active: true,
                        percent: pct,
                        processed: p.bytes_moved,
                        total: p.total_bytes,
                        cur_mbps: p.speed_mbps,
                        avg_mbps: p.speed_mbps,
                        eta_seconds: None,
                        bad_sectors: 0,
                        phase_label: "4K 平移".to_string(),
                        status_message: format!(
                            "WAL 安全搬移區塊 {}/{}（請勿斷電）",
                            p.completed_blocks, p.total_blocks
                        ),
                        is_error: false,
                        is_done: false,
                    };
                }
            })
            .map_err(|e| e.to_string())?;
            dev.refresh_partition_table();
            Ok(FinishedJob::Align4k(rep))
        })();

        if let Ok(mut ws) = worker_state.lock() {
            ws.running = false;
            match result {
                Ok(job) => ws.finished_job = Some(job),
                Err(msg) => ws.finished_error = Some(msg),
            }
        }
    });
}

fn show_about_dialog_unborrowed() {
    let snap = APP_STATE.with(|cell| {
        let Ok(guard) = cell.try_borrow() else {
            return None;
        };
        let state = guard.as_ref()?;
        Some((
            state.handles.hwnd,
            state.dpi,
            state.is_winpe,
            state.cpu_isa.display_label.clone(),
        ))
    });
    if let Some((hwnd, dpi, is_winpe, isa_label)) = snap {
        show_about_dialog_window(hwnd, dpi, is_winpe, isa_label);
    }
}

fn show_winpe_dialog_unborrowed() {
    let snap = APP_STATE.with(|cell| {
        let Ok(guard) = cell.try_borrow() else {
            return None;
        };
        let state = guard.as_ref()?;
        Some((state.handles.hwnd, state.dpi))
    });
    if let Some((hwnd, dpi)) = snap {
        if show_winpe_dialog_window(hwnd, dpi) {
            refresh_disks_unborrowed();
        }
    }
}

fn get_selected_disk_snap() -> Option<(HWND, u32, bool, DiskInfo)> {
    APP_STATE.with(|cell| {
        let Ok(guard) = cell.try_borrow() else {
            return None;
        };
        let state = guard.as_ref()?;
        let disk = state.source_idx.and_then(|i| state.disks.get(i).cloned())?;
        Some((state.handles.hwnd, state.dpi, state.is_winpe, disk))
    })
}

fn run_m2_action(kind: isize) {
    let Some((hwnd, dpi, is_winpe, disk)) = get_selected_disk_snap() else {
        let parent = APP_STATE.with(|c| {
            c.try_borrow()
                .ok()
                .and_then(|g| g.as_ref().map(|s| s.handles.hwnd))
                .unwrap_or(null_mut())
        });
        msg_box(
            parent,
            APP_FULL_TITLE,
            "請先在上方磁碟清單點選（或在來源下拉選單選擇）要整備的目標硬碟。",
            MB_OK | MB_ICONWARNING,
        );
        return;
    };
    let changed = match kind {
        ID_BTN_INIT => run_init_disk_workflow(hwnd, &disk, is_winpe),
        ID_BTN_CONVERT => run_convert_mbr_gpt_workflow(hwnd, &disk, is_winpe),
        ID_BTN_FORMAT => run_create_or_format_workflow(hwnd, dpi, &disk, is_winpe),
        ID_BTN_ALIGN_4K => {
            start_align_4k_workflow(hwnd, &disk, is_winpe);
            false
        }
        ID_BTN_REPAIR_BOOT => {
            if !is_winpe && disk.is_system_disk {
                msg_box(
                    hwnd,
                    "安全防護攔截",
                    "桌面模式禁止直接對運作中之 Windows 系統碟執行開機引導覆寫，請改選擇已克隆好的目標磁碟。",
                    MB_OK | MB_ICONERROR,
                );
                return;
            }
            let prompt = format!(
                "即將自動偵測磁碟 #{}（{} / {}）上的 Windows 目錄與 ESP/Active 開機區，並呼叫 bcdboot.exe 重建開機引導檔。\n\n確定要執行嗎？",
                disk.index,
                disk.model,
                disk.partition_table.style.label_zh()
            );
            if msg_box(
                hwnd,
                "修復開機引導 (UEFI/MBR)",
                &prompt,
                MB_YESNO | MB_ICONWARNING,
            ) != IDYES
            {
                return;
            }
            match repair_cloned_disk_boot_windows(disk.index) {
                Ok(msg) => {
                    msg_box(hwnd, "開機引導修復完成", &msg, MB_OK | MB_ICONINFORMATION);
                    false
                }
                Err(e) => {
                    msg_box(
                        hwnd,
                        "開機引導修復失敗",
                        &e.to_string(),
                        MB_OK | MB_ICONERROR,
                    );
                    false
                }
            }
        }
        _ => false,
    };
    if changed {
        refresh_disks_unborrowed();
    }
}

fn paint_window(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    let mut client: RECT = unsafe { std::mem::zeroed() };
    unsafe {
        GetClientRect(hwnd, &mut client);
    }
    let w = (client.right - client.left).max(1);
    let h = (client.bottom - client.top).max(1);

    let drew = APP_STATE.with(|cell| {
        let Ok(guard) = cell.try_borrow() else {
            return false;
        };
        let Some(state) = guard.as_ref() else {
            return false;
        };

        unsafe {
            let mem_dc = CreateCompatibleDC(hdc);
            let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
            if mem_dc.is_null() || mem_bmp.is_null() {
                if !mem_bmp.is_null() {
                    DeleteObject(mem_bmp);
                }
                if !mem_dc.is_null() {
                    DeleteDC(mem_dc);
                }
                fill_rect_color(hdc, &client, C_BG_WINDOW);
                return false;
            }
            let old_bmp = SelectObject(mem_dc, mem_bmp);
            let (banner_r, toolbar_r, canvas_r, bottom_r) = calc_rects(&client, state.dpi);

            fill_rect_color(mem_dc, &client, C_BG_WINDOW);
            draw_hero_banner(
                mem_dc,
                banner_r.right,
                banner_r.bottom,
                state.dpi,
                &state.fonts,
                state.is_winpe,
                &state.cpu_isa,
            );
            fill_rect_color(mem_dc, &toolbar_r, C_BG_PANEL);
            draw_line(
                mem_dc,
                toolbar_r.left,
                toolbar_r.bottom - 1,
                toolbar_r.right,
                toolbar_r.bottom - 1,
                C_BORDER_SUBTLE,
                1,
            );
            draw_disk_canvas(
                mem_dc,
                &canvas_r,
                state.dpi,
                &state.fonts,
                &state.disks,
                state.source_idx,
                state.target_idx,
                state.scroll_y,
            );
            draw_bottom_panel(
                mem_dc,
                &bottom_r,
                state.dpi,
                &state.fonts,
                &state.progress_view,
            );

            BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
            SelectObject(mem_dc, old_bmp);
            DeleteObject(mem_bmp);
            DeleteDC(mem_dc);
        }
        true
    });

    if drew {
        PAINT_COUNT.fetch_add(1, Ordering::Relaxed);
    }
    unsafe {
        EndPaint(hwnd, &ps);
    }
}

fn handle_smoke_timer(hwnd: HWND) {
    let ticks = SMOKE_TICKS.fetch_add(1, Ordering::Relaxed) + 1;
    let (scan_completed, disks_found) = APP_STATE.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|s| (s.scan_completed, s.disks.len())))
            .unwrap_or((false, 0))
    });
    let paints = PAINT_COUNT.load(Ordering::Relaxed);

    // 若尚未完成初次繪製與磁碟掃描，最多延長等待約 6 秒（5 ticks）
    if (!scan_completed || paints == 0) && ticks < 5 {
        return;
    }

    unsafe {
        KillTimer(hwnd, TIMER_SMOKE_EXIT);
    }
    let brand_ok = verify_brand_integrity();
    let panicked = PANIC_OCCURRED.load(Ordering::Relaxed);
    let card_info = decode_business_card_bgra()
        .map(|(w, h, _)| format!("{}x{}", w, h))
        .unwrap_or_else(|_| "ERR".to_string());
    let (qr_w, qr_h) = qr_matrix_dimensions();
    let card_ok = card_info == "1853x884";
    let qr_ok = qr_w == 25 && qr_h == 25;
    let ok = paints >= 1 && scan_completed && brand_ok && card_ok && qr_ok && !panicked;
    SMOKE_OK.store(ok, Ordering::Relaxed);

    let report = format!(
        "window_created=true\npaint_count={}\ndisks_found={}\nscan_completed={}\nbrand_integrity={}\ncard_decoded={}\nqr_matrix={}x{}\npanicked={}\n",
        paints, disks_found, scan_completed, brand_ok, card_info, qr_w, qr_h, panicked
    );
    SMOKE_LOG_PATH.with(|cell| {
        if let Ok(g) = cell.try_borrow() {
            if let Some(ref p) = *g {
                let _ = fs::write(p, &report);
            }
        }
    });

    unsafe {
        PostMessageW(hwnd, WM_CLOSE, 0, 0);
    }
}

unsafe fn wnd_proc_inner(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            let hinst = GetModuleHandleW(null());
            let dpi = get_window_dpi(hwnd);
            let fonts = FontSet::new(dpi);
            let panel_brush = CreateSolidBrush(C_BG_PANEL);
            PANEL_BRUSH.with(|b| b.set(panel_brush));

            let btn_refresh = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "重新掃描硬碟",
                BS_PUSHBUTTON as u32 | WS_TABSTOP,
                ID_BTN_REFRESH,
                fonts.body_bold,
            );
            let btn_start = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "開始極速對烤",
                BS_PUSHBUTTON as u32 | WS_TABSTOP,
                ID_BTN_START,
                fonts.body_bold,
            );
            let btn_cancel = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "中止作業",
                BS_PUSHBUTTON as u32 | WS_TABSTOP,
                ID_BTN_CANCEL,
                fonts.body,
            );
            EnableWindow(btn_cancel, 0);
            let btn_init = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "初始化 MBR/GPT",
                BS_PUSHBUTTON as u32 | WS_TABSTOP,
                ID_BTN_INIT,
                fonts.small_bold,
            );
            let btn_convert = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "MBR↔GPT 無損轉換",
                BS_PUSHBUTTON as u32 | WS_TABSTOP,
                ID_BTN_CONVERT,
                fonts.small_bold,
            );
            let btn_format = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "建區/格式化",
                BS_PUSHBUTTON as u32 | WS_TABSTOP,
                ID_BTN_FORMAT,
                fonts.small_bold,
            );
            let btn_repair_boot = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "修復開機引導",
                BS_PUSHBUTTON as u32 | WS_TABSTOP,
                ID_BTN_REPAIR_BOOT,
                fonts.small_bold,
            );
            let btn_align_4k = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "4K 對齊平移",
                BS_PUSHBUTTON as u32 | WS_TABSTOP,
                ID_BTN_ALIGN_4K,
                fonts.small_bold,
            );
            let btn_winpe = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "WinPE 隨身碟/ISO",
                BS_PUSHBUTTON as u32 | WS_TABSTOP,
                ID_BTN_WINPE,
                fonts.small_bold,
            );
            let btn_about = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "關於 SXPC 三鈊電腦",
                BS_PUSHBUTTON as u32 | WS_TABSTOP,
                ID_BTN_ABOUT,
                fonts.small_bold,
            );

            let cb_source = create_child(
                hwnd,
                hinst,
                "COMBOBOX",
                "",
                CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP,
                ID_CB_SOURCE,
                fonts.body,
            );
            let cb_target = create_child(
                hwnd,
                hinst,
                "COMBOBOX",
                "",
                CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP,
                ID_CB_TARGET,
                fonts.body,
            );
            let cb_mode = create_child(
                hwnd,
                hinst,
                "COMBOBOX",
                "",
                CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP,
                ID_CB_MODE,
                fonts.small_bold,
            );
            for label in [
                "1:1 逐扇區對烤（全碟完整鏡像）",
                "智慧對烤：小烤大（跳過空白 + 後移 WinRE 擴展 C 槽）",
                "智慧對烤：大烤小（依 NTFS/FAT32 已用空間安全縮容）",
            ] {
                let w = to_utf16_null(label);
                SendMessageW(cb_mode, CB_ADDSTRING, 0, w.as_ptr() as LPARAM);
            }
            SendMessageW(cb_mode, CB_SETCURSEL, 0, 0);

            let chk_bad_sector = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "遇壞軌跳過並補零",
                BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
                ID_CHK_BAD_SECTOR,
                fonts.small,
            );
            SendMessageW(chk_bad_sector, BM_SETCHECK, BST_CHECKED, 0);
            let chk_verify = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "完成後 xxHash3 完整性校驗 (1:1)",
                BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
                ID_CHK_VERIFY,
                fonts.small,
            );
            let chk_clean_zero = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "目標為全新/已清零碟（1:1 跳過全零寫入）",
                BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
                ID_CHK_CLEAN_ZERO,
                fonts.small,
            );
            let chk_vss_hot = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "VSS 不重開機熱克隆 (系統碟)",
                BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
                ID_CHK_VSS_HOT,
                fonts.small,
            );
            let is_winpe = is_winpe_environment();
            if is_winpe {
                EnableWindow(chk_vss_hot, 0);
            }
            disable_visual_theme(chk_bad_sector);
            disable_visual_theme(chk_verify);
            disable_visual_theme(chk_clean_zero);
            disable_visual_theme(chk_vss_hot);

            let handles = ChildHandles {
                hwnd,
                btn_refresh,
                btn_start,
                btn_cancel,
                btn_init,
                btn_convert,
                btn_format,
                btn_repair_boot,
                btn_align_4k,
                btn_winpe,
                btn_about,
                cb_source,
                cb_target,
                cb_mode,
                chk_bad_sector,
                chk_verify,
                chk_clean_zero,
                chk_vss_hot,
            };

            let state = AppState {
                handles,
                dpi,
                fonts,
                is_winpe,
                is_admin: is_running_as_admin(),
                cpu_isa: detect_cpu_isa(),
                disks: Vec::new(),
                source_idx: None,
                target_idx: None,
                scroll_y: 0,
                scan_completed: false,
                worker: Arc::new(Mutex::new(SharedWorkerState {
                    progress: ProgressView::default(),
                    finished_job: None,
                    finished_error: None,
                    running: false,
                })),
                cancel_flag: None,
                progress_view: ProgressView {
                    status_message: "正在掃描實體硬碟…".to_string(),
                    ..ProgressView::default()
                },
            };

            APP_STATE.with(|cell| {
                *cell.borrow_mut() = Some(state);
            });

            // 釋放 APP_STATE 借用後再調整子控制項位置與排程首次磁碟掃描
            layout_children(handles, dpi);
            PostMessageW(hwnd, WM_APP_INITIAL_SCAN, 0, 0);
            if SMOKE_MODE.load(Ordering::Relaxed) {
                SetTimer(hwnd, TIMER_SMOKE_EXIT, 1200, None);
            }
            0
        }
        WM_APP_INITIAL_SCAN => {
            refresh_disks_unborrowed();
            0
        }
        WM_ERASEBKGND => 1,
        WM_CTLCOLORSTATIC => {
            // 絕不存取 APP_STATE，徹底防止 MoveWindow / EnableWindow 重入 panic
            let hdc = wparam as HDC;
            SetTextColor(hdc, C_TEXT_PRIMARY);
            SetBkColor(hdc, C_BG_PANEL);
            PANEL_BRUSH.with(|b| b.get() as LRESULT)
        }
        WM_SIZE => {
            let layout_snap = APP_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|s| (s.handles, s.dpi)))
            });
            if let Some((handles, dpi)) = layout_snap {
                layout_children(handles, dpi);
            }
            0
        }
        WM_PAINT => {
            paint_window(hwnd);
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) as i16) as i32;
            let mut client: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut client);
            let inv_rect = APP_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return None;
                };
                let state = guard.as_mut()?;
                let (_b, _t, canvas_r, _bt) = calc_rects(&client, state.dpi);
                let view_h = (canvas_r.bottom - canvas_r.top).max(1);
                let max_scroll =
                    (total_content_height(state.disks.len(), state.dpi) - view_h).max(0);
                state.scroll_y = (state.scroll_y - (delta / 3)).clamp(0, max_scroll);
                Some(canvas_r)
            });
            if let Some(canvas_r) = inv_rect {
                InvalidateRect(hwnd, &canvas_r, 0);
            }
            0
        }
        WM_LBUTTONDOWN => {
            let px = (lparam & 0xFFFF) as i16 as i32;
            let py = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let mut client: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut client);

            let action = APP_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return None;
                };
                let state = guard.as_mut()?;
                let running = state.worker.lock().map(|w| w.running).unwrap_or(false);
                if running {
                    return None;
                }
                let (_b, _t, canvas_r, _bt) = calc_rects(&client, state.dpi);
                let idx = hit_test_disk_card(
                    &canvas_r,
                    state.dpi,
                    state.scroll_y,
                    state.disks.len(),
                    px,
                    py,
                )?;
                state.source_idx = Some(idx);
                Some((state.handles.cb_source, idx, canvas_r))
            });

            if let Some((cb_source, idx, canvas_r)) = action {
                SendMessageW(cb_source, CB_SETCURSEL, idx, 0);
                InvalidateRect(hwnd, &canvas_r, 0);
            }
            0
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as isize;
            let code = ((wparam >> 16) & 0xFFFF) as u32;
            match (id, code) {
                (ID_BTN_REFRESH, _) => refresh_disks_unborrowed(),
                (ID_BTN_START, _) => start_clone_unborrowed(),
                (ID_BTN_CANCEL, _) => {
                    let cancel_snap = APP_STATE.with(|cell| {
                        let Ok(mut guard) = cell.try_borrow_mut() else {
                            return None;
                        };
                        let state = guard.as_mut()?;
                        let flag = state.cancel_flag.as_ref().map(Arc::clone)?;
                        state.progress_view.status_message =
                            "正在安全中止並刷新緩衝區…".to_string();
                        Some(flag)
                    });
                    if let Some(flag) = cancel_snap {
                        flag.store(true, Ordering::Relaxed);
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
                (ID_BTN_INIT, _)
                | (ID_BTN_CONVERT, _)
                | (ID_BTN_FORMAT, _)
                | (ID_BTN_REPAIR_BOOT, _)
                | (ID_BTN_ALIGN_4K, _) => {
                    run_m2_action(id);
                }
                (ID_BTN_WINPE, _) => show_winpe_dialog_unborrowed(),
                (ID_BTN_ABOUT, _) => show_about_dialog_unborrowed(),
                (ID_CB_SOURCE, c) if c == CBN_SELCHANGE => {
                    let cb = APP_STATE.with(|cell| {
                        cell.try_borrow()
                            .ok()
                            .and_then(|g| g.as_ref().map(|s| s.handles.cb_source))
                    });
                    if let Some(cb_source) = cb {
                        let sel = SendMessageW(cb_source, CB_GETCURSEL, 0, 0);
                        APP_STATE.with(|cell| {
                            if let Ok(mut guard) = cell.try_borrow_mut() {
                                if let Some(state) = guard.as_mut() {
                                    state.source_idx = (sel >= 0).then_some(sel as usize);
                                }
                            }
                        });
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
                (ID_CB_TARGET, c) if c == CBN_SELCHANGE => {
                    let cb = APP_STATE.with(|cell| {
                        cell.try_borrow()
                            .ok()
                            .and_then(|g| g.as_ref().map(|s| s.handles.cb_target))
                    });
                    if let Some(cb_target) = cb {
                        let sel = SendMessageW(cb_target, CB_GETCURSEL, 0, 0);
                        APP_STATE.with(|cell| {
                            if let Ok(mut guard) = cell.try_borrow_mut() {
                                if let Some(state) = guard.as_mut() {
                                    state.target_idx = (sel >= 0).then_some(sel as usize);
                                }
                            }
                        });
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
                _ => {}
            }
            0
        }
        WM_TIMER if wparam == TIMER_SMOKE_EXIT => {
            handle_smoke_timer(hwnd);
            0
        }
        WM_TIMER if wparam == TIMER_POLL_PROGRESS => {
            let mut done_job: Option<FinishedJob> = None;
            let mut done_err: Option<String> = None;
            let mut finished_info: Option<(ChildHandles, bool)> = None;

            APP_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(state) = guard.as_mut() {
                        if let Ok(mut ws) = state.worker.lock() {
                            state.progress_view = ws.progress.clone();
                            if !ws.running {
                                done_job = ws.finished_job.take();
                                done_err = ws.finished_error.take();
                            }
                        }
                        if done_job.is_some() || done_err.is_some() {
                            finished_info = Some((state.handles, state.is_winpe));
                            state.cancel_flag = None;
                            if let Some(ref job) = done_job {
                                state.progress_view.active = false;
                                state.progress_view.is_done = true;
                                state.progress_view.percent = 100.0;
                                match job {
                                    FinishedJob::Clone1to1(r, _) => {
                                        state.progress_view.avg_mbps = r.avg_speed_mbps;
                                        state.progress_view.bad_sectors = r.bad_sectors.len();
                                        state.progress_view.phase_label = "對烤完成".to_string();
                                        state.progress_view.status_message = format!(
                                            "1:1 對烤成功！耗時 {:.1} 秒 · 平均 {:.1} MB/s · 壞軌 {} 個 · xxHash3=0x{:016X}",
                                            r.elapsed_secs,
                                            r.avg_speed_mbps,
                                            r.bad_sectors.len(),
                                            r.source_xxh3
                                        );
                                    }
                                    FinishedJob::SmartClone(r, _) => {
                                        state.progress_view.avg_mbps = r.avg_speed_mbps;
                                        state.progress_view.bad_sectors = r.bad_sectors.len();
                                        state.progress_view.phase_label =
                                            "智慧克隆完成".to_string();
                                        state.progress_view.status_message = format!(
                                            "智慧克隆成功！耗時 {:.1} 秒 · 寫入 {} · 跳過空白 {} · 新簽章/GUID={}",
                                            r.elapsed_secs,
                                            format_bytes_human(r.bytes_written),
                                            format_bytes_human(r.free_bytes_skipped),
                                            r.target_disk_id
                                        );
                                    }
                                    FinishedJob::Align4k(r) => {
                                        state.progress_view.avg_mbps = r.avg_speed_mbps;
                                        state.progress_view.bad_sectors = 0;
                                        state.progress_view.phase_label = "4K 平移完成".to_string();
                                        state.progress_view.status_message = format!(
                                            "分割區 #{} 已無損平移對齊：{} B → {} B（耗時 {:.1} 秒）",
                                            r.partition_index,
                                            r.old_start_bytes,
                                            r.new_start_bytes,
                                            r.elapsed_secs
                                        );
                                    }
                                }
                            } else if let Some(ref err) = done_err {
                                state.progress_view.active = false;
                                state.progress_view.is_error = true;
                                state.progress_view.phase_label = "發生錯誤 / 已中止".to_string();
                                state.progress_view.status_message = err.clone();
                            }
                        }
                    }
                }
            });

            if let Some((handles, is_winpe)) = finished_info {
                KillTimer(hwnd, TIMER_POLL_PROGRESS);
                set_controls_enabled(handles, false, is_winpe);
            }
            InvalidateRect(hwnd, null(), 0);

            if let Some(job) = done_job {
                let msg = match job {
                    FinishedJob::Clone1to1(r, notes) => {
                        let mut s = format!(
                            "1:1 極速對烤完成！\n\n\
                             總容量：{}\n實際寫入：{}\n偵測全零：{}\n略過寫入：{}\n\
                             壞軌總數：{}\n總耗時：{:.2} 秒\n平均速度：{:.1} MB/s\n\
                             來源 xxHash3：0x{:016X}{}",
                            format_bytes_human(r.total_bytes),
                            format_bytes_human(r.bytes_written),
                            format_bytes_human(r.zero_bytes_detected),
                            format_bytes_human(r.zero_bytes_skipped),
                            r.bad_sectors.len(),
                            r.elapsed_secs,
                            r.avg_speed_mbps,
                            r.source_xxh3,
                            if r.target_xxh3.is_some() {
                                "\n目標校驗：完全一致 ✓"
                            } else {
                                ""
                            }
                        );
                        if !notes.is_empty() {
                            s.push_str("\n\n【VSS 快照資訊】\n");
                            for n in notes {
                                s.push_str(&format!("• {}\n", n));
                            }
                        }
                        s
                    }
                    FinishedJob::SmartClone(r, notes) => {
                        let mut s = format!(
                            "智慧克隆完成（{}）！\n\n\
                             實際寫入：{}\n跳過空白：{}\n壞軌總數：{}\n\
                             總耗時：{:.2} 秒\n平均速度：{:.1} MB/s\n\
                             目標磁碟新簽章 / GUID：{}\n",
                            r.effective_mode.label_zh(),
                            format_bytes_human(r.bytes_written),
                            format_bytes_human(r.free_bytes_skipped),
                            r.bad_sectors.len(),
                            r.elapsed_secs,
                            r.avg_speed_mbps,
                            r.target_disk_id
                        );
                        if !notes.is_empty() {
                            s.push_str("\n【後續處理結果】\n");
                            for n in notes {
                                s.push_str(&format!("• {}\n", n));
                            }
                        }
                        s.push_str("\n提示：若目標碟作為開機碟無法啟動，可點選工具列「修復開機引導」執行 UEFI/MBR bcdboot 重建。");
                        s
                    }
                    FinishedJob::Align4k(r) => format!(
                        "離線無損 4K 對齊平移完成！\n\n\
                         分割區：#{}\n起始偏移：{} B → {} B\n平移方向：{}\n\
                         HiddenSectors 同步：{}\nWAL 日誌：{}\n總耗時：{:.2} 秒\n平均速度：{:.1} MB/s",
                        r.partition_index,
                        r.old_start_bytes,
                        r.new_start_bytes,
                        r.direction.label_zh(),
                        if r.hidden_sectors_updated {
                            "已更新 ✓"
                        } else {
                            "不適用/略過"
                        },
                        r.journal_path.display(),
                        r.elapsed_secs,
                        r.avg_speed_mbps
                    ),
                };
                msg_box(
                    hwnd,
                    "SXPC 三鈊電腦 — 作業完成",
                    &msg,
                    MB_OK | MB_ICONINFORMATION,
                );
                refresh_disks_unborrowed();
            } else if let Some(err) = done_err {
                msg_box(
                    hwnd,
                    "SXPC 三鈊電腦 — 作業中止或失敗",
                    &err,
                    MB_OK | MB_ICONERROR,
                );
            }
            0
        }
        WM_CLOSE => {
            let is_running = APP_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| {
                        g.as_ref()
                            .and_then(|s| s.worker.lock().ok().map(|w| w.running))
                    })
                    .unwrap_or(false)
            });
            if is_running {
                let ans = msg_box(
                    hwnd,
                    "確認關閉",
                    "對烤作業仍在進行中！強制關閉可能導致目標磁碟資料不完整，確定要中止並離開嗎？",
                    MB_YESNO | MB_ICONWARNING,
                );
                if ans != IDYES {
                    return 0;
                }
                let flag = APP_STATE.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|g| g.as_ref().and_then(|s| s.cancel_flag.clone()))
                });
                if let Some(flag) = flag {
                    flag.store(true, Ordering::Relaxed);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DESTROY => {
            let brush = PANEL_BRUSH.with(|b| b.replace(null_mut()));
            if !brush.is_null() {
                DeleteObject(brush);
            }
            APP_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    let _ = guard.take();
                }
            });
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match catch_unwind(AssertUnwindSafe(|| {
        wnd_proc_inner(hwnd, msg, wparam, lparam)
    })) {
        Ok(res) => res,
        Err(payload) => {
            PANIC_OCCURRED.store(true, Ordering::Relaxed);
            let msg_text = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(|s| s.as_str()))
                .unwrap_or("未知內部錯誤");
            write_crash_log(&format!(
                "wnd_proc 捕獲未預期異常 (msg=0x{:X}): {}",
                msg, msg_text
            ));
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

fn parse_smoke_config() -> SmokeConfig {
    let mut enabled = false;
    let mut log_path = std::env::temp_dir().join("SXPC-FastHddClone-smoke.log");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--smoke-test" {
            enabled = true;
        } else if arg == "--smoke-log" {
            if let Some(p) = args.next() {
                log_path = PathBuf::from(p);
            }
        }
    }
    SmokeConfig { enabled, log_path }
}

/// 啟動原生 Win32/GDI 主視窗訊息迴圈。
pub fn run_app() {
    let smoke = parse_smoke_config();
    SMOKE_MODE.store(smoke.enabled, Ordering::Relaxed);
    SMOKE_LOG_PATH.with(|cell| {
        if let Ok(mut g) = cell.try_borrow_mut() {
            *g = smoke.enabled.then_some(smoke.log_path.clone());
        }
    });

    // 全域 Panic Hook：絕不讓視窗程式靜默閃退
    std::panic::set_hook(Box::new(|info| {
        PANIC_OCCURRED.store(true, Ordering::Relaxed);
        let detail = format!("Panic: {}", info);
        write_crash_log(&detail);
        if !SMOKE_MODE.load(Ordering::Relaxed) {
            let log_p = crash_log_path();
            let user_msg = format!(
                "程式發生未預期錯誤並已記錄日誌，請將以下訊息回報至 GitHub：\n\n{}\n\n日誌路徑：{}",
                detail,
                log_p.display()
            );
            msg_box(
                null_mut(),
                "SXPC 三鈊電腦 — 啟動/執行錯誤",
                &user_msg,
                MB_OK | MB_ICONERROR,
            );
        }
    }));

    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES,
        };
        InitCommonControlsEx(&icc);

        let hinst = GetModuleHandleW(null());
        let class_name = to_utf16_null("SXPC_FastHddClone_MainWnd");
        #[allow(clippy::manual_dangling_ptr)]
        let hicon = LoadIconW(hinst, 1usize as *const u16);

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: hicon,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: CreateSolidBrush(C_BG_WINDOW),
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: hicon,
        };
        if RegisterClassExW(&wc) == 0 {
            let code = GetLastError();
            let err = format!("RegisterClassExW 失敗，Windows 錯誤碼：{}", code);
            write_crash_log(&err);
            if !smoke.enabled {
                msg_box(null_mut(), APP_FULL_TITLE, &err, MB_OK | MB_ICONERROR);
            }
            std::process::exit(1);
        }

        let title = to_utf16_null(&format!("{}  {}", APP_FULL_TITLE, version_badge()));
        let screen_hdc = GetDC(null_mut());
        let desk_dpi = if !screen_hdc.is_null() {
            let d = GetDeviceCaps(screen_hdc, LOGPIXELSX as i32);
            ReleaseDC(null_mut(), screen_hdc);
            if d >= 72 {
                d as u32
            } else {
                96
            }
        } else {
            96
        };
        let mut work: RECT = RECT {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 800,
        };
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut _ as *mut _, 0);
        let work_w = (work.right - work.left).max(800);
        let work_h = (work.bottom - work.top).max(600);
        let win_w = scale_px(1160, desk_dpi).min(work_w - 20);
        let win_h = scale_px(740, desk_dpi).min(work_h - 20);
        let win_x = work.left + (work_w - win_w) / 2;
        let win_y = work.top + (work_h - win_h) / 2;

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            win_x,
            win_y,
            win_w,
            win_h,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            let code = GetLastError();
            let err = format!("CreateWindowExW 失敗，Windows 錯誤碼：{}", code);
            write_crash_log(&err);
            if !smoke.enabled {
                msg_box(null_mut(), APP_FULL_TITLE, &err, MB_OK | MB_ICONERROR);
            }
            std::process::exit(1);
        }

        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    if PANIC_OCCURRED.load(Ordering::Relaxed)
        || (smoke.enabled && !SMOKE_OK.load(Ordering::Relaxed))
    {
        std::process::exit(1);
    }
}
