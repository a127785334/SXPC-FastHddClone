//! 「關於 SXPC 三鈊電腦」自繪彈窗：
//! - 內嵌官方名片 JPEG (`assets/sxpc_card.jpg`)，純 Rust 解碼 + GDI `StretchDIBits` 繪製。
//! - 修正底部文字重疊問題（使用 `AdjustWindowRectEx` 精準計算客戶區高度）。
//! - GitHub 網址支援**滑鼠點擊直接用預設瀏覽器開啟**（動態載入 `shell32.dll!ShellExecuteW`）
//!   與一鍵 **`[複製網址]`** 寫入剪貼簿（`CF_UNICODETEXT`）。

use super::theme::{
    draw_line, draw_rounded_rect, draw_text_ex, fill_rect_color, rgb, scale_px, FontSet,
    ALIGN_LEFT, C_ACCENT_CYAN, C_ACCENT_GOLD, C_BG_CARD, C_BG_WINDOW, C_BORDER_SUBTLE,
    C_TEXT_PRIMARY, C_TEXT_SECONDARY,
};
use fast_hdd_clone_core::text_zhtw::to_utf16_null;
use fast_hdd_clone_core::{
    verify_brand_integrity, version_badge, APP_FULL_TITLE, COPYRIGHT, REPO_URL,
};
use std::cell::RefCell;
use std::io::Cursor;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateSolidBrush,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, InvalidateRect, SelectObject, SetBkMode,
    SetBrushOrgEx, SetStretchBltMode, SetTextColor, StretchDIBits, UpdateWindow, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    FF_DONTCARE, FW_NORMAL, HALFTONE, HFONT, OUT_TT_PRECIS, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, SetFocus, VK_ESCAPE, VK_RETURN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetMessageW, GetWindowRect, LoadCursorW, MoveWindow, RegisterClassExW,
    SendMessageW, SetCursor, SetWindowTextW, ShowWindow, TranslateMessage, BS_DEFPUSHBUTTON,
    BS_PUSHBUTTON, CS_HREDRAW, CS_VREDRAW, IDC_ARROW, IDC_HAND, MSG, SW_SHOW, WM_CLOSE, WM_COMMAND,
    WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR,
    WM_SIZE, WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_POPUP, WS_SYSMENU, WS_TABSTOP,
    WS_VISIBLE,
};

const SXPC_CARD_JPEG: &[u8] = include_bytes!("../../assets/sxpc_card.jpg");
const ID_ABOUT_CLOSE: isize = 3001;
const ID_ABOUT_COPY_URL: isize = 3002;
const CF_UNICODETEXT: u32 = 13;
const WM_SETFONT: u32 = 0x0030;

struct AboutState {
    dpi: u32,
    fonts: FontSet,
    link_font: HFONT,
    is_winpe: bool,
    isa_label: String,
    card_bgra: Option<(u32, u32, Vec<u8>)>,
    btn_close: HWND,
    btn_copy: HWND,
    url_rect: RECT,
    url_hovered: bool,
    done: bool,
}

impl Drop for AboutState {
    fn drop(&mut self) {
        if !self.link_font.is_null() {
            unsafe {
                DeleteObject(self.link_font);
            }
        }
    }
}

thread_local! {
    static ABOUT_STATE: RefCell<Option<AboutState>> = const { RefCell::new(None) };
    static ABOUT_CLASS_REG: RefCell<bool> = const { RefCell::new(false) };
}

fn create_link_font(dpi: u32) -> HFONT {
    let face = to_utf16_null("Microsoft JhengHei UI");
    unsafe {
        CreateFontW(
            -scale_px(12, dpi),
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            1, // bUnderline = TRUE
            0,
            DEFAULT_CHARSET as u32,
            OUT_TT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            face.as_ptr(),
        )
    }
}

/// 動態載入 `shell32.dll!ShellExecuteW` 開啟預設瀏覽器（避免精簡 WinPE 靜態依賴失敗）。
fn open_url_in_browser(hwnd: HWND, url: &str) {
    type ShellExecuteWFn = unsafe extern "system" fn(
        HWND,
        *const u16,
        *const u16,
        *const u16,
        *const u16,
        i32,
    ) -> isize;
    unsafe {
        let dll = to_utf16_null("shell32.dll");
        let mut hmod = GetModuleHandleW(dll.as_ptr());
        if hmod.is_null() {
            hmod = LoadLibraryW(dll.as_ptr());
        }
        if hmod.is_null() {
            return;
        }
        let Some(proc) = GetProcAddress(hmod, c"ShellExecuteW".as_ptr() as *const u8) else {
            return;
        };
        let func: ShellExecuteWFn = std::mem::transmute(proc);
        let op = to_utf16_null("open");
        let url_w = to_utf16_null(url);
        func(hwnd, op.as_ptr(), url_w.as_ptr(), null(), null(), SW_SHOW);
    }
}

/// 將 UTF-8 文字以 `CF_UNICODETEXT` 寫入 Windows 剪貼簿。
fn copy_text_to_clipboard(hwnd: HWND, text: &str) -> bool {
    let wide = to_utf16_null(text);
    let byte_len = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return false;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if hmem.is_null() {
            CloseClipboard();
            return false;
        }
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        GlobalUnlock(hmem);
        let ok = !SetClipboardData(CF_UNICODETEXT, hmem as HANDLE).is_null();
        CloseClipboard();
        ok
    }
}

fn pt_in_rect(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

/// 將內嵌官方名片 JPEG 解碼為 Windows GDI 所需的 bottom-up 32-bit BGRA DIB 像素陣列。
pub fn decode_business_card_bgra() -> Result<(u32, u32, Vec<u8>), String> {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(SXPC_CARD_JPEG));
    let pixels = decoder
        .decode()
        .map_err(|e| format!("解碼官方名片 JPEG 失敗：{}", e))?;
    let info = decoder
        .info()
        .ok_or_else(|| "無法取得名片影像尺寸".to_string())?;
    let w = info.width as usize;
    let h = info.height as usize;

    let mut bgra = vec![0u8; w * h * 4];
    match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => {
            for y in 0..h {
                let src_y = h - 1 - y; // bottom-up DIB
                for x in 0..w {
                    let s = (src_y * w + x) * 3;
                    let d = (y * w + x) * 4;
                    bgra[d] = pixels[s + 2];
                    bgra[d + 1] = pixels[s + 1];
                    bgra[d + 2] = pixels[s];
                    bgra[d + 3] = 255;
                }
            }
        }
        jpeg_decoder::PixelFormat::L8 => {
            for y in 0..h {
                let src_y = h - 1 - y;
                for x in 0..w {
                    let v = pixels[src_y * w + x];
                    let d = (y * w + x) * 4;
                    bgra[d] = v;
                    bgra[d + 1] = v;
                    bgra[d + 2] = v;
                    bgra[d + 3] = 255;
                }
            }
        }
        other => {
            return Err(format!("不支援的名片像素格式：{:?}", other));
        }
    }

    Ok((w as u32, h as u32, bgra))
}

unsafe extern "system" fn about_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_SIZE => {
            let snap = ABOUT_STATE.with(|c| {
                c.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|s| (s.btn_copy, s.btn_close, s.dpi)))
            });
            if let Some((btn_copy, btn_close, dpi)) = snap {
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let bh = scale_px(32, dpi);
                let by = rc.bottom - bh - scale_px(14, dpi);
                let copy_w = scale_px(116, dpi);
                let close_w = scale_px(124, dpi);
                let gap = scale_px(14, dpi);
                let start_x = (rc.right - (copy_w + gap + close_w)) / 2;
                if !btn_copy.is_null() {
                    MoveWindow(btn_copy, start_x, by, copy_w, bh, 0);
                }
                if !btn_close.is_null() {
                    MoveWindow(btn_close, start_x + copy_w + gap, by, close_w, bh, 0);
                }
            }
            0
        }
        WM_MOUSEMOVE => {
            let px = (lparam & 0xFFFF) as i16 as i32;
            let py = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let changed_rect = ABOUT_STATE.with(|c| {
                let Ok(mut g) = c.try_borrow_mut() else {
                    return None;
                };
                let s = g.as_mut()?;
                let over = pt_in_rect(&s.url_rect, px, py);
                if over != s.url_hovered {
                    s.url_hovered = over;
                    return Some(s.url_rect);
                }
                None
            });
            if let Some(r) = changed_rect {
                InvalidateRect(hwnd, &r, 0);
            }
            0
        }
        WM_SETCURSOR => {
            let hovered = ABOUT_STATE.with(|c| {
                c.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|s| s.url_hovered))
                    .unwrap_or(false)
            });
            if hovered {
                SetCursor(LoadCursorW(null_mut(), IDC_HAND));
                return 1;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let px = (lparam & 0xFFFF) as i16 as i32;
            let py = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let hit = ABOUT_STATE.with(|c| {
                c.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|s| pt_in_rect(&s.url_rect, px, py)))
                    .unwrap_or(false)
            });
            if hit {
                open_url_in_browser(hwnd, REPO_URL);
            }
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rc);
            let cw = (rc.right - rc.left).max(1);
            let ch = (rc.bottom - rc.top).max(1);

            let mem_dc = CreateCompatibleDC(hdc);
            let mem_bmp = CreateCompatibleBitmap(hdc, cw, ch);
            let old_bmp = SelectObject(mem_dc, mem_bmp);

            fill_rect_color(mem_dc, &rc, C_BG_WINDOW);

            ABOUT_STATE.with(|c| {
                if let Ok(mut guard) = c.try_borrow_mut() {
                    if let Some(state) = guard.as_mut() {
                        let dpi = state.dpi;
                        let pad = scale_px(18, dpi);

                        // 上方：SXPC 三鈊電腦 官方名片完整高畫質呈現
                        let card_frame = RECT {
                            left: pad,
                            top: pad,
                            right: rc.right - pad,
                            bottom: pad + scale_px(268, dpi),
                        };
                        draw_rounded_rect(
                            mem_dc,
                            &card_frame,
                            scale_px(8, dpi),
                            rgb(255, 255, 255),
                            C_ACCENT_CYAN,
                            scale_px(2, dpi).max(1),
                        );

                        if let Some((iw, ih, ref bgra)) = state.card_bgra {
                            let inner_w =
                                (card_frame.right - card_frame.left - scale_px(8, dpi)).max(1);
                            let inner_h =
                                (card_frame.bottom - card_frame.top - scale_px(8, dpi)).max(1);
                            let scale =
                                (inner_w as f64 / iw as f64).min(inner_h as f64 / ih as f64);
                            let dst_w = (iw as f64 * scale) as i32;
                            let dst_h = (ih as f64 * scale) as i32;
                            let dst_x =
                                card_frame.left + (card_frame.right - card_frame.left - dst_w) / 2;
                            let dst_y =
                                card_frame.top + (card_frame.bottom - card_frame.top - dst_h) / 2;

                            let bmi = BITMAPINFO {
                                bmiHeader: BITMAPINFOHEADER {
                                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                                    biWidth: iw as i32,
                                    biHeight: ih as i32,
                                    biPlanes: 1,
                                    biBitCount: 32,
                                    biCompression: BI_RGB,
                                    biSizeImage: bgra.len() as u32,
                                    biXPelsPerMeter: 0,
                                    biYPelsPerMeter: 0,
                                    biClrUsed: 0,
                                    biClrImportant: 0,
                                },
                                bmiColors: [std::mem::zeroed()],
                            };
                            SetStretchBltMode(mem_dc, HALFTONE);
                            SetBrushOrgEx(mem_dc, 0, 0, null_mut());
                            StretchDIBits(
                                mem_dc,
                                dst_x,
                                dst_y,
                                dst_w,
                                dst_h,
                                0,
                                0,
                                iw as i32,
                                ih as i32,
                                bgra.as_ptr() as *const _,
                                &bmi,
                                DIB_RGB_COLORS,
                                SRCCOPY,
                            );
                        }

                        // 下方：版本、可點擊超連結、相容資訊與 GPLv3 授權聲明卡（寬鬆不重疊）
                        let info_box = RECT {
                            left: pad,
                            top: card_frame.bottom + scale_px(14, dpi),
                            right: rc.right - pad,
                            bottom: rc.bottom - scale_px(60, dpi),
                        };
                        draw_rounded_rect(
                            mem_dc,
                            &info_box,
                            scale_px(8, dpi),
                            C_BG_CARD,
                            C_BORDER_SUBTLE,
                            1,
                        );

                        let lx = info_box.left + scale_px(16, dpi);
                        let rx = info_box.right - scale_px(16, dpi);
                        let mut y = info_box.top + scale_px(12, dpi);
                        let lh = scale_px(24, dpi);

                        let title_line = format!("{}  {}", APP_FULL_TITLE, version_badge());
                        draw_text_ex(
                            mem_dc,
                            &title_line,
                            &RECT {
                                left: lx,
                                top: y,
                                right: rx,
                                bottom: y + scale_px(24, dpi),
                            },
                            state.fonts.section,
                            C_ACCENT_GOLD,
                            ALIGN_LEFT,
                        );
                        y += scale_px(28, dpi);
                        draw_line(mem_dc, lx, y, rx, y, C_BORDER_SUBTLE, 1);
                        y += scale_px(8, dpi);

                        let mode = if state.is_winpe {
                            "WinPE 開機救援模式"
                        } else {
                            "Windows 桌面模式"
                        };
                        let integrity = if verify_brand_integrity() {
                            "通過 ✓"
                        } else {
                            "警告：來源識別已遭修改"
                        };
                        draw_text_ex(
                            mem_dc,
                            &format!("執行環境：{}  |  CPU：{}", mode, state.isa_label),
                            &RECT {
                                left: lx,
                                top: y,
                                right: rx,
                                bottom: y + lh,
                            },
                            state.fonts.small,
                            C_TEXT_PRIMARY,
                            ALIGN_LEFT,
                        );
                        y += lh;

                        draw_text_ex(
                            mem_dc,
                            &format!("品牌來源完整性 (GPLv3 §7b)：{}", integrity),
                            &RECT {
                                left: lx,
                                top: y,
                                right: rx,
                                bottom: y + lh,
                            },
                            state.fonts.small,
                            C_TEXT_PRIMARY,
                            ALIGN_LEFT,
                        );
                        y += lh;

                        // 官方開源倉庫（前綴 + 可點擊底線超連結）
                        let prefix_w = to_utf16_null("官方開源倉庫：");
                        let mut calc_p = RECT {
                            left: lx,
                            top: y,
                            right: rx,
                            bottom: y + lh,
                        };
                        SetBkMode(mem_dc, TRANSPARENT as i32);
                        let old_f = SelectObject(mem_dc, state.fonts.small);
                        DrawTextW(
                            mem_dc,
                            prefix_w.as_ptr(),
                            -1,
                            &mut calc_p,
                            DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_CALCRECT,
                        );
                        SelectObject(mem_dc, old_f);
                        draw_text_ex(
                            mem_dc,
                            "官方開源倉庫：",
                            &RECT {
                                left: lx,
                                top: y,
                                right: calc_p.right + 4,
                                bottom: y + lh,
                            },
                            state.fonts.small,
                            C_TEXT_SECONDARY,
                            ALIGN_LEFT,
                        );

                        let url_x = calc_p.right + scale_px(2, dpi);
                        let url_w = to_utf16_null(REPO_URL);
                        let mut calc_u = RECT {
                            left: url_x,
                            top: y,
                            right: rx,
                            bottom: y + lh,
                        };
                        let old_lf = SelectObject(mem_dc, state.link_font);
                        DrawTextW(
                            mem_dc,
                            url_w.as_ptr(),
                            -1,
                            &mut calc_u,
                            DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_CALCRECT,
                        );
                        let link_color = if state.url_hovered {
                            rgb(125, 211, 252) // 懸停亮青藍
                        } else {
                            C_ACCENT_CYAN
                        };
                        let url_box = RECT {
                            left: url_x,
                            top: y,
                            right: calc_u.right.min(rx),
                            bottom: y + lh,
                        };
                        SetTextColor(mem_dc, link_color);
                        let mut draw_url_r = url_box;
                        DrawTextW(
                            mem_dc,
                            url_w.as_ptr(),
                            -1,
                            &mut draw_url_r,
                            DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_LEFT,
                        );
                        SelectObject(mem_dc, old_lf);
                        state.url_rect = url_box;
                        y += lh;

                        let lines = [
                            COPYRIGHT,
                            "M1：1:1 極速對烤 / 壞軌補零 / MBR·GPT 4K 檢測",
                            "M2：初始化 / 4K 建區 / FAT32(>32GB)·NTFS·exFAT / MBR↔GPT 無損轉換",
                            "M3：智慧小烤大 (WinRE 後移擴容) / 大烤小縮容 / Disk GUID 防衝突 & 引導修復",
                            "M4/M5：Windows VSS 不重開機熱克隆 / 斷電日誌無損 4K 平移 / WinPE 打包",
                        ];
                        for line in lines {
                            draw_text_ex(
                                mem_dc,
                                line,
                                &RECT {
                                    left: lx,
                                    top: y,
                                    right: rx,
                                    bottom: y + lh,
                                },
                                state.fonts.small,
                                C_TEXT_SECONDARY,
                                ALIGN_LEFT,
                            );
                            y += lh;
                        }
                    }
                }
            });

            BitBlt(hdc, 0, 0, cw, ch, mem_dc, 0, 0, SRCCOPY);
            SelectObject(mem_dc, old_bmp);
            DeleteObject(mem_bmp);
            DeleteDC(mem_dc);
            EndPaint(hwnd, &ps);
            0
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as isize;
            if id == ID_ABOUT_COPY_URL {
                let ok = copy_text_to_clipboard(hwnd, REPO_URL);
                let btn_opt = ABOUT_STATE.with(|c| {
                    c.try_borrow()
                        .ok()
                        .and_then(|g| g.as_ref().map(|s| s.btn_copy))
                });
                if let Some(btn) = btn_opt {
                    let msg = to_utf16_null(if ok { "已複製 ✓" } else { "複製失敗" });
                    SetWindowTextW(btn, msg.as_ptr());
                }
            } else if id == ID_ABOUT_CLOSE {
                ABOUT_STATE.with(|c| {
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
        WM_KEYDOWN => {
            if wparam == VK_ESCAPE as usize || wparam == VK_RETURN as usize {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            ABOUT_STATE.with(|c| {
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

/// 顯示內含官方名片圖檔、可點擊 GitHub 超連結與複製網址按鈕的「關於 SXPC 三鈊電腦」模態視窗。
pub fn show_about_dialog_window(parent: HWND, dpi: u32, is_winpe: bool, isa_label: String) {
    unsafe {
        let hinst = GetModuleHandleW(null());
        let cls_name = to_utf16_null("SXPC_AboutCardDialog");
        let need_reg = ABOUT_CLASS_REG.with(|r| !*r.borrow());
        if need_reg {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(about_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: null_mut(),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hbrBackground: CreateSolidBrush(C_BG_WINDOW),
                lpszMenuName: null(),
                lpszClassName: cls_name.as_ptr(),
                hIconSm: null_mut(),
            };
            RegisterClassExW(&wc);
            ABOUT_CLASS_REG.with(|r| *r.borrow_mut() = true);
        }

        // 精準計算客戶區 648x606 (96 DPI)，徹底避免文字與按鈕重疊
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
        let mut adj = RECT {
            left: 0,
            top: 0,
            right: scale_px(648, dpi),
            bottom: scale_px(606, dpi),
        };
        AdjustWindowRectEx(&mut adj, style, 0, 0);
        let dlg_w = adj.right - adj.left;
        let dlg_h = adj.bottom - adj.top;

        let mut pr: RECT = std::mem::zeroed();
        GetWindowRect(parent, &mut pr);
        let x = pr.left + ((pr.right - pr.left) - dlg_w) / 2;
        let y = (pr.top + ((pr.bottom - pr.top) - dlg_h) / 2).max(20);

        let title = to_utf16_null("關於 SXPC 三鈊電腦 — FastHddClone (Zh-Tw)");
        let hwnd = CreateWindowExW(
            0,
            cls_name.as_ptr(),
            title.as_ptr(),
            style,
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
            return;
        }

        let fonts = FontSet::new(dpi);
        let link_font = create_link_font(dpi);
        let btn_cls = to_utf16_null("BUTTON");

        let btn_copy = CreateWindowExW(
            0,
            btn_cls.as_ptr(),
            to_utf16_null("複製網址").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32,
            0,
            0,
            116,
            32,
            hwnd,
            ID_ABOUT_COPY_URL as _,
            hinst,
            null(),
        );
        SendMessageW(btn_copy, WM_SETFONT, fonts.body as WPARAM, 1);

        let btn_close = CreateWindowExW(
            0,
            btn_cls.as_ptr(),
            to_utf16_null("確定 / 關閉").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            0,
            0,
            124,
            32,
            hwnd,
            ID_ABOUT_CLOSE as _,
            hinst,
            null(),
        );
        SendMessageW(btn_close, WM_SETFONT, fonts.body_bold as WPARAM, 1);

        let card_bgra = decode_business_card_bgra().ok();
        ABOUT_STATE.with(|c| {
            *c.borrow_mut() = Some(AboutState {
                dpi,
                fonts,
                link_font,
                is_winpe,
                isa_label,
                card_bgra,
                btn_close,
                btn_copy,
                url_rect: RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                },
                url_hovered: false,
                done: false,
            });
        });

        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let bh = scale_px(32, dpi);
        let by = rc.bottom - bh - scale_px(14, dpi);
        let copy_w = scale_px(116, dpi);
        let close_w = scale_px(124, dpi);
        let gap = scale_px(14, dpi);
        let start_x = (rc.right - (copy_w + gap + close_w)) / 2;
        MoveWindow(btn_copy, start_x, by, copy_w, bh, 0);
        MoveWindow(btn_close, start_x + copy_w + gap, by, close_w, bh, 0);

        EnableWindow(parent, 0);
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        SetFocus(btn_close);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            let is_done = ABOUT_STATE.with(|c| {
                c.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|s| s.done))
                    .unwrap_or(true)
            });
            if is_done {
                break;
            }
        }

        ABOUT_STATE.with(|c| {
            let _ = c.borrow_mut().take();
        });
        EnableWindow(parent, 1);
        SetFocus(parent);
    }
}
