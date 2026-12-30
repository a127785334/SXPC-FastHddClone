//! M2 磁碟整備工具對話框與執行流程（初始化 MBR/GPT、MBR↔GPT 無損轉換、4K 建區與 NTFS/exFAT/FAT32(>32GB) 格式化）。

use super::theme::{
    disable_visual_theme, draw_text_ex, fill_rect_color, scale_px, FontSet, ALIGN_LEFT,
    C_ACCENT_CYAN, C_ACCENT_GOLD, C_BG_PANEL, C_TEXT_PRIMARY,
};
use fast_hdd_clone_core::disk::windows_disk::WindowsRawDisk;
use fast_hdd_clone_core::disk::DiskInfo;
use fast_hdd_clone_core::fs::windows_format::{format_partition_windows, WindowsFormatFs};
use fast_hdd_clone_core::partition::convert::{
    check_gpt_to_mbr, check_mbr_to_gpt, convert_gpt_to_mbr, convert_mbr_to_gpt,
};
use fast_hdd_clone_core::partition::writer::{
    create_aligned_partition, initialize_disk, NewPartitionKind, NewPartitionSpec,
};
use fast_hdd_clone_core::partition::{PartitionCategory, PartitionInfo, PartitionStyle};
use fast_hdd_clone_core::text_zhtw::{format_bytes_human, from_utf16_trimmed, to_utf16_null};
use std::cell::RefCell;
use std::ptr::{null, null_mut};
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, EndPaint, SelectObject, SetBkColor, SetTextColor, UpdateWindow,
    HBRUSH, HDC, PAINTSTRUCT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowRect, GetWindowTextW, LoadCursorW, MessageBoxW, RegisterClassExW, SendMessageW,
    ShowWindow, TranslateMessage, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CBS_DROPDOWNLIST, CB_ADDSTRING,
    CB_GETCURSEL, CB_SETCURSEL, CS_HREDRAW, CS_VREDRAW, ES_AUTOHSCROLL, IDC_ARROW, IDNO, IDYES,
    MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_YESNO,
    MB_YESNOCANCEL, MSG, SW_SHOW, WM_CLOSE, WM_COMMAND, WM_CTLCOLORSTATIC, WM_DESTROY,
    WM_ERASEBKGND, WM_PAINT, WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN,
    WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

const WM_SETFONT: u32 = 0x0030;
const ID_M2_CB_TARGET: isize = 4001;
const ID_M2_CB_FS: isize = 4002;
const ID_M2_EDIT_LABEL: isize = 4003;
const ID_M2_BTN_OK: isize = 4004;
const ID_M2_BTN_CANCEL: isize = 4005;

fn mbox(hwnd: HWND, title: &str, body: &str, flags: u32) -> i32 {
    let t = to_utf16_null(title);
    let b = to_utf16_null(body);
    unsafe { MessageBoxW(hwnd, b.as_ptr(), t.as_ptr(), flags) }
}

fn guard_system_disk(hwnd: HWND, disk: &DiskInfo, is_winpe: bool, action: &str) -> bool {
    if !is_winpe && disk.is_system_disk {
        mbox(
            hwnd,
            "安全防護已攔截",
            &format!(
                "磁碟 {} ({}) 為目前運作中之 Windows 系統碟！\n桌面模式已硬鎖禁止執行「{}」。\n若確實需要操作系統碟，請改由 WinPE 開機救援碟執行。",
                disk.index, disk.model, action
            ),
            MB_OK | MB_ICONERROR,
        );
        return false;
    }
    true
}

/// 初始化未格式化/空白磁碟為 MBR 或 GPT。回傳是否已修改磁碟（需重新掃描）。
pub fn run_init_disk_workflow(parent: HWND, disk: &DiskInfo, is_winpe: bool) -> bool {
    if !guard_system_disk(parent, disk, is_winpe, "初始化 MBR / GPT") {
        return false;
    }

    let choice = mbox(
        parent,
        "初始化磁碟 — 選擇分割表格式",
        &format!(
            "目標磁碟：磁碟 {} — {} ({})\n目前格式：{}\n\n\
             請選擇要初始化的分割表格式：\n\
             • 按「是 (Y)」→ GPT（推薦，支援 >2TB 與 UEFI 開機）\n\
             • 按「否 (N)」→ MBR（傳統 BIOS 相容，上限 2TB）\n\
             • 按「取消」→ 放棄操作",
            disk.index,
            disk.model,
            format_bytes_human(disk.size_bytes),
            disk.partition_table.style.label_zh()
        ),
        MB_YESNOCANCEL | MB_ICONQUESTION,
    );
    let style = match choice {
        IDYES => PartitionStyle::Gpt,
        IDNO => PartitionStyle::Mbr,
        _ => return false,
    };

    let confirm = mbox(
        parent,
        "SXPC 三鈊電腦 — 危險操作確認",
        &format!(
            "確定要將以下磁碟初始化為「{}」嗎？\n\n\
             磁碟 {}：{}\n容量：{}\n序號：{}\n\n\
             ※ 此操作會清除該硬碟首尾分割表資訊，所有現有分割區將無法存取！",
            style.label_zh(),
            disk.index,
            disk.model,
            format_bytes_human(disk.size_bytes),
            disk.serial
        ),
        MB_YESNO | MB_ICONWARNING,
    );
    if confirm != IDYES {
        return false;
    }

    let res = (|| -> Result<String, String> {
        let dev = WindowsRawDisk::open_readwrite_locked(&disk.device_path, Some(disk.index))
            .map_err(|e| e.to_string())?;
        let table = initialize_disk(&dev, style).map_err(|e| e.to_string())?;
        dev.refresh_partition_table();
        Ok(format!(
            "磁碟 {} 已成功初始化為 {}！\n簽章 / GUID：{}",
            disk.index,
            table.style.label_zh(),
            table.disk_signature_or_guid
        ))
    })();

    match res {
        Ok(msg) => {
            mbox(parent, "初始化完成", &msg, MB_OK | MB_ICONINFORMATION);
            true
        }
        Err(err) => {
            mbox(parent, "初始化失敗", &err, MB_OK | MB_ICONERROR);
            false
        }
    }
}

/// 無損 MBR ↔ GPT 轉換（自動執行安全預檢與 `%TEMP%` 回溯備份）。
pub fn run_convert_mbr_gpt_workflow(parent: HWND, disk: &DiskInfo, is_winpe: bool) -> bool {
    if !guard_system_disk(parent, disk, is_winpe, "MBR ↔ GPT 無損轉換") {
        return false;
    }

    let to_gpt = match disk.partition_table.style {
        PartitionStyle::Mbr => true,
        PartitionStyle::Gpt => false,
        PartitionStyle::Uninitialized => {
            mbox(
                parent,
                "無法轉換",
                "此磁碟尚未初始化，請先點擊「初始化 MBR/GPT」。",
                MB_OK | MB_ICONWARNING,
            );
            return false;
        }
    };

    let check_res = (|| {
        let ro = WindowsRawDisk::open_readonly(&disk.device_path).map_err(|e| e.to_string())?;
        if to_gpt {
            check_mbr_to_gpt(&ro).map_err(|e| e.to_string())
        } else {
            check_gpt_to_mbr(&ro).map_err(|e| e.to_string())
        }
    })();

    let report = match check_res {
        Ok(r) => r,
        Err(e) => {
            mbox(parent, "轉換預檢失敗", &e, MB_OK | MB_ICONERROR);
            return false;
        }
    };

    let dir_label = if to_gpt { "MBR → GPT" } else { "GPT → MBR" };
    if !report.eligible {
        let msg = format!(
            "磁碟 {} ({}) 目前無法執行「{}」無損轉換：\n\n• {}",
            disk.index,
            disk.model,
            dir_label,
            report.blocking_reasons.join("\n• ")
        );
        mbox(parent, "未通過轉換預檢", &msg, MB_OK | MB_ICONERROR);
        return false;
    }

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let backup_path =
        std::env::temp_dir().join(format!("SXPC-Rollback-Disk{}-{}.sxpcbak", disk.index, ts));

    let mut msg = format!(
        "已通過「{}」無損轉換預檢！\n\n\
         目標：磁碟 {} — {} ({})\n\
         將完整保留分割區：{} 個\n\
         自動回溯備份路徑：{}\n",
        dir_label,
        disk.index,
        disk.model,
        format_bytes_human(disk.size_bytes),
        report.partitions_to_preserve.len(),
        backup_path.display()
    );
    if !report.warnings.is_empty() {
        msg.push_str("\n【注意事項】\n");
        for w in &report.warnings {
            msg.push_str(&format!("• {}\n", w));
        }
    }
    msg.push_str("\n確定立即執行無損轉換嗎？");

    if mbox(parent, "確認無損轉換", &msg, MB_YESNO | MB_ICONWARNING) != IDYES {
        return false;
    }

    let conv_res = (|| -> Result<String, String> {
        let dev = WindowsRawDisk::open_readwrite_locked(&disk.device_path, Some(disk.index))
            .map_err(|e| e.to_string())?;
        let (updated, _) = if to_gpt {
            convert_mbr_to_gpt(&dev, Some(&backup_path)).map_err(|e| e.to_string())?
        } else {
            convert_gpt_to_mbr(&dev, Some(&backup_path)).map_err(|e| e.to_string())?
        };
        dev.refresh_partition_table();
        Ok(format!(
            "無損轉換 {} 完成！\n目前格式：{} | 保留分割區：{} 個\n簽章 / GUID：{}\n\n若需緊急還原原分割表，可用 CLI：\nsxpc-clone-cli restore-pt --target {} --backup \"{}\"",
            dir_label,
            updated.style.label_zh(),
            updated.partitions.len(),
            updated.disk_signature_or_guid,
            disk.device_path,
            backup_path.display()
        ))
    })();

    match conv_res {
        Ok(s) => {
            mbox(parent, "無損轉換完成", &s, MB_OK | MB_ICONINFORMATION);
            true
        }
        Err(e) => {
            mbox(parent, "無損轉換失敗", &e, MB_OK | MB_ICONERROR);
            false
        }
    }
}

// === 建立 4K 對齊分割區 / 格式化 模態視窗 ===
struct FormatDlgState {
    dpi: u32,
    fonts: FontSet,
    bg_brush: HBRUSH,
    cb_target: HWND,
    cb_fs: HWND,
    edit_label: HWND,
    choice: Option<(usize, WindowsFormatFs, String)>,
    done: bool,
}

thread_local! {
    static FMT_DLG_STATE: RefCell<Option<FormatDlgState>> = const { RefCell::new(None) };
    static FMT_DLG_REG: RefCell<bool> = const { RefCell::new(false) };
}

unsafe extern "system" fn fmt_dlg_proc(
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
            FMT_DLG_STATE.with(|c| {
                c.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|s| s.bg_brush as LRESULT))
                    .unwrap_or(0)
            })
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rc);
            fill_rect_color(hdc, &rc, C_BG_PANEL);
            FMT_DLG_STATE.with(|c| {
                if let Ok(g) = c.try_borrow() {
                    if let Some(s) = g.as_ref() {
                        let dpi = s.dpi;
                        let pad = scale_px(18, dpi);
                        draw_text_ex(
                            hdc,
                            "操作目標（建立 4K 新區 或 格式化既有分割區）：",
                            &RECT {
                                left: pad,
                                top: scale_px(14, dpi),
                                right: rc.right - pad,
                                bottom: scale_px(36, dpi),
                            },
                            s.fonts.body_bold,
                            C_ACCENT_CYAN,
                            ALIGN_LEFT,
                        );
                        draw_text_ex(
                            hdc,
                            "檔案系統格式：",
                            &RECT {
                                left: pad,
                                top: scale_px(76, dpi),
                                right: rc.right - pad,
                                bottom: scale_px(98, dpi),
                            },
                            s.fonts.body_bold,
                            C_ACCENT_GOLD,
                            ALIGN_LEFT,
                        );
                        draw_text_ex(
                            hdc,
                            "磁碟區標籤 (FAT32 最多 11 碼英數 / NTFS 支援中文)：",
                            &RECT {
                                left: pad,
                                top: scale_px(136, dpi),
                                right: rc.right - pad,
                                bottom: scale_px(158, dpi),
                            },
                            s.fonts.body,
                            C_TEXT_PRIMARY,
                            ALIGN_LEFT,
                        );
                        let _ = SelectObject;
                    }
                }
            });
            EndPaint(hwnd, &ps);
            0
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as isize;
            if id == ID_M2_BTN_OK {
                let mut picked = None;
                FMT_DLG_STATE.with(|c| {
                    if let Ok(g) = c.try_borrow() {
                        if let Some(s) = g.as_ref() {
                            let t_idx =
                                SendMessageW(s.cb_target, CB_GETCURSEL, 0, 0).max(0) as usize;
                            let f_idx = SendMessageW(s.cb_fs, CB_GETCURSEL, 0, 0);
                            let fs = match f_idx {
                                1 => WindowsFormatFs::ExFat,
                                2 => WindowsFormatFs::Fat32,
                                _ => WindowsFormatFs::Ntfs,
                            };
                            let mut buf = [0u16; 64];
                            GetWindowTextW(s.edit_label, buf.as_mut_ptr(), buf.len() as i32);
                            let label = from_utf16_trimmed(&buf);
                            picked = Some((t_idx, fs, label));
                        }
                    }
                });
                FMT_DLG_STATE.with(|c| {
                    if let Ok(mut g) = c.try_borrow_mut() {
                        if let Some(s) = g.as_mut() {
                            s.choice = picked;
                            s.done = true;
                        }
                    }
                });
                DestroyWindow(hwnd);
            } else if id == ID_M2_BTN_CANCEL {
                FMT_DLG_STATE.with(|c| {
                    if let Ok(mut g) = c.try_borrow_mut() {
                        if let Some(s) = g.as_mut() {
                            s.done = true;
                        }
                    }
                });
                DestroyWindow(hwnd);
            }
            0
        }
        WM_CLOSE => {
            FMT_DLG_STATE.with(|c| {
                if let Ok(mut g) = c.try_borrow_mut() {
                    if let Some(s) = g.as_mut() {
                        s.done = true;
                    }
                }
            });
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            FMT_DLG_STATE.with(|c| {
                if let Ok(mut g) = c.try_borrow_mut() {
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

/// 顯示「建立 4K 對齊分割區 / 格式化」對話框並執行實際磁碟操作。
pub fn run_create_or_format_workflow(
    parent: HWND,
    dpi: u32,
    disk: &DiskInfo,
    is_winpe: bool,
) -> bool {
    if !guard_system_disk(parent, disk, is_winpe, "建立分割區 / 格式化") {
        return false;
    }
    if matches!(disk.partition_table.style, PartitionStyle::Uninitialized) {
        mbox(
            parent,
            "請先初始化磁碟",
            "此磁碟目前為「未初始化 / RAW」，請先點擊「初始化 MBR/GPT」後再建立分割區與格式化。",
            MB_OK | MB_ICONWARNING,
        );
        return false;
    }

    let existing_parts: Vec<PartitionInfo> = disk
        .partition_table
        .partitions
        .iter()
        .filter(|p| !matches!(p.category, PartitionCategory::Extended) && p.size_bytes > 0)
        .cloned()
        .collect();
    let has_unalloc = !disk.partition_table.unallocated_regions.is_empty();
    let mut target_items: Vec<String> = Vec::new();
    if has_unalloc {
        let max_gap = disk
            .partition_table
            .unallocated_regions
            .iter()
            .map(|r| r.size_bytes)
            .max()
            .unwrap_or(0);
        target_items.push(format!(
            "[新建] 使用最大未配置空間 ({}) 建立 1MiB/4K 對齊分割區並格式化",
            format_bytes_human(max_gap)
        ));
    }
    for p in &existing_parts {
        target_items.push(format!(
            "[格式化] 分割區 #{} — {} ({})",
            p.index,
            p.name,
            format_bytes_human(p.size_bytes)
        ));
    }
    if target_items.is_empty() {
        mbox(
            parent,
            "無可用目標",
            "此磁碟既無未配置空間也無可格式化分割區。",
            MB_OK | MB_ICONWARNING,
        );
        return false;
    }

    let picked = unsafe {
        let hinst = GetModuleHandleW(null());
        let cls_name = to_utf16_null("SXPC_M2FormatDialog");
        let need_reg = FMT_DLG_REG.with(|r| !*r.borrow());
        if need_reg {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(fmt_dlg_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: null_mut(),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hbrBackground: CreateSolidBrush(C_BG_PANEL),
                lpszMenuName: null(),
                lpszClassName: cls_name.as_ptr(),
                hIconSm: null_mut(),
            };
            RegisterClassExW(&wc);
            FMT_DLG_REG.with(|r| *r.borrow_mut() = true);
        }

        let dlg_w = scale_px(500, dpi);
        let dlg_h = scale_px(290, dpi);
        let mut pr: RECT = std::mem::zeroed();
        GetWindowRect(parent, &mut pr);
        let x = pr.left + ((pr.right - pr.left) - dlg_w) / 2;
        let y = (pr.top + ((pr.bottom - pr.top) - dlg_h) / 2).max(20);
        let title = to_utf16_null(&format!("磁碟 {} — 4K 建區 / 格式化", disk.index));
        let hwnd = CreateWindowExW(
            0,
            cls_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN,
            x,
            y,
            dlg_w,
            dlg_h,
            parent,
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            return false;
        }

        let fonts = FontSet::new(dpi);
        let bg_brush = CreateSolidBrush(C_BG_PANEL);
        let pad = scale_px(18, dpi);
        let cw = dlg_w - pad * 2 - scale_px(16, dpi);

        let cb_target = CreateWindowExW(
            0,
            to_utf16_null("COMBOBOX").as_ptr(),
            to_utf16_null("").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
            pad,
            scale_px(38, dpi),
            cw,
            scale_px(200, dpi),
            hwnd,
            ID_M2_CB_TARGET as _,
            hinst,
            null(),
        );
        SendMessageW(cb_target, WM_SETFONT, fonts.body as WPARAM, 1);
        for item in &target_items {
            let w = to_utf16_null(item);
            SendMessageW(cb_target, CB_ADDSTRING, 0, w.as_ptr() as LPARAM);
        }
        SendMessageW(cb_target, CB_SETCURSEL, 0, 0);

        let cb_fs = CreateWindowExW(
            0,
            to_utf16_null("COMBOBOX").as_ptr(),
            to_utf16_null("").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
            pad,
            scale_px(100, dpi),
            cw,
            scale_px(160, dpi),
            hwnd,
            ID_M2_CB_FS as _,
            hinst,
            null(),
        );
        SendMessageW(cb_fs, WM_SETFONT, fonts.body as WPARAM, 1);
        for fs_label in [
            "NTFS (Windows 系統與大容量資料推薦)",
            "exFAT (跨 Windows/macOS 隨身碟推薦)",
            "FAT32 (自研引擎突破 32GB 上限，最高 2TB)",
        ] {
            let w = to_utf16_null(fs_label);
            SendMessageW(cb_fs, CB_ADDSTRING, 0, w.as_ptr() as LPARAM);
        }
        SendMessageW(cb_fs, CB_SETCURSEL, 0, 0);

        let edit_label = CreateWindowExW(
            0,
            to_utf16_null("EDIT").as_ptr(),
            to_utf16_null("SXPC_DATA").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL as u32,
            pad,
            scale_px(162, dpi),
            cw,
            scale_px(28, dpi),
            hwnd,
            ID_M2_EDIT_LABEL as _,
            hinst,
            null(),
        );
        SendMessageW(edit_label, WM_SETFONT, fonts.body as WPARAM, 1);

        let btn_ok = CreateWindowExW(
            0,
            to_utf16_null("BUTTON").as_ptr(),
            to_utf16_null("執行").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            pad + cw - scale_px(210, dpi),
            scale_px(208, dpi),
            scale_px(98, dpi),
            scale_px(30, dpi),
            hwnd,
            ID_M2_BTN_OK as _,
            hinst,
            null(),
        );
        SendMessageW(btn_ok, WM_SETFONT, fonts.body_bold as WPARAM, 1);

        let btn_cancel = CreateWindowExW(
            0,
            to_utf16_null("BUTTON").as_ptr(),
            to_utf16_null("取消").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32,
            pad + cw - scale_px(102, dpi),
            scale_px(208, dpi),
            scale_px(98, dpi),
            scale_px(30, dpi),
            hwnd,
            ID_M2_BTN_CANCEL as _,
            hinst,
            null(),
        );
        SendMessageW(btn_cancel, WM_SETFONT, fonts.body as WPARAM, 1);
        disable_visual_theme(btn_cancel);

        FMT_DLG_STATE.with(|c| {
            *c.borrow_mut() = Some(FormatDlgState {
                dpi,
                fonts,
                bg_brush,
                cb_target,
                cb_fs,
                edit_label,
                choice: None,
                done: false,
            });
        });

        EnableWindow(parent, 0);
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        SetFocus(edit_label);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            let done = FMT_DLG_STATE.with(|c| {
                c.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|s| s.done))
                    .unwrap_or(true)
            });
            if done {
                break;
            }
        }

        let res = FMT_DLG_STATE.with(|c| {
            let taken = c.borrow_mut().take();
            if let Some(s) = taken {
                windows_sys::Win32::Graphics::Gdi::DeleteObject(s.bg_brush);
                s.choice
            } else {
                None
            }
        });
        EnableWindow(parent, 1);
        SetFocus(parent);
        res
    };

    let Some((t_idx, fs, label)) = picked else {
        return false;
    };

    let creating_new = has_unalloc && t_idx == 0;
    let action_desc = if creating_new {
        format!("於未配置空間建立 4K 對齊分割區並格式化為 {}", fs.label_zh())
    } else {
        format!("快速格式化既有分割區為 {}", fs.label_zh())
    };
    if mbox(
        parent,
        "SXPC 三鈊電腦 — 危險操作確認",
        &format!(
            "確定對磁碟 {} ({}) 執行：\n「{}」\n卷標：{}\n\n※ 目標分割區內資料將被清除！",
            disk.index, disk.model, action_desc, label
        ),
        MB_YESNO | MB_ICONWARNING,
    ) != IDYES
    {
        return false;
    }

    let exec_res = (|| -> Result<String, String> {
        let (start_b, size_b) = if creating_new {
            let dev = WindowsRawDisk::open_readwrite_locked(&disk.device_path, Some(disk.index))
                .map_err(|e| e.to_string())?;
            let kind = match fs {
                WindowsFormatFs::Fat32 => NewPartitionKind::Fat32,
                WindowsFormatFs::Ntfs | WindowsFormatFs::ExFat => NewPartitionKind::NtfsOrExfat,
            };
            let part = create_aligned_partition(
                &dev,
                &NewPartitionSpec {
                    kind,
                    label: label.clone(),
                    start_bytes: None,
                    size_bytes: None,
                    bootable: false,
                },
            )
            .map_err(|e| e.to_string())?;
            dev.refresh_partition_table();
            (part.start_bytes, part.size_bytes)
        } else {
            let p_idx = if has_unalloc { t_idx - 1 } else { t_idx };
            let p = existing_parts
                .get(p_idx)
                .ok_or_else(|| "找不到選擇的分割區。".to_string())?;
            (p.start_bytes, p.size_bytes)
        };

        let cluster_sz = if matches!(fs, WindowsFormatFs::Fat32) {
            0 // 交由 FAT32 引擎依容量自動選擇 4K/8K/16K/32K
        } else {
            4096
        };
        format_partition_windows(disk.index, start_b, size_b, fs, &label, cluster_sz)
            .map_err(|e| e.to_string())
    })();

    match exec_res {
        Ok(msg) => {
            mbox(
                parent,
                "建區 / 格式化完成",
                &msg,
                MB_OK | MB_ICONINFORMATION,
            );
            true
        }
        Err(err) => {
            mbox(parent, "建區 / 格式化失敗", &err, MB_OK | MB_ICONERROR);
            false
        }
    }
}
