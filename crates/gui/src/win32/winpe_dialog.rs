//! 內建圖形化「WinPE 隨身碟 / ISO 製作與注入器」對話框。
//!
//! 安全性與相容性設計重點：
//! - 獨立 `WINPE_PANEL_BRUSH`（永不在 `WM_CTLCOLORSTATIC` 內借用 `WINPE_STATE`）。
//! - 釋放 `WINPE_STATE` 借用後才呼叫 `SendMessageW` / `EnableWindow` / `MessageBoxW` /
//!   `SetWindowTextW` / `DestroyWindow`，徹底避免 `RefCell` 重入閃退。
//! - 動態載入 `comdlg32.dll`、`shell32.dll`、`ole32.dll` 提供存檔／開檔／選資料夾對話框，
//!   維持 **零新增靜態 DLL 依賴**。

use super::theme::{
    disable_visual_theme, draw_line, draw_text_ex, fill_rect_color, scale_px, FontSet, ALIGN_LEFT,
    C_ACCENT_CYAN, C_ACCENT_GOLD, C_BG_PANEL, C_BG_WINDOW, C_BORDER_SUBTLE, C_GREEN_OK, C_RED_WARN,
    C_TEXT_PRIMARY, C_TEXT_SECONDARY,
};
use fast_hdd_clone_core::text_zhtw::{format_bytes_human, from_utf16_trimmed, to_utf16_null};
use fast_hdd_clone_core::winpe::windows_builder::{
    enumerate_usb_target_disks, execute_winpe_build, probe_winpe_environment,
};
use fast_hdd_clone_core::winpe::{
    UsbTargetDisk, WinPeBaseSource, WinPeBuildOptions, WinPeBuildReport, WinPeEnvironmentInfo,
    WinPeOperationMode,
};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use std::thread;
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, InvalidateRect, SetBkColor, SetTextColor,
    UpdateWindow, HBRUSH, HDC, PAINTSTRUCT,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetMessageW, GetWindowRect, GetWindowTextW, KillTimer, LoadCursorW, MessageBoxW,
    MoveWindow, RegisterClassExW, SendMessageW, SetTimer, SetWindowTextW, ShowWindow,
    TranslateMessage, BM_GETCHECK, BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, BS_DEFPUSHBUTTON,
    BS_PUSHBUTTON, CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL,
    CS_HREDRAW, CS_VREDRAW, ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, IDC_ARROW,
    IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_YESNO, MSG, SW_SHOW,
    WM_CLOSE, WM_COMMAND, WM_CTLCOLORSTATIC, WM_DESTROY, WM_ERASEBKGND, WM_PAINT, WM_TIMER,
    WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_GROUP, WS_POPUP, WS_SYSMENU,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

const WM_SETFONT: u32 = 0x0030;
const BM_SETCHECK: u32 = 0x00F1;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;
const TIMER_WINPE_POLL: usize = 5101;

const ID_WP_RADIO_USB: isize = 5001;
const ID_WP_RADIO_ISO: isize = 5002;
const ID_WP_RADIO_INJECT: isize = 5003;
const ID_WP_CB_USB: isize = 5004;
const ID_WP_BTN_REFRESH_USB: isize = 5005;
const ID_WP_EDIT_ISO: isize = 5006;
const ID_WP_BTN_BROWSE_ISO: isize = 5007;
const ID_WP_EDIT_INJECT: isize = 5008;
const ID_WP_BTN_BROWSE_WIM: isize = 5009;
const ID_WP_EDIT_DRIVERS: isize = 5010;
const ID_WP_BTN_BROWSE_DRV: isize = 5011;
const ID_WP_CHK_AUTO_LAUNCH: isize = 5012;
const ID_WP_CHK_KEEP_CMD: isize = 5013;
const ID_WP_CHK_BACKUP: isize = 5014;
const ID_WP_EDIT_LOG: isize = 5015;
const ID_WP_BTN_START: isize = 5016;
const ID_WP_BTN_CLOSE: isize = 5017;

#[repr(C)]
struct OpenFileNameW {
    l_struct_size: u32,
    hwnd_owner: HWND,
    h_instance: HINSTANCE,
    lpstr_filter: *const u16,
    lpstr_custom_filter: *mut u16,
    n_max_cust_filter: u32,
    n_filter_index: u32,
    lpstr_file: *mut u16,
    n_max_file: u32,
    lpstr_file_title: *mut u16,
    n_max_file_title: u32,
    lpstr_initial_dir: *const u16,
    lpstr_title: *const u16,
    flags: u32,
    n_file_offset: u16,
    n_file_extension: u16,
    lpstr_def_ext: *const u16,
    l_cust_data: isize,
    lpfn_hook: isize,
    lp_template_name: *const u16,
    pv_reserved: *mut c_void,
    dw_reserved: u32,
    flags_ex: u32,
}

#[repr(C)]
struct BrowseInfoW {
    hwnd_owner: HWND,
    pidl_root: *const c_void,
    psz_display_name: *mut u16,
    lpsz_title: *const u16,
    ul_flags: u32,
    lpfn: isize,
    l_param: isize,
    i_image: i32,
}

#[derive(Clone, Copy)]
struct WinPeHandles {
    hwnd: HWND,
    radio_usb: HWND,
    radio_iso: HWND,
    radio_inject: HWND,
    cb_usb: HWND,
    btn_refresh_usb: HWND,
    edit_iso: HWND,
    btn_browse_iso: HWND,
    edit_inject: HWND,
    btn_browse_wim: HWND,
    edit_drivers: HWND,
    btn_browse_drv: HWND,
    chk_auto_launch: HWND,
    chk_keep_cmd: HWND,
    chk_backup: HWND,
    edit_log: HWND,
    btn_start: HWND,
    btn_close: HWND,
}

struct WinPeWorkerShared {
    running: bool,
    percent: f64,
    status_text: String,
    log_lines: Vec<String>,
    finished_report: Option<WinPeBuildReport>,
    finished_error: Option<String>,
}

struct WinPeDialogState {
    dpi: u32,
    fonts: FontSet,
    handles: WinPeHandles,
    env: WinPeEnvironmentInfo,
    usb_disks: Vec<UsbTargetDisk>,
    mode: WinPeOperationMode,
    status_text: String,
    worker: Arc<Mutex<WinPeWorkerShared>>,
    usb_modified: bool,
    done: bool,
}

thread_local! {
    /// 獨立於 `WINPE_STATE` 之外，確保 `WM_CTLCOLORSTATIC` 永不借用狀態。
    static WINPE_PANEL_BRUSH: Cell<HBRUSH> = const { Cell::new(null_mut()) };
    static WINPE_STATE: RefCell<Option<WinPeDialogState>> = const { RefCell::new(None) };
    static WINPE_CLASS_REG: RefCell<bool> = const { RefCell::new(false) };
}

fn msg_box(hwnd: HWND, title: &str, body: &str, flags: u32) -> i32 {
    let t = to_utf16_null(title);
    let b = to_utf16_null(body);
    unsafe { MessageBoxW(hwnd, b.as_ptr(), t.as_ptr(), flags) }
}

fn get_ctrl_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 1024];
    let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 0 {
        return String::new();
    }
    from_utf16_trimmed(&buf[..len as usize]).trim().to_string()
}

fn set_ctrl_text(hwnd: HWND, text: &str) {
    let w = to_utf16_null(text);
    unsafe {
        SetWindowTextW(hwnd, w.as_ptr());
    }
}

fn load_dyn_proc(dll_name: &str, proc_name: &[u8]) -> Option<unsafe extern "system" fn() -> isize> {
    unsafe {
        let dll = to_utf16_null(dll_name);
        let mut hmod = GetModuleHandleW(dll.as_ptr());
        if hmod.is_null() {
            hmod = LoadLibraryW(dll.as_ptr());
        }
        if hmod.is_null() {
            return None;
        }
        GetProcAddress(hmod, proc_name.as_ptr())
    }
}

fn pick_iso_save_path(hwnd: HWND, current: &str) -> Option<PathBuf> {
    type GetSaveFileNameWFn = unsafe extern "system" fn(*mut OpenFileNameW) -> i32;
    let proc = load_dyn_proc("comdlg32.dll", b"GetSaveFileNameW\0")?;
    let func: GetSaveFileNameWFn = unsafe { std::mem::transmute(proc) };

    let mut file_buf = [0u16; 520];
    let init_w = to_utf16_null(current);
    let copy_len = init_w.len().min(file_buf.len() - 1);
    file_buf[..copy_len].copy_from_slice(&init_w[..copy_len]);

    let filter = to_utf16_null("ISO 光碟映像 (*.iso)\0*.iso\0所有檔案 (*.*)\0*.*\0");
    let title = to_utf16_null("選擇 WinPE 開機 ISO 儲存位置");
    let def_ext = to_utf16_null("iso");

    let mut ofn = OpenFileNameW {
        l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
        hwnd_owner: hwnd,
        h_instance: null_mut(),
        lpstr_filter: filter.as_ptr(),
        lpstr_custom_filter: null_mut(),
        n_max_cust_filter: 0,
        n_filter_index: 1,
        lpstr_file: file_buf.as_mut_ptr(),
        n_max_file: file_buf.len() as u32,
        lpstr_file_title: null_mut(),
        n_max_file_title: 0,
        lpstr_initial_dir: null(),
        lpstr_title: title.as_ptr(),
        flags: 0x0000_0002 | 0x0000_0800 | 0x0000_0008, // OVERWRITEPROMPT | PATHMUSTEXIST | NOCHANGEDIR
        n_file_offset: 0,
        n_file_extension: 0,
        lpstr_def_ext: def_ext.as_ptr(),
        l_cust_data: 0,
        lpfn_hook: 0,
        lp_template_name: null(),
        pv_reserved: null_mut(),
        dw_reserved: 0,
        flags_ex: 0,
    };

    if unsafe { func(&mut ofn) } != 0 {
        let s = from_utf16_trimmed(&file_buf).trim().to_string();
        (!s.is_empty()).then(|| PathBuf::from(s))
    } else {
        None
    }
}

fn pick_wim_open_path(hwnd: HWND) -> Option<PathBuf> {
    type GetOpenFileNameWFn = unsafe extern "system" fn(*mut OpenFileNameW) -> i32;
    let proc = load_dyn_proc("comdlg32.dll", b"GetOpenFileNameW\0")?;
    let func: GetOpenFileNameWFn = unsafe { std::mem::transmute(proc) };

    let mut file_buf = [0u16; 520];
    let filter = to_utf16_null("Windows 映像 (*.wim)\0*.wim\0所有檔案 (*.*)\0*.*\0");
    let title = to_utf16_null("選擇既有 WinPE 映像 (boot.wim / WEPE64.WIM)");

    let mut ofn = OpenFileNameW {
        l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
        hwnd_owner: hwnd,
        h_instance: null_mut(),
        lpstr_filter: filter.as_ptr(),
        lpstr_custom_filter: null_mut(),
        n_max_cust_filter: 0,
        n_filter_index: 1,
        lpstr_file: file_buf.as_mut_ptr(),
        n_max_file: file_buf.len() as u32,
        lpstr_file_title: null_mut(),
        n_max_file_title: 0,
        lpstr_initial_dir: null(),
        lpstr_title: title.as_ptr(),
        flags: 0x0000_1000 | 0x0000_0800 | 0x0000_0008, // FILEMUSTEXIST | PATHMUSTEXIST | NOCHANGEDIR
        n_file_offset: 0,
        n_file_extension: 0,
        lpstr_def_ext: null(),
        l_cust_data: 0,
        lpfn_hook: 0,
        lp_template_name: null(),
        pv_reserved: null_mut(),
        dw_reserved: 0,
        flags_ex: 0,
    };

    if unsafe { func(&mut ofn) } != 0 {
        let s = from_utf16_trimmed(&file_buf).trim().to_string();
        (!s.is_empty()).then(|| PathBuf::from(s))
    } else {
        None
    }
}

fn pick_folder_path(hwnd: HWND, title_text: &str) -> Option<PathBuf> {
    type SHBrowseForFolderWFn = unsafe extern "system" fn(*mut BrowseInfoW) -> *mut c_void;
    type SHGetPathFromIDListWFn = unsafe extern "system" fn(*const c_void, *mut u16) -> i32;
    type CoTaskMemFreeFn = unsafe extern "system" fn(*mut c_void);

    let browse_proc = load_dyn_proc("shell32.dll", b"SHBrowseForFolderW\0")?;
    let getpath_proc = load_dyn_proc("shell32.dll", b"SHGetPathFromIDListW\0")?;
    let free_proc = load_dyn_proc("ole32.dll", b"CoTaskMemFree\0");

    let browse_fn: SHBrowseForFolderWFn = unsafe { std::mem::transmute(browse_proc) };
    let getpath_fn: SHGetPathFromIDListWFn = unsafe { std::mem::transmute(getpath_proc) };

    let mut display_buf = [0u16; 260];
    let title_w = to_utf16_null(title_text);
    let mut bi = BrowseInfoW {
        hwnd_owner: hwnd,
        pidl_root: null(),
        psz_display_name: display_buf.as_mut_ptr(),
        lpsz_title: title_w.as_ptr(),
        ul_flags: 0x0001 | 0x0010 | 0x0040, // RETURNONLYFSDIRS | EDITBOX | NEWDIALOGSTYLE
        lpfn: 0,
        l_param: 0,
        i_image: 0,
    };

    let pidl = unsafe { browse_fn(&mut bi) };
    if pidl.is_null() {
        return None;
    }
    let mut path_buf = [0u16; 260];
    let ok = unsafe { getpath_fn(pidl, path_buf.as_mut_ptr()) };
    if let Some(fp) = free_proc {
        let free_fn: CoTaskMemFreeFn = unsafe { std::mem::transmute(fp) };
        unsafe {
            free_fn(pidl);
        }
    }
    if ok != 0 {
        let s = from_utf16_trimmed(&path_buf).trim().to_string();
        (!s.is_empty()).then(|| PathBuf::from(s))
    } else {
        None
    }
}

fn default_iso_path() -> String {
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let desktop = PathBuf::from(profile).join("Desktop");
        if desktop.is_dir() {
            return desktop
                .join("SXPC-FastHddClone-WinPE.iso")
                .display()
                .to_string();
        }
    }
    std::env::temp_dir()
        .join("SXPC-FastHddClone-WinPE.iso")
        .display()
        .to_string()
}

fn default_drivers_dir() -> String {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let cand = dir.join("winpe").join("drivers");
            if cand.is_dir() {
                return cand.display().to_string();
            }
        }
    }
    String::new()
}

fn format_usb_label(u: &UsbTargetDisk) -> String {
    let letters = if u.drive_letters.is_empty() {
        "無代號".to_string()
    } else {
        u.drive_letters.join(" ")
    };
    let warn = if u.large_disk_warning {
        " [大容量外接碟!]"
    } else {
        ""
    };
    format!(
        "磁碟 #{} — {} ({}) [{}]{}",
        u.disk_index,
        u.model,
        format_bytes_human(u.size_bytes),
        letters,
        warn
    )
}

fn apply_mode_enable_state(handles: WinPeHandles, mode: WinPeOperationMode, running: bool) {
    let idle = !running;
    let en = |flag: bool| if flag { 1 } else { 0 };
    let is_usb = matches!(mode, WinPeOperationMode::CreateUsb);
    let is_iso = matches!(mode, WinPeOperationMode::CreateIso);
    let is_inj = matches!(mode, WinPeOperationMode::InjectExisting);
    unsafe {
        EnableWindow(handles.radio_usb, en(idle));
        EnableWindow(handles.radio_iso, en(idle));
        EnableWindow(handles.radio_inject, en(idle));
        EnableWindow(handles.cb_usb, en(idle && is_usb));
        EnableWindow(handles.btn_refresh_usb, en(idle && is_usb));
        EnableWindow(handles.edit_iso, en(idle && is_iso));
        EnableWindow(handles.btn_browse_iso, en(idle && is_iso));
        EnableWindow(handles.edit_inject, en(idle && is_inj));
        EnableWindow(handles.btn_browse_wim, en(idle && is_inj));
        EnableWindow(handles.edit_drivers, en(idle));
        EnableWindow(handles.btn_browse_drv, en(idle));
        EnableWindow(handles.chk_auto_launch, en(idle));
        EnableWindow(handles.chk_keep_cmd, en(idle && !is_inj));
        EnableWindow(handles.chk_backup, en(idle && is_inj));
        EnableWindow(handles.btn_start, en(idle));
        EnableWindow(handles.btn_close, en(idle));
    }
}

fn refresh_usb_combo_unborrowed() {
    let disks = enumerate_usb_target_disks();
    let labels: Vec<Vec<u16>> = disks
        .iter()
        .map(|d| to_utf16_null(&format_usb_label(d)))
        .collect();
    let handles_opt = WINPE_STATE.with(|cell| {
        cell.try_borrow_mut().ok().and_then(|mut g| {
            let s = g.as_mut()?;
            s.usb_disks = disks;
            Some(s.handles)
        })
    });
    if let Some(handles) = handles_opt {
        unsafe {
            SendMessageW(handles.cb_usb, CB_RESETCONTENT, 0, 0);
            if labels.is_empty() {
                let empty = to_utf16_null("（未偵測到可移除式 USB 隨身碟，請插入後按重整）");
                SendMessageW(handles.cb_usb, CB_ADDSTRING, 0, empty.as_ptr() as LPARAM);
                SendMessageW(handles.cb_usb, CB_SETCURSEL, 0, 0);
            } else {
                for l in &labels {
                    SendMessageW(handles.cb_usb, CB_ADDSTRING, 0, l.as_ptr() as LPARAM);
                }
                SendMessageW(handles.cb_usb, CB_SETCURSEL, 0, 0);
            }
        }
    }
}

fn make_child(
    parent: HWND,
    hinst: HINSTANCE,
    class: &str,
    text: &str,
    style: u32,
    id: isize,
    font: windows_sys::Win32::Graphics::Gdi::HFONT,
) -> HWND {
    let cw = to_utf16_null(class);
    let tw = to_utf16_null(text);
    let h = unsafe {
        CreateWindowExW(
            0,
            cw.as_ptr(),
            tw.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            0,
            0,
            10,
            10,
            parent,
            id as _,
            hinst,
            null(),
        )
    };
    unsafe {
        SendMessageW(h, WM_SETFONT, font as WPARAM, 1);
    }
    h
}

fn layout_winpe_controls(handles: WinPeHandles, dpi: u32) {
    let mut rc: RECT = unsafe { std::mem::zeroed() };
    unsafe {
        GetClientRect(handles.hwnd, &mut rc);
    }
    let pad = scale_px(18, dpi);
    let w = rc.right - pad * 2;
    let h_row = scale_px(24, dpi);
    let h_edit = scale_px(24, dpi);

    unsafe {
        let mut y = scale_px(82, dpi);
        MoveWindow(handles.radio_usb, pad, y, w, h_row, 0);
        y += scale_px(26, dpi);
        MoveWindow(handles.radio_iso, pad, y, w, h_row, 0);
        y += scale_px(26, dpi);
        MoveWindow(handles.radio_inject, pad, y, w, h_row, 0);

        let lbl_w = scale_px(142, dpi);
        let btn_w = scale_px(108, dpi);
        let gap = scale_px(8, dpi);
        let field_x = pad + lbl_w;
        let field_w = (w - lbl_w - btn_w - gap).max(120);

        y = scale_px(174, dpi);
        MoveWindow(handles.cb_usb, field_x, y, field_w, scale_px(180, dpi), 0);
        MoveWindow(
            handles.btn_refresh_usb,
            field_x + field_w + gap,
            y,
            btn_w,
            h_edit,
            0,
        );

        y += scale_px(34, dpi);
        MoveWindow(handles.edit_iso, field_x, y, field_w, h_edit, 0);
        MoveWindow(
            handles.btn_browse_iso,
            field_x + field_w + gap,
            y,
            btn_w,
            h_edit,
            0,
        );

        y += scale_px(34, dpi);
        MoveWindow(handles.edit_inject, field_x, y, field_w, h_edit, 0);
        MoveWindow(
            handles.btn_browse_wim,
            field_x + field_w + gap,
            y,
            btn_w,
            h_edit,
            0,
        );

        y += scale_px(34, dpi);
        MoveWindow(handles.edit_drivers, field_x, y, field_w, h_edit, 0);
        MoveWindow(
            handles.btn_browse_drv,
            field_x + field_w + gap,
            y,
            btn_w,
            h_edit,
            0,
        );

        y += scale_px(34, dpi);
        MoveWindow(handles.chk_auto_launch, pad, y, w, scale_px(22, dpi), 0);
        y += scale_px(24, dpi);
        MoveWindow(handles.chk_keep_cmd, pad, y, w, scale_px(22, dpi), 0);
        y += scale_px(24, dpi);
        MoveWindow(handles.chk_backup, pad, y, w, scale_px(22, dpi), 0);

        y += scale_px(30, dpi);
        let log_h = (rc.bottom - y - scale_px(64, dpi)).max(scale_px(90, dpi));
        MoveWindow(handles.edit_log, pad, y, w, log_h, 0);

        let by = rc.bottom - scale_px(44, dpi);
        let bw_start = scale_px(164, dpi);
        let bw_close = scale_px(92, dpi);
        MoveWindow(
            handles.btn_close,
            rc.right - pad - bw_close,
            by,
            bw_close,
            scale_px(30, dpi),
            0,
        );
        MoveWindow(
            handles.btn_start,
            rc.right - pad - bw_close - gap - bw_start,
            by,
            bw_start,
            scale_px(30, dpi),
            0,
        );
        InvalidateRect(handles.hwnd, null(), 0);
    }
}

fn paint_winpe_dialog(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    let hdc: HDC = unsafe { BeginPaint(hwnd, &mut ps) };
    let mut rc: RECT = unsafe { std::mem::zeroed() };
    unsafe {
        GetClientRect(hwnd, &mut rc);
    }
    fill_rect_color(hdc, &rc, C_BG_PANEL);

    let snap = WINPE_STATE.with(|cell| {
        cell.try_borrow().ok().and_then(|g| {
            let s = g.as_ref()?;
            Some((
                s.dpi,
                (s.fonts.section, s.fonts.small_bold, s.fonts.small),
                s.env.winre_wim_path.is_some(),
                s.env.adk_winpe_wim_path.is_some(),
                s.env.etfsboot_path.is_some(),
                s.env.dism_available && s.env.bcdedit_available,
                s.status_text.clone(),
            ))
        })
    });

    if let Some((
        dpi,
        (f_section, f_small_bold, f_small),
        has_winre,
        has_adk,
        has_etfs,
        has_tools,
        status,
    )) = snap
    {
        let pad = scale_px(18, dpi);
        let header_r = RECT {
            left: 0,
            top: 0,
            right: rc.right,
            bottom: scale_px(44, dpi),
        };
        fill_rect_color(hdc, &header_r, C_BG_WINDOW);
        draw_line(
            hdc,
            0,
            header_r.bottom,
            rc.right,
            header_r.bottom,
            C_BORDER_SUBTLE,
            1,
        );
        draw_text_ex(
            hdc,
            "SXPC 三鈊電腦 — WinPE 開機隨身碟 / ISO 製作與注入器",
            &RECT {
                left: pad,
                top: scale_px(8, dpi),
                right: rc.right - pad,
                bottom: scale_px(38, dpi),
            },
            f_section,
            C_ACCENT_CYAN,
            ALIGN_LEFT,
        );

        let (env_msg, env_color) = if has_winre && has_tools {
            (
                if has_etfs {
                    "✓ 已偵測本機繁中 Winre.wim 與開機檔，免裝 ADK 即可製作 UEFI + BIOS 雙開機碟 / ISO！"
                } else {
                    "✓ 已偵測本機繁中 Winre.wim（ISO 為 UEFI 模式；USB 支援 UEFI + Legacy BIOS 雙開機）"
                },
                C_GREEN_OK,
            )
        } else if has_adk && has_tools {
            (
                "✓ 已偵測 Windows ADK winpe.wim，可直接製作雙開機隨身碟 / ISO",
                C_GREEN_OK,
            )
        } else {
            (
                "⚠ 未自動偵測到 Winre.wim / ADK（仍可使用「注入既有 PE」或以系統管理員身分執行）",
                C_ACCENT_GOLD,
            )
        };
        draw_text_ex(
            hdc,
            env_msg,
            &RECT {
                left: pad,
                top: scale_px(52, dpi),
                right: rc.right - pad,
                bottom: scale_px(76, dpi),
            },
            f_small_bold,
            env_color,
            ALIGN_LEFT,
        );

        draw_line(
            hdc,
            pad,
            scale_px(164, dpi),
            rc.right - pad,
            scale_px(164, dpi),
            C_BORDER_SUBTLE,
            1,
        );

        let mut y = scale_px(174, dpi);
        let lbl_r = |yy: i32| RECT {
            left: pad,
            top: yy,
            right: pad + scale_px(138, dpi),
            bottom: yy + scale_px(24, dpi),
        };
        draw_text_ex(
            hdc,
            "目標 USB 隨身碟：",
            &lbl_r(y),
            f_small_bold,
            C_TEXT_PRIMARY,
            ALIGN_LEFT,
        );
        y += scale_px(34, dpi);
        draw_text_ex(
            hdc,
            "ISO 映像輸出路徑：",
            &lbl_r(y),
            f_small_bold,
            C_TEXT_PRIMARY,
            ALIGN_LEFT,
        );
        y += scale_px(34, dpi);
        draw_text_ex(
            hdc,
            "既有 PE / WIM 路徑：",
            &lbl_r(y),
            f_small_bold,
            C_TEXT_PRIMARY,
            ALIGN_LEFT,
        );
        y += scale_px(34, dpi);
        draw_text_ex(
            hdc,
            "選配驅動資料夾：",
            &lbl_r(y),
            f_small_bold,
            C_TEXT_SECONDARY,
            ALIGN_LEFT,
        );

        draw_text_ex(
            hdc,
            &status,
            &RECT {
                left: pad,
                top: rc.bottom - scale_px(40, dpi),
                right: rc.right - pad - scale_px(280, dpi),
                bottom: rc.bottom - scale_px(12, dpi),
            },
            f_small,
            if status.contains("失敗") || status.contains("錯誤") {
                C_RED_WARN
            } else if status.contains("完成") {
                C_GREEN_OK
            } else {
                C_ACCENT_CYAN
            },
            ALIGN_LEFT,
        );
    }

    unsafe {
        EndPaint(hwnd, &ps);
    }
}

fn start_winpe_action_unborrowed() {
    let snap = WINPE_STATE.with(|cell| {
        cell.try_borrow().ok().and_then(|g| {
            let s = g.as_ref()?;
            Some((
                s.handles,
                s.mode,
                s.usb_disks.clone(),
                Arc::clone(&s.worker),
            ))
        })
    });
    let Some((handles, mode, usb_disks, worker)) = snap else {
        return;
    };

    let auto_launch =
        unsafe { SendMessageW(handles.chk_auto_launch, BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;
    let keep_cmd =
        unsafe { SendMessageW(handles.chk_keep_cmd, BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;
    let backup =
        unsafe { SendMessageW(handles.chk_backup, BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;
    let iso_text = get_ctrl_text(handles.edit_iso);
    let inject_text = get_ctrl_text(handles.edit_inject);
    let drivers_text = get_ctrl_text(handles.edit_drivers);

    let gui_exe_path =
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("SXPC-FastHddClone.exe"));
    let cli_exe_path = gui_exe_path
        .parent()
        .map(|d| d.join("sxpc-clone-cli.exe"))
        .filter(|p| p.is_file());

    let mut target_usb_idx = None;
    match mode {
        WinPeOperationMode::CreateUsb => {
            let sel = unsafe { SendMessageW(handles.cb_usb, CB_GETCURSEL, 0, 0) };
            let Some(usb) = (sel >= 0).then(|| usb_disks.get(sel as usize)).flatten() else {
                msg_box(
                    handles.hwnd,
                    "未選擇隨身碟",
                    "請先插入可移除式 USB 隨身碟並點擊「重整」，再開始製作。",
                    MB_OK | MB_ICONWARNING,
                );
                return;
            };
            let letters = if usb.drive_letters.is_empty() {
                "無代號".to_string()
            } else {
                usb.drive_letters.join(", ")
            };
            let extra = if usb.large_disk_warning {
                "\n\n⚠️ 警告：此裝置容量大於 128 GiB，可能是外接資料硬碟，請務必再三確認沒有選錯！"
            } else {
                ""
            };
            let warn_body = format!(
                "即將清除並重新分割格式化以下 USB 隨身碟，製作 UEFI + Legacy BIOS 雙開機 SXPC 繁中救援碟：\n\n\
                 磁碟編號：磁碟 #{}\n裝置型號：{}\n容量：{}\n目前磁碟機代號：{}\n\n\
                 ※ 隨身碟內所有原有資料將永久刪除！{}\n\n確定立即開始製作嗎？",
                usb.disk_index,
                usb.model,
                format_bytes_human(usb.size_bytes),
                letters,
                extra
            );
            if msg_box(
                handles.hwnd,
                "SXPC 三鈊電腦 — 隨身碟清除警告",
                &warn_body,
                MB_YESNO | MB_ICONWARNING,
            ) != IDYES
            {
                return;
            }
            if usb.large_disk_warning
                && msg_box(
                    handles.hwnd,
                    "第二次確認 — 大容量外接碟",
                    "您選擇的目標超過 128 GiB，再次確認要清空此磁碟並建立 WinPE 開機區嗎？",
                    MB_YESNO | MB_ICONERROR,
                ) != IDYES
            {
                return;
            }
            target_usb_idx = Some(usb.disk_index);
        }
        WinPeOperationMode::CreateIso => {
            if iso_text.is_empty() {
                msg_box(
                    handles.hwnd,
                    "未指定輸出路徑",
                    "請選擇 WinPE 開機 ISO 映像檔的儲存路徑。",
                    MB_OK | MB_ICONWARNING,
                );
                return;
            }
        }
        WinPeOperationMode::InjectExisting => {
            if inject_text.is_empty() {
                msg_box(
                    handles.hwnd,
                    "未指定既有 PE",
                    "請選擇現有 WinPE 隨身碟根目錄或 boot.wim / WEPE64.WIM 檔案。",
                    MB_OK | MB_ICONWARNING,
                );
                return;
            }
        }
    }

    let opts = WinPeBuildOptions {
        mode,
        base_source: WinPeBaseSource::AutoDetect,
        target_usb_disk_index: target_usb_idx,
        output_iso_path: (!iso_text.is_empty()).then(|| PathBuf::from(iso_text)),
        existing_wim_or_drive: (!inject_text.is_empty()).then(|| PathBuf::from(inject_text)),
        gui_exe_path,
        cli_exe_path,
        drivers_dir: (!drivers_text.is_empty()).then(|| PathBuf::from(drivers_text)),
        auto_launch_gui: auto_launch,
        keep_cmd_after_exit: keep_cmd,
        backup_existing_wim: backup,
        volume_label: "SXPC_WINPE".to_string(),
    };

    {
        let mut ws = worker.lock().unwrap_or_else(|e| e.into_inner());
        ws.running = true;
        ws.percent = 0.0;
        ws.status_text = format!("正在啟動：{}…", mode.label_zh());
        ws.log_lines = vec![format!("▶ 開始執行：{}", mode.label_zh())];
        ws.finished_report = None;
        ws.finished_error = None;
    }

    WINPE_STATE.with(|cell| {
        if let Ok(mut g) = cell.try_borrow_mut() {
            if let Some(s) = g.as_mut() {
                s.status_text = format!("正在執行：{}…", mode.label_zh());
            }
        }
    });
    set_ctrl_text(
        handles.edit_log,
        &format!("▶ 開始執行：{}…\r\n", mode.label_zh()),
    );
    apply_mode_enable_state(handles, mode, true);
    unsafe {
        SetTimer(handles.hwnd, TIMER_WINPE_POLL, 150, None);
        InvalidateRect(handles.hwnd, null(), 0);
    }

    thread::spawn(move || {
        let res = execute_winpe_build(&opts, |p| {
            if let Ok(mut ws) = worker.lock() {
                ws.percent = p.percent;
                ws.status_text = format!(
                    "[{}/{}] {:.0}% {}",
                    p.step_index, p.total_steps, p.percent, p.message
                );
                let line = format!("[{}/{}] {}", p.step_index, p.total_steps, p.message);
                if ws.log_lines.last().map(String::as_str) != Some(line.as_str()) {
                    ws.log_lines.push(line);
                }
            }
        });
        let mut ws = worker.lock().unwrap_or_else(|e| e.into_inner());
        ws.running = false;
        match res {
            Ok(rep) => {
                for n in &rep.notes {
                    ws.log_lines.push(format!("• {}", n));
                }
                ws.log_lines.push(format!(
                    "✓ 全部完成！目標：{}（耗時 {:.1} 秒，驅動 {} 個）",
                    rep.output_target, rep.elapsed_secs, rep.drivers_injected
                ));
                ws.status_text = format!("完成！耗時 {:.1} 秒", rep.elapsed_secs);
                ws.finished_report = Some(rep);
            }
            Err(e) => {
                let msg = e.to_string();
                ws.log_lines.push(format!("✗ 發生錯誤：{}", msg));
                ws.status_text = "作業失敗，請檢視上方日誌。".to_string();
                ws.finished_error = Some(msg);
            }
        }
    });
}

unsafe extern "system" fn winpe_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_CTLCOLORSTATIC => {
            let hdc = wparam as HDC;
            SetTextColor(hdc, C_TEXT_PRIMARY);
            SetBkColor(hdc, C_BG_PANEL);
            WINPE_PANEL_BRUSH.with(|b| b.get() as LRESULT)
        }
        WM_PAINT => {
            paint_winpe_dialog(hwnd);
            0
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as isize;
            match id {
                ID_WP_RADIO_USB | ID_WP_RADIO_ISO | ID_WP_RADIO_INJECT => {
                    let new_mode = match id {
                        ID_WP_RADIO_USB => WinPeOperationMode::CreateUsb,
                        ID_WP_RADIO_ISO => WinPeOperationMode::CreateIso,
                        _ => WinPeOperationMode::InjectExisting,
                    };
                    let handles_opt = WINPE_STATE.with(|cell| {
                        cell.try_borrow_mut().ok().and_then(|mut g| {
                            let s = g.as_mut()?;
                            s.mode = new_mode;
                            Some(s.handles)
                        })
                    });
                    if let Some(handles) = handles_opt {
                        // 切換至既有 PE 注入時預設取消自動啟動，以免搶佔微PE等原外殼桌面
                        let auto_chk = if matches!(new_mode, WinPeOperationMode::InjectExisting) {
                            BST_UNCHECKED
                        } else {
                            BST_CHECKED
                        };
                        SendMessageW(handles.chk_auto_launch, BM_SETCHECK, auto_chk, 0);
                        apply_mode_enable_state(handles, new_mode, false);
                    }
                }
                ID_WP_BTN_REFRESH_USB => refresh_usb_combo_unborrowed(),
                ID_WP_BTN_BROWSE_ISO => {
                    let h_edit = WINPE_STATE.with(|cell| {
                        cell.try_borrow()
                            .ok()
                            .and_then(|g| g.as_ref().map(|s| s.handles.edit_iso))
                    });
                    if let Some(edit) = h_edit {
                        let cur = get_ctrl_text(edit);
                        if let Some(p) = pick_iso_save_path(hwnd, &cur) {
                            set_ctrl_text(edit, &p.display().to_string());
                        }
                    }
                }
                ID_WP_BTN_BROWSE_WIM => {
                    let h_edit = WINPE_STATE.with(|cell| {
                        cell.try_borrow()
                            .ok()
                            .and_then(|g| g.as_ref().map(|s| s.handles.edit_inject))
                    });
                    if let Some(edit) = h_edit {
                        if let Some(p) = pick_wim_open_path(hwnd) {
                            set_ctrl_text(edit, &p.display().to_string());
                        }
                    }
                }
                ID_WP_BTN_BROWSE_DRV => {
                    let h_edit = WINPE_STATE.with(|cell| {
                        cell.try_borrow()
                            .ok()
                            .and_then(|g| g.as_ref().map(|s| s.handles.edit_drivers))
                    });
                    if let Some(edit) = h_edit {
                        if let Some(p) = pick_folder_path(
                            hwnd,
                            "選擇 x64 Pre-OS 驅動程式資料夾（Intel VMD / NVMe / RAID）",
                        ) {
                            set_ctrl_text(edit, &p.display().to_string());
                        }
                    }
                }
                ID_WP_BTN_START => start_winpe_action_unborrowed(),
                ID_WP_BTN_CLOSE => {
                    let running = WINPE_STATE.with(|cell| {
                        cell.try_borrow()
                            .ok()
                            .and_then(|g| {
                                g.as_ref()
                                    .and_then(|s| s.worker.lock().ok().map(|w| w.running))
                            })
                            .unwrap_or(false)
                    });
                    if !running {
                        WINPE_STATE.with(|cell| {
                            if let Ok(mut g) = cell.try_borrow_mut() {
                                if let Some(s) = g.as_mut() {
                                    s.done = true;
                                }
                            }
                        });
                        DestroyWindow(hwnd);
                    }
                }
                _ => {}
            }
            0
        }
        WM_TIMER if wparam == TIMER_WINPE_POLL => {
            let mut log_full = String::new();
            let mut done_rep = None;
            let mut done_err = None;
            let mut info = None;
            WINPE_STATE.with(|cell| {
                if let Ok(mut g) = cell.try_borrow_mut() {
                    if let Some(s) = g.as_mut() {
                        if let Ok(mut ws) = s.worker.lock() {
                            s.status_text = ws.status_text.clone();
                            log_full = ws.log_lines.join("\r\n");
                            if !ws.running {
                                done_rep = ws.finished_report.take();
                                done_err = ws.finished_error.take();
                                info = Some((s.handles, s.mode));
                            }
                        }
                        if matches!(
                            done_rep.as_ref().map(|r| r.mode),
                            Some(WinPeOperationMode::CreateUsb)
                        ) {
                            s.usb_modified = true;
                        }
                    }
                }
            });

            if let Some(h_log) = WINPE_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|s| s.handles.edit_log))
            }) {
                set_ctrl_text(h_log, &log_full);
            }
            if let Some((handles, mode)) = info {
                KillTimer(hwnd, TIMER_WINPE_POLL);
                apply_mode_enable_state(handles, mode, false);
                if let Some(rep) = done_rep {
                    msg_box(
                        hwnd,
                        "WinPE 作業完成",
                        &format!(
                            "模式：{}\n輸出目標：{}\n基底映像：{}\n注入驅動數：{}\nUEFI 開機：{} / Legacy BIOS 開機：{}\n耗時：{:.1} 秒",
                            rep.mode.label_zh(),
                            rep.output_target,
                            rep.base_wim_used,
                            rep.drivers_injected,
                            if rep.uefi_bootable { "支援 ✓" } else { "否" },
                            if rep.bios_bootable { "支援 ✓" } else { "否" },
                            rep.elapsed_secs
                        ),
                        MB_OK | MB_ICONINFORMATION,
                    );
                } else if let Some(err) = done_err {
                    msg_box(hwnd, "WinPE 作業失敗", &err, MB_OK | MB_ICONERROR);
                }
            }
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_CLOSE => {
            let running = WINPE_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| {
                        g.as_ref()
                            .and_then(|s| s.worker.lock().ok().map(|w| w.running))
                    })
                    .unwrap_or(false)
            });
            if running {
                msg_box(
                    hwnd,
                    "正在製作中",
                    "WinPE 映像目前正在處理，請等待 DISM 完成卸載後再關閉視窗。",
                    MB_OK | MB_ICONWARNING,
                );
                return 0;
            }
            WINPE_STATE.with(|cell| {
                if let Ok(mut g) = cell.try_borrow_mut() {
                    if let Some(s) = g.as_mut() {
                        s.done = true;
                    }
                }
            });
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            WINPE_STATE.with(|cell| {
                if let Ok(mut g) = cell.try_borrow_mut() {
                    if let Some(s) = g.as_mut() {
                        s.done = true;
                    }
                }
            });
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 顯示內建圖形化「WinPE 開機隨身碟 / ISO 製作與注入器」視窗。
/// 回傳 `true` 代表使用者製作並修改了實體 USB 隨身碟（主視窗應重新掃描磁碟）。
pub fn show_winpe_dialog_window(parent: HWND, dpi: u32) -> bool {
    let fonts = FontSet::new(dpi);
    let hinst: HINSTANCE = unsafe { GetModuleHandleW(null()) };
    let class_name = to_utf16_null("SXPC_WinPeDialog_V1");

    WINPE_CLASS_REG.with(|reg| {
        if !*reg.borrow() {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(winpe_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: null_mut(),
                hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
                hbrBackground: null_mut(),
                lpszMenuName: null(),
                lpszClassName: class_name.as_ptr(),
                hIconSm: null_mut(),
            };
            unsafe {
                RegisterClassExW(&wc);
            }
            *reg.borrow_mut() = true;
        }
    });

    let brush = unsafe { CreateSolidBrush(C_BG_PANEL) };
    WINPE_PANEL_BRUSH.with(|b| b.set(brush));

    let client_w = scale_px(690, dpi);
    let client_h = scale_px(566, dpi);
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
    let mut adj = RECT {
        left: 0,
        top: 0,
        right: client_w,
        bottom: client_h,
    };
    unsafe {
        AdjustWindowRectEx(&mut adj, style, 0, 0);
    }
    let win_w = adj.right - adj.left;
    let win_h = adj.bottom - adj.top;

    let mut parent_rc: RECT = unsafe { std::mem::zeroed() };
    unsafe {
        GetWindowRect(parent, &mut parent_rc);
    }
    let x = parent_rc.left + ((parent_rc.right - parent_rc.left) - win_w) / 2;
    let y = parent_rc.top + ((parent_rc.bottom - parent_rc.top) - win_h) / 2;

    let title = to_utf16_null("SXPC 三鈊電腦 — WinPE 開機隨身碟 / ISO 製作與注入器");
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            style,
            x.max(10),
            y.max(10),
            win_w,
            win_h,
            parent,
            null_mut(),
            hinst,
            null(),
        )
    };
    if hwnd.is_null() {
        unsafe {
            DeleteObject(brush);
        }
        return false;
    }

    let radio_usb = make_child(
        hwnd,
        hinst,
        "BUTTON",
        "製作 SXPC 繁中 WinPE 開機隨身碟（UEFI + Legacy BIOS 雙開機，免裝 ADK）",
        BS_AUTORADIOBUTTON as u32 | WS_GROUP | WS_TABSTOP,
        ID_WP_RADIO_USB,
        fonts.body_bold,
    );
    let radio_iso = make_child(
        hwnd,
        hinst,
        "BUTTON",
        "製作 SXPC 繁中 WinPE 開機 ISO 映像檔（支援 Ventoy / Rufus / 虛擬機，免裝 ADK）",
        BS_AUTORADIOBUTTON as u32 | WS_TABSTOP,
        ID_WP_RADIO_ISO,
        fonts.body_bold,
    );
    let radio_inject = make_child(
        hwnd,
        hinst,
        "BUTTON",
        "注入現有 WinPE 隨身碟 / boot.wim（支援微PE WEPE64.WIM / 優啟通 / 標準 PE）",
        BS_AUTORADIOBUTTON as u32 | WS_TABSTOP,
        ID_WP_RADIO_INJECT,
        fonts.body_bold,
    );
    let cb_usb = make_child(
        hwnd,
        hinst,
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP,
        ID_WP_CB_USB,
        fonts.small,
    );
    let btn_refresh_usb = make_child(
        hwnd,
        hinst,
        "BUTTON",
        "重整隨身碟",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        ID_WP_BTN_REFRESH_USB,
        fonts.small,
    );
    let edit_iso = make_child(
        hwnd,
        hinst,
        "EDIT",
        &default_iso_path(),
        WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP,
        ID_WP_EDIT_ISO,
        fonts.small,
    );
    let btn_browse_iso = make_child(
        hwnd,
        hinst,
        "BUTTON",
        "選擇存檔…",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        ID_WP_BTN_BROWSE_ISO,
        fonts.small,
    );
    let edit_inject = make_child(
        hwnd,
        hinst,
        "EDIT",
        "",
        WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP,
        ID_WP_EDIT_INJECT,
        fonts.small,
    );
    let btn_browse_wim = make_child(
        hwnd,
        hinst,
        "BUTTON",
        "選擇 WIM…",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        ID_WP_BTN_BROWSE_WIM,
        fonts.small,
    );
    let edit_drivers = make_child(
        hwnd,
        hinst,
        "EDIT",
        &default_drivers_dir(),
        WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP,
        ID_WP_EDIT_DRIVERS,
        fonts.small,
    );
    let btn_browse_drv = make_child(
        hwnd,
        hinst,
        "BUTTON",
        "瀏覽資料夾…",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        ID_WP_BTN_BROWSE_DRV,
        fonts.small,
    );
    let chk_auto_launch = make_child(
        hwnd,
        hinst,
        "BUTTON",
        "開機後自動啟動 SXPC-FastHddClone.exe",
        BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
        ID_WP_CHK_AUTO_LAUNCH,
        fonts.small,
    );
    let chk_keep_cmd = make_child(
        hwnd,
        hinst,
        "BUTTON",
        "關閉程式後保留命令提示字元 (CMD) 方便維修排錯",
        BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
        ID_WP_CHK_KEEP_CMD,
        fonts.small,
    );
    let chk_backup = make_child(
        hwnd,
        hinst,
        "BUTTON",
        "注入既有 boot.wim 前自動建立 .sxpc.bak 安全備份",
        BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
        ID_WP_CHK_BACKUP,
        fonts.small,
    );
    let edit_log = make_child(
        hwnd,
        hinst,
        "EDIT",
        "說明：\r\n• 選擇「製作隨身碟」將自動建立 UEFI + Legacy BIOS 雙開機（老 Intel 第 4 代主機板亦支援）。\r\n• 選擇「製作 ISO」無需 Windows ADK，適合放入 Ventoy 或於虛擬機測試。\r\n• 選擇「注入既有 PE」可直接填隨身碟根目錄（如 E:\\）或選擇 WEPE64.WIM / boot.wim，並保留既有桌面外殼。",
        WS_BORDER
            | WS_VSCROLL
            | ES_MULTILINE as u32
            | ES_AUTOVSCROLL as u32
            | ES_READONLY as u32,
        ID_WP_EDIT_LOG,
        fonts.small,
    );
    let btn_start = make_child(
        hwnd,
        hinst,
        "BUTTON",
        "開始製作 / 注入",
        BS_DEFPUSHBUTTON as u32 | WS_TABSTOP,
        ID_WP_BTN_START,
        fonts.body_bold,
    );
    let btn_close = make_child(
        hwnd,
        hinst,
        "BUTTON",
        "關閉",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        ID_WP_BTN_CLOSE,
        fonts.body,
    );

    for ctrl in [
        radio_usb,
        radio_iso,
        radio_inject,
        chk_auto_launch,
        chk_keep_cmd,
        chk_backup,
    ] {
        disable_visual_theme(ctrl);
    }

    let handles = WinPeHandles {
        hwnd,
        radio_usb,
        radio_iso,
        radio_inject,
        cb_usb,
        btn_refresh_usb,
        edit_iso,
        btn_browse_iso,
        edit_inject,
        btn_browse_wim,
        edit_drivers,
        btn_browse_drv,
        chk_auto_launch,
        chk_keep_cmd,
        chk_backup,
        edit_log,
        btn_start,
        btn_close,
    };

    let env = probe_winpe_environment();
    let default_mode = WinPeOperationMode::CreateIso;
    let state = WinPeDialogState {
        dpi,
        fonts,
        handles,
        env,
        usb_disks: Vec::new(),
        mode: default_mode,
        status_text: "待命：請選擇製作或注入模式。".to_string(),
        worker: Arc::new(Mutex::new(WinPeWorkerShared {
            running: false,
            percent: 0.0,
            status_text: String::new(),
            log_lines: Vec::new(),
            finished_report: None,
            finished_error: None,
        })),
        usb_modified: false,
        done: false,
    };
    WINPE_STATE.with(|cell| {
        *cell.borrow_mut() = Some(state);
    });

    unsafe {
        SendMessageW(radio_iso, BM_SETCHECK, BST_CHECKED, 0);
        SendMessageW(chk_auto_launch, BM_SETCHECK, BST_CHECKED, 0);
        SendMessageW(chk_keep_cmd, BM_SETCHECK, BST_CHECKED, 0);
        SendMessageW(chk_backup, BM_SETCHECK, BST_CHECKED, 0);
    }
    layout_winpe_controls(handles, dpi);
    refresh_usb_combo_unborrowed();
    apply_mode_enable_state(handles, default_mode, false);

    unsafe {
        EnableWindow(parent, 0);
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        SetFocus(btn_start);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            let done = WINPE_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|s| s.done))
                    .unwrap_or(true)
            });
            if done {
                break;
            }
        }
        EnableWindow(parent, 1);
        DeleteObject(brush);
    }

    let modified = WINPE_STATE.with(|cell| {
        cell.try_borrow_mut()
            .ok()
            .and_then(|mut g| g.take().map(|s| s.usb_modified))
            .unwrap_or(false)
    });
    WINPE_PANEL_BRUSH.with(|b| b.set(null_mut()));
    modified
}
