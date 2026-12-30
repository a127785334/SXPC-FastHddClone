//! 「關於 SXPC 三鈊電腦」自繪彈窗：內嵌官方名片 JPEG (`assets/sxpc_card.jpg`) 並以純 Rust 解碼 + GDI `StretchDIBits` 繪製。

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
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC,
    DeleteObject, EndPaint, SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchDIBits,
    UpdateWindow, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HALFTONE, PAINTSTRUCT,
    SRCCOPY,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, SetFocus, VK_ESCAPE, VK_RETURN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowRect, LoadCursorW, MoveWindow, RegisterClassExW, SendMessageW, ShowWindow,
    TranslateMessage, BS_DEFPUSHBUTTON, CS_HREDRAW, CS_VREDRAW, IDC_ARROW, MSG, SW_SHOW, WM_CLOSE,
    WM_COMMAND, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_PAINT, WM_SIZE, WNDCLASSEXW, WS_CAPTION,
    WS_CHILD, WS_CLIPCHILDREN, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

const SXPC_CARD_JPEG: &[u8] = include_bytes!("../../assets/sxpc_card.jpg");
const ID_ABOUT_CLOSE: isize = 3001;

struct AboutState {
    dpi: u32,
    fonts: FontSet,
    is_winpe: bool,
    isa_label: String,
    card_bgra: Option<(u32, u32, Vec<u8>)>,
    btn_close: HWND,
    done: bool,
}

thread_local! {
    static ABOUT_STATE: RefCell<Option<AboutState>> = const { RefCell::new(None) };
    static ABOUT_CLASS_REG: RefCell<bool> = const { RefCell::new(false) };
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
                    .and_then(|g| g.as_ref().map(|s| (s.btn_close, s.dpi)))
            });
            if let Some((btn, dpi)) = snap {
                if !btn.is_null() {
                    let mut rc: RECT = std::mem::zeroed();
                    GetClientRect(hwnd, &mut rc);
                    let bw = scale_px(120, dpi);
                    let bh = scale_px(32, dpi);
                    MoveWindow(
                        btn,
                        (rc.right - bw) / 2,
                        rc.bottom - bh - scale_px(14, dpi),
                        bw,
                        bh,
                        0,
                    );
                }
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
                if let Ok(guard) = c.try_borrow() {
                    if let Some(state) = guard.as_ref() {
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
                            SetStretchBltMode(mem_dc, HALFTONE as i32);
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

                        // 下方：版本、相容資訊與 GPLv3 授權聲明卡
                        let info_box = RECT {
                            left: pad,
                            top: card_frame.bottom + scale_px(14, dpi),
                            right: rc.right - pad,
                            bottom: rc.bottom - scale_px(58, dpi),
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
                        let lh = scale_px(22, dpi);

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
                        let lines = [
                            format!("執行環境：{}  |  CPU：{}", mode, state.isa_label),
                            format!("品牌來源完整性 (GPLv3 §7b)：{}", integrity),
                            format!("官方開源倉庫：{}", REPO_URL),
                            COPYRIGHT.to_string(),
                            "M1：1:1 極速對烤 / 壞軌補零 / MBR·GPT 4K 檢測".to_string(),
                            "M2：初始化 / 4K 建區 / FAT32(>32GB)·NTFS·exFAT / MBR↔GPT 無損轉換"
                                .to_string(),
                            "預告 M3：小烤大 (WinRE 後移) & 大烤小智慧縮容 · M4：VSS 熱克隆"
                                .to_string(),
                        ];
                        for (i, line) in lines.iter().enumerate() {
                            let col = if i < 2 {
                                C_TEXT_PRIMARY
                            } else if i == 2 {
                                C_ACCENT_CYAN
                            } else {
                                C_TEXT_SECONDARY
                            };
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
                                col,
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
            if id == ID_ABOUT_CLOSE {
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

/// 顯示內含官方名片圖檔的「關於 SXPC 三鈊電腦」自繪模態視窗。
/// 呼叫前不得持有 `APP_STATE` 借用。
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

        let dlg_w = scale_px(640, dpi);
        let dlg_h = scale_px(552, dpi);
        let mut pr: RECT = std::mem::zeroed();
        GetWindowRect(parent, &mut pr);
        let x = pr.left + ((pr.right - pr.left) - dlg_w) / 2;
        let y = (pr.top + ((pr.bottom - pr.top) - dlg_h) / 2).max(20);

        let title = to_utf16_null("關於 SXPC 三鈊電腦 — FastHddClone (Zh-Tw)");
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
            return;
        }

        let fonts = FontSet::new(dpi);
        let btn_cls = to_utf16_null("BUTTON");
        let btn_txt = to_utf16_null("確定 / 關閉");
        let btn_close = CreateWindowExW(
            0,
            btn_cls.as_ptr(),
            btn_txt.as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            0,
            0,
            120,
            32,
            hwnd,
            ID_ABOUT_CLOSE as _,
            hinst,
            null(),
        );
        const WM_SETFONT: u32 = 0x0030;
        SendMessageW(btn_close, WM_SETFONT, fonts.body_bold as WPARAM, 1);

        let card_bgra = decode_business_card_bgra().ok();
        ABOUT_STATE.with(|c| {
            *c.borrow_mut() = Some(AboutState {
                dpi,
                fonts,
                is_winpe,
                isa_label,
                card_bgra,
                btn_close,
                done: false,
            });
        });

        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let bw = scale_px(120, dpi);
        let bh = scale_px(32, dpi);
        MoveWindow(
            btn_close,
            (rc.right - bw) / 2,
            rc.bottom - bh - scale_px(14, dpi),
            bw,
            bh,
            1,
        );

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
