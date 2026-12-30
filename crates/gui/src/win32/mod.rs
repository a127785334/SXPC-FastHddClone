//! 原生 Win32/GDI 主視窗、雙緩衝繪製、事件派送與對烤背景工作執行緒。

mod banner;
mod controls;
mod disk_canvas;
mod theme;

use banner::draw_hero_banner;
use controls::{draw_bottom_panel, ProgressView};
use disk_canvas::{draw_disk_canvas, hit_test_disk_card, total_content_height};
use fast_hdd_clone_core::disk::windows_disk::{
    enumerate_physical_disks, is_running_as_admin, is_winpe_environment, WindowsRawDisk,
};
use fast_hdd_clone_core::disk::{BlockDevice, DiskInfo};
use fast_hdd_clone_core::engine::{
    clone_1to1, validate_clone_safety, BadSectorPolicy, CloneOptions, CloneReport,
};
use fast_hdd_clone_core::simd::{detect_cpu_isa, CpuIsaInfo};
use fast_hdd_clone_core::text_zhtw::{format_bytes_human, to_utf16_null};
use fast_hdd_clone_core::{
    verify_brand_integrity, version_badge, APP_FULL_TITLE, COPYRIGHT, REPO_URL,
};
use std::cell::RefCell;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use theme::{
    disable_visual_theme, draw_line, fill_rect_color, get_window_dpi, scale_px, FontSet,
    C_BG_PANEL, C_BG_WINDOW, C_BORDER_SUBTLE, C_TEXT_PRIMARY,
};
use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC,
    DeleteObject, EndPaint, InvalidateRect, SelectObject, SetBkColor, SetTextColor, UpdateWindow,
    HBRUSH, HDC, PAINTSTRUCT, SRCCOPY,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW, KillTimer,
    LoadCursorW, LoadIconW, MessageBoxW, MoveWindow, PostQuitMessage, RegisterClassExW,
    SendMessageW, SetTimer, ShowWindow, TranslateMessage, BM_GETCHECK, BS_AUTOCHECKBOX,
    BS_PUSHBUTTON, CBN_SELCHANGE, CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL, CB_RESETCONTENT,
    CB_SETCURSEL, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, IDC_ARROW, IDYES, MB_ICONERROR,
    MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_YESNO, MSG, SW_SHOW, WM_CLOSE, WM_COMMAND,
    WM_CREATE, WM_CTLCOLORSTATIC, WM_DESTROY, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_MOUSEWHEEL,
    WM_PAINT, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

// 控制項 ID
const ID_BTN_REFRESH: isize = 1001;
const ID_BTN_START: isize = 1002;
const ID_BTN_CANCEL: isize = 1003;
const ID_BTN_ABOUT: isize = 1004;
const ID_CB_SOURCE: isize = 1010;
const ID_CB_TARGET: isize = 1011;
const ID_CHK_BAD_SECTOR: isize = 1020;
const ID_CHK_VERIFY: isize = 1021;
const ID_CHK_CLEAN_ZERO: isize = 1022;
const TIMER_POLL_PROGRESS: usize = 2001;

const BANNER_H_BASE: i32 = 92;
const TOOLBAR_H_BASE: i32 = 44;
const BOTTOM_H_BASE: i32 = 188;

const BST_CHECKED: usize = 1;

struct SharedWorkerState {
    progress: ProgressView,
    finished_report: Option<CloneReport>,
    finished_error: Option<String>,
    running: bool,
}

struct AppState {
    hwnd: HWND,
    dpi: u32,
    fonts: FontSet,
    panel_brush: HBRUSH,
    is_winpe: bool,
    is_admin: bool,
    cpu_isa: CpuIsaInfo,
    disks: Vec<DiskInfo>,
    source_idx: Option<usize>,
    target_idx: Option<usize>,
    scroll_y: i32,
    worker: Arc<Mutex<SharedWorkerState>>,
    cancel_flag: Option<Arc<AtomicBool>>,
    progress_view: ProgressView,
    // 子控制項控制代碼
    btn_refresh: HWND,
    btn_start: HWND,
    btn_cancel: HWND,
    btn_about: HWND,
    cb_source: HWND,
    cb_target: HWND,
    chk_bad_sector: HWND,
    chk_verify: HWND,
    chk_clean_zero: HWND,
}

thread_local! {
    static APP_STATE: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

fn send_font(ctrl: HWND, font: windows_sys::Win32::Graphics::Gdi::HFONT) {
    const WM_SETFONT: u32 = 0x0030;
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

fn msg_box(hwnd: HWND, title: &str, body: &str, flags: u32) -> i32 {
    let t = to_utf16_null(title);
    let b = to_utf16_null(body);
    unsafe { MessageBoxW(hwnd, b.as_ptr(), t.as_ptr(), flags) }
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

fn layout_children(state: &AppState) {
    let mut client: RECT = unsafe { std::mem::zeroed() };
    unsafe {
        GetClientRect(state.hwnd, &mut client);
    }
    let dpi = state.dpi;
    let (_banner_r, toolbar_r, _canvas_r, bottom_r) = calc_rects(&client, dpi);
    let pad = scale_px(16, dpi);
    let btn_h = scale_px(28, dpi);
    let btn_y = toolbar_r.top + (toolbar_r.bottom - toolbar_r.top - btn_h) / 2;

    unsafe {
        let mut x = pad;
        MoveWindow(state.btn_refresh, x, btn_y, scale_px(124, dpi), btn_h, 1);
        x += scale_px(134, dpi);
        MoveWindow(state.btn_start, x, btn_y, scale_px(148, dpi), btn_h, 1);
        x += scale_px(158, dpi);
        MoveWindow(state.btn_cancel, x, btn_y, scale_px(96, dpi), btn_h, 1);

        let about_w = scale_px(156, dpi);
        MoveWindow(
            state.btn_about,
            client.right - pad - about_w,
            btn_y,
            about_w,
            btn_h,
            1,
        );

        let cb_x = pad + scale_px(136, dpi);
        let cb_w = (client.right - pad - cb_x).max(scale_px(200, dpi));
        MoveWindow(
            state.cb_source,
            cb_x,
            bottom_r.top + scale_px(10, dpi),
            cb_w,
            scale_px(260, dpi),
            1,
        );
        MoveWindow(
            state.cb_target,
            cb_x,
            bottom_r.top + scale_px(42, dpi),
            cb_w,
            scale_px(260, dpi),
            1,
        );

        let chk_y = bottom_r.top + scale_px(76, dpi);
        let chk_h = scale_px(24, dpi);
        MoveWindow(
            state.chk_bad_sector,
            pad,
            chk_y,
            scale_px(178, dpi),
            chk_h,
            1,
        );
        MoveWindow(
            state.chk_verify,
            pad + scale_px(186, dpi),
            chk_y,
            scale_px(240, dpi),
            chk_h,
            1,
        );
        MoveWindow(
            state.chk_clean_zero,
            pad + scale_px(434, dpi),
            chk_y,
            scale_px(290, dpi),
            chk_h,
            1,
        );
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

fn refresh_disks(state: &mut AppState) {
    state.disks = enumerate_physical_disks();
    state.scroll_y = 0;

    unsafe {
        SendMessageW(state.cb_source, CB_RESETCONTENT, 0, 0);
        SendMessageW(state.cb_target, CB_RESETCONTENT, 0, 0);
        for d in &state.disks {
            let label = to_utf16_null(&format_disk_combo_label(d));
            SendMessageW(state.cb_source, CB_ADDSTRING, 0, label.as_ptr() as LPARAM);
            SendMessageW(state.cb_target, CB_ADDSTRING, 0, label.as_ptr() as LPARAM);
        }
    }

    if !state.disks.is_empty() {
        state.source_idx = Some(0);
        state.target_idx = if state.disks.len() > 1 { Some(1) } else { None };
        unsafe {
            SendMessageW(state.cb_source, CB_SETCURSEL, 0, 0);
            if let Some(ti) = state.target_idx {
                SendMessageW(state.cb_target, CB_SETCURSEL, ti, 0);
            }
        }
        state.progress_view.status_message = format!(
            "已掃描到 {} 顆實體硬碟，請核對來源與目標後再執行 1:1 極速對烤。",
            state.disks.len()
        );
    } else {
        state.source_idx = None;
        state.target_idx = None;
        state.progress_view.status_message = if state.is_admin {
            "目前未偵測到實體硬碟。".to_string()
        } else {
            "目前未以系統管理員身分執行，請右鍵「以系統管理員身分執行」以存取實體磁碟。".to_string()
        };
    }

    state.progress_view.is_error = false;
    state.progress_view.is_done = false;
    unsafe {
        InvalidateRect(state.hwnd, null(), 0);
    }
}

fn set_controls_enabled(state: &AppState, running: bool) {
    let idle = if running { 0 } else { 1 };
    let busy = if running { 1 } else { 0 };
    unsafe {
        EnableWindow(state.btn_refresh, idle);
        EnableWindow(state.btn_start, idle);
        EnableWindow(state.cb_source, idle);
        EnableWindow(state.cb_target, idle);
        EnableWindow(state.chk_bad_sector, idle);
        EnableWindow(state.chk_verify, idle);
        EnableWindow(state.chk_clean_zero, idle);
        EnableWindow(state.btn_cancel, busy);
    }
}

fn start_clone(state: &mut AppState) {
    let (Some(si), Some(ti)) = (state.source_idx, state.target_idx) else {
        msg_box(
            state.hwnd,
            APP_FULL_TITLE,
            "請先選擇來源硬碟與目標硬碟。",
            MB_OK | MB_ICONWARNING,
        );
        return;
    };
    let Some(src_info) = state.disks.get(si).cloned() else {
        return;
    };
    let Some(dst_info) = state.disks.get(ti).cloned() else {
        return;
    };

    let safety = match validate_clone_safety(&src_info, &dst_info, state.is_winpe, false) {
        Ok(s) => s,
        Err(e) => {
            msg_box(
                state.hwnd,
                "安全防護攔截",
                &e.to_string(),
                MB_OK | MB_ICONERROR,
            );
            return;
        }
    };

    let skip_bad =
        unsafe { SendMessageW(state.chk_bad_sector, BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;
    let verify =
        unsafe { SendMessageW(state.chk_verify, BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;
    let clean_zero =
        unsafe { SendMessageW(state.chk_clean_zero, BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;

    let mut confirm = format!(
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
    );
    if !safety.warnings.is_empty() {
        confirm.push_str("\n\n【注意事項】\n");
        for w in &safety.warnings {
            confirm.push_str(&format!("• {}\n", w));
        }
    }
    confirm.push_str("\n確定要開始對烤嗎？");

    let answer = msg_box(
        state.hwnd,
        "SXPC 三鈊電腦 — 危險操作確認",
        &confirm,
        MB_YESNO | MB_ICONWARNING,
    );
    if answer != IDYES {
        return;
    }

    let options = CloneOptions {
        chunk_size: src_info.bus_type.recommended_chunk_size(),
        queue_depth: 4,
        target_is_clean_zeroed: clean_zero,
        bad_sector_policy: if skip_bad {
            BadSectorPolicy::SkipAndZero { max_retries: 2 }
        } else {
            BadSectorPolicy::Abort
        },
        verify_after_clone: verify,
    };

    let cancel = Arc::new(AtomicBool::new(false));
    state.cancel_flag = Some(Arc::clone(&cancel));
    state.progress_view = ProgressView {
        active: true,
        percent: 0.0,
        processed: 0,
        total: src_info.size_bytes,
        phase_label: "初始化".to_string(),
        status_message: "正在鎖定目標磁碟區並準備 Direct Raw I/O 管線…".to_string(),
        ..ProgressView::default()
    };

    {
        let mut ws = state.worker.lock().unwrap_or_else(|e| e.into_inner());
        ws.running = true;
        ws.finished_report = None;
        ws.finished_error = None;
        ws.progress = state.progress_view.clone();
    }

    set_controls_enabled(state, true);
    unsafe {
        SetTimer(state.hwnd, TIMER_POLL_PROGRESS, 100, None);
        InvalidateRect(state.hwnd, null(), 0);
    }

    let worker_state = Arc::clone(&state.worker);
    let src_path = src_info.device_path.clone();
    let dst_path = dst_info.device_path.clone();
    let dst_num = dst_info.index;

    thread::spawn(move || {
        let result = (|| -> Result<CloneReport, String> {
            let src_dev: Arc<dyn BlockDevice> =
                Arc::new(WindowsRawDisk::open_readonly(&src_path).map_err(|e| e.to_string())?);
            let dst_dev: Arc<dyn BlockDevice> = Arc::new(
                WindowsRawDisk::open_readwrite_locked(&dst_path, Some(dst_num))
                    .map_err(|e| e.to_string())?,
            );

            clone_1to1(src_dev, dst_dev, &options, cancel, |p| {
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
            .map_err(|e| e.to_string())
        })();

        if let Ok(mut ws) = worker_state.lock() {
            ws.running = false;
            match result {
                Ok(report) => ws.finished_report = Some(report),
                Err(msg) => ws.finished_error = Some(msg),
            }
        }
    });
}

fn show_about_dialog(state: &AppState) {
    let integrity = if verify_brand_integrity() {
        "通過 ✓"
    } else {
        "警告：來源識別已遭修改"
    };
    let text = format!(
        "{}\n版本：{}\n\n\
         專為電腦維修業同行打造的開源極速硬碟對烤與磁碟整備工具。\n\
         免安裝單檔綠色版，原生支援 Win8 / Win10 / Win11 與精簡 WinPE。\n\n\
         【目前環境】\n\
         • 執行模式：{}\n\
         • CPU 指令集：{}\n\
         • 品牌來源完整性 (GPLv3 §7b)：{}\n\n\
         【授權與署名】\n\
         {}\n\
         依 GNU GPLv3 授權開源，衍生版本請保留「SXPC 三鈊電腦」署名。\n\
         GitHub：{}\n\n\
         【後續路線圖】\n\
         M2：MBR ↔ GPT 無損轉換、格式化 (含 >32GB FAT32)\n\
         M3：小烤大自動擴展 (含 WinRE 後移)、大烤小智慧縮容\n\
         M4：Windows VSS 熱克隆、離線無損 4K 對齊平移",
        APP_FULL_TITLE,
        version_badge(),
        if state.is_winpe {
            "WinPE 救援模式"
        } else {
            "Windows 桌面模式"
        },
        state.cpu_isa.display_label,
        integrity,
        COPYRIGHT,
        REPO_URL
    );
    msg_box(
        state.hwnd,
        "關於 SXPC 三鈊電腦 FastHddClone",
        &text,
        MB_OK | MB_ICONINFORMATION,
    );
}

fn paint_window(state: &AppState) {
    let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    let hdc = unsafe { BeginPaint(state.hwnd, &mut ps) };
    let mut client: RECT = unsafe { std::mem::zeroed() };
    unsafe {
        GetClientRect(state.hwnd, &mut client);
    }
    let w = (client.right - client.left).max(1);
    let h = (client.bottom - client.top).max(1);

    unsafe {
        let mem_dc = CreateCompatibleDC(hdc);
        let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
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
        EndPaint(state.hwnd, &ps);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            let hinst = GetModuleHandleW(null());
            let dpi = get_window_dpi(hwnd);
            let fonts = FontSet::new(dpi);
            let panel_brush = CreateSolidBrush(C_BG_PANEL);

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
                "開始 1:1 極速對烤",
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
            let btn_about = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "關於 SXPC 三鈊電腦",
                BS_PUSHBUTTON as u32 | WS_TABSTOP,
                ID_BTN_ABOUT,
                fonts.body,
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

            let chk_bad_sector = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "遇壞軌跳過並補零",
                BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
                ID_CHK_BAD_SECTOR,
                fonts.small,
            );
            SendMessageW(
                chk_bad_sector,
                0x00F1, /* BM_SETCHECK */
                BST_CHECKED,
                0,
            );
            let chk_verify = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "完成後 xxHash3 完整性校驗",
                BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
                ID_CHK_VERIFY,
                fonts.small,
            );
            let chk_clean_zero = create_child(
                hwnd,
                hinst,
                "BUTTON",
                "目標為全新/已清零碟（跳過全零寫入加速）",
                BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
                ID_CHK_CLEAN_ZERO,
                fonts.small,
            );
            disable_visual_theme(chk_bad_sector);
            disable_visual_theme(chk_verify);
            disable_visual_theme(chk_clean_zero);

            let mut state = AppState {
                hwnd,
                dpi,
                fonts,
                panel_brush,
                is_winpe: is_winpe_environment(),
                is_admin: is_running_as_admin(),
                cpu_isa: detect_cpu_isa(),
                disks: Vec::new(),
                source_idx: None,
                target_idx: None,
                scroll_y: 0,
                worker: Arc::new(Mutex::new(SharedWorkerState {
                    progress: ProgressView::default(),
                    finished_report: None,
                    finished_error: None,
                    running: false,
                })),
                cancel_flag: None,
                progress_view: ProgressView::default(),
                btn_refresh,
                btn_start,
                btn_cancel,
                btn_about,
                cb_source,
                cb_target,
                chk_bad_sector,
                chk_verify,
                chk_clean_zero,
            };

            layout_children(&state);
            refresh_disks(&mut state);
            APP_STATE.with(|cell| {
                *cell.borrow_mut() = Some(state);
            });
            0
        }
        WM_ERASEBKGND => 1,
        WM_CTLCOLORSTATIC => {
            let hdc = wparam as HDC;
            SetTextColor(hdc, C_TEXT_PRIMARY);
            SetBkColor(hdc, C_BG_PANEL);
            APP_STATE.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .map(|s| s.panel_brush as LRESULT)
                    .unwrap_or(0)
            })
        }
        WM_SIZE => {
            APP_STATE.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    layout_children(state);
                    InvalidateRect(hwnd, null(), 0);
                }
            });
            0
        }
        WM_PAINT => {
            APP_STATE.with(|cell| {
                if let Some(state) = cell.borrow().as_ref() {
                    paint_window(state);
                }
            });
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) as i16) as i32;
            APP_STATE.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    let mut client: RECT = std::mem::zeroed();
                    GetClientRect(hwnd, &mut client);
                    let (_b, _t, canvas_r, _bt) = calc_rects(&client, state.dpi);
                    let view_h = (canvas_r.bottom - canvas_r.top).max(1);
                    let max_scroll =
                        (total_content_height(state.disks.len(), state.dpi) - view_h).max(0);
                    state.scroll_y = (state.scroll_y - (delta / 3)).clamp(0, max_scroll);
                    InvalidateRect(hwnd, &canvas_r, 0);
                }
            });
            0
        }
        WM_LBUTTONDOWN => {
            let px = (lparam & 0xFFFF) as i16 as i32;
            let py = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            APP_STATE.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    let running = state.worker.lock().map(|w| w.running).unwrap_or(false);
                    if running {
                        return;
                    }
                    let mut client: RECT = std::mem::zeroed();
                    GetClientRect(hwnd, &mut client);
                    let (_b, _t, canvas_r, _bt) = calc_rects(&client, state.dpi);
                    if let Some(idx) = hit_test_disk_card(
                        &canvas_r,
                        state.dpi,
                        state.scroll_y,
                        state.disks.len(),
                        px,
                        py,
                    ) {
                        state.source_idx = Some(idx);
                        SendMessageW(state.cb_source, CB_SETCURSEL, idx, 0);
                        InvalidateRect(hwnd, &canvas_r, 0);
                    }
                }
            });
            0
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as isize;
            let code = ((wparam >> 16) & 0xFFFF) as u32;
            APP_STATE.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    match (id, code) {
                        (ID_BTN_REFRESH, _) => refresh_disks(state),
                        (ID_BTN_START, _) => start_clone(state),
                        (ID_BTN_CANCEL, _) => {
                            if let Some(flag) = &state.cancel_flag {
                                flag.store(true, Ordering::Relaxed);
                                state.progress_view.status_message =
                                    "正在安全中止並刷新緩衝區…".to_string();
                                InvalidateRect(hwnd, null(), 0);
                            }
                        }
                        (ID_BTN_ABOUT, _) => show_about_dialog(state),
                        (ID_CB_SOURCE, c) if c == CBN_SELCHANGE => {
                            let sel = SendMessageW(state.cb_source, CB_GETCURSEL, 0, 0);
                            state.source_idx = (sel >= 0).then_some(sel as usize);
                            InvalidateRect(hwnd, null(), 0);
                        }
                        (ID_CB_TARGET, c) if c == CBN_SELCHANGE => {
                            let sel = SendMessageW(state.cb_target, CB_GETCURSEL, 0, 0);
                            state.target_idx = (sel >= 0).then_some(sel as usize);
                            InvalidateRect(hwnd, null(), 0);
                        }
                        _ => {}
                    }
                }
            });
            0
        }
        WM_TIMER if wparam == TIMER_POLL_PROGRESS => {
            let mut done_report: Option<CloneReport> = None;
            let mut done_err: Option<String> = None;
            APP_STATE.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    if let Ok(mut ws) = state.worker.lock() {
                        state.progress_view = ws.progress.clone();
                        if !ws.running {
                            done_report = ws.finished_report.take();
                            done_err = ws.finished_error.take();
                        }
                    }
                    if done_report.is_some() || done_err.is_some() {
                        KillTimer(hwnd, TIMER_POLL_PROGRESS);
                        set_controls_enabled(state, false);
                        state.cancel_flag = None;
                        if let Some(ref r) = done_report {
                            state.progress_view.active = false;
                            state.progress_view.is_done = true;
                            state.progress_view.percent = 100.0;
                            state.progress_view.avg_mbps = r.avg_speed_mbps;
                            state.progress_view.bad_sectors = r.bad_sectors.len();
                            state.progress_view.phase_label = "對烤完成".to_string();
                            state.progress_view.status_message = format!(
                                "對烤成功！耗時 {:.1} 秒 · 平均 {:.1} MB/s · 壞軌 {} 個 · xxHash3=0x{:016X}",
                                r.elapsed_secs,
                                r.avg_speed_mbps,
                                r.bad_sectors.len(),
                                r.source_xxh3
                            );
                        } else if let Some(ref err) = done_err {
                            state.progress_view.active = false;
                            state.progress_view.is_error = true;
                            state.progress_view.phase_label = "發生錯誤 / 已中止".to_string();
                            state.progress_view.status_message = err.clone();
                        }
                    }
                    InvalidateRect(hwnd, null(), 0);
                }
            });

            if let Some(r) = done_report {
                let msg = format!(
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
                msg_box(
                    hwnd,
                    "SXPC 三鈊電腦 — 對烤完成",
                    &msg,
                    MB_OK | MB_ICONINFORMATION,
                );
                APP_STATE.with(|cell| {
                    if let Some(state) = cell.borrow_mut().as_mut() {
                        refresh_disks(state);
                    }
                });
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
                cell.borrow()
                    .as_ref()
                    .and_then(|s| s.worker.lock().ok().map(|w| w.running))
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
                APP_STATE.with(|cell| {
                    if let Some(state) = cell.borrow().as_ref() {
                        if let Some(flag) = &state.cancel_flag {
                            flag.store(true, Ordering::Relaxed);
                        }
                    }
                });
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DESTROY => {
            APP_STATE.with(|cell| {
                if let Some(state) = cell.borrow_mut().take() {
                    if !state.panel_brush.is_null() {
                        DeleteObject(state.panel_brush);
                    }
                }
            });
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 啟動原生 Win32/GDI 主視窗訊息迴圈。
pub fn run_app() {
    let _ = COLORREF::default();
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES,
        };
        InitCommonControlsEx(&icc);

        let hinst = GetModuleHandleW(null());
        let class_name = to_utf16_null("SXPC_FastHddClone_MainWnd");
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
        RegisterClassExW(&wc);

        let title = to_utf16_null(&format!("{}  {}", APP_FULL_TITLE, version_badge()));
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1060,
            680,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            return;
        }
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
