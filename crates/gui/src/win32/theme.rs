//! Win32/GDI 主題色票、DPI 相容縮放（支援舊版 Windows/WinPE）、繁中字型堆疊與繪圖小工具。

use fast_hdd_clone_core::text_zhtw::to_utf16_null;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{COLORREF, HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, FillRect, GetDC,
    GetDeviceCaps, LineTo, MoveToEx, ReleaseDC, RoundRect, SelectObject, SetBkMode, SetTextColor,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE,
    FW_BOLD, FW_NORMAL, FW_SEMIBOLD, HDC, HFONT, LOGPIXELSX, OUT_TT_PRECIS, PS_SOLID, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};

/// 轉換 RGB (0–255) 為 Windows GDI `COLORREF` (`0x00BBGGRR`)。
pub const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

// === SXPC 三鈊電腦 專屬深藍科技金屬主題色票 ===
pub const C_BG_WINDOW: COLORREF = rgb(15, 23, 42); // #0F172A
pub const C_BG_PANEL: COLORREF = rgb(21, 31, 53); // #151F35
pub const C_BG_CARD: COLORREF = rgb(26, 38, 63); // #1A263F
pub const C_BG_CARD_SELECTED: COLORREF = rgb(30, 48, 82);
pub const C_BORDER_SUBTLE: COLORREF = rgb(51, 65, 85); // #334155
pub const C_BORDER_ACTIVE: COLORREF = rgb(56, 189, 248); // #38BDF8
pub const C_ACCENT_CYAN: COLORREF = rgb(56, 189, 248); // #38BDF8
pub const C_ACCENT_CYAN_DIM: COLORREF = rgb(14, 116, 144);
pub const C_ACCENT_GOLD: COLORREF = rgb(245, 158, 11); // #F59E0B
pub const C_ACCENT_GOLD_DARK: COLORREF = rgb(180, 83, 9);
pub const C_GREEN_OK: COLORREF = rgb(34, 197, 94);
pub const C_GREEN_BG: COLORREF = rgb(20, 83, 45);
pub const C_RED_WARN: COLORREF = rgb(239, 68, 68);
pub const C_RED_BG: COLORREF = rgb(127, 29, 29);
pub const C_AMBER_WARN: COLORREF = rgb(251, 191, 36);
pub const C_PURPLE_RE: COLORREF = rgb(168, 85, 247);
pub const C_BLUE_DATA: COLORREF = rgb(59, 130, 246);
pub const C_BLUE_MSR: COLORREF = rgb(71, 85, 105);
pub const C_TEXT_PRIMARY: COLORREF = rgb(241, 245, 249);
pub const C_TEXT_SECONDARY: COLORREF = rgb(148, 163, 184);
pub const C_TEXT_DARK: COLORREF = rgb(15, 23, 42);
pub const C_UNALLOC_BG: COLORREF = rgb(19, 28, 46);
pub const C_UNALLOC_STRIPE: COLORREF = rgb(40, 53, 78);

/// 動態取得視窗 DPI（Win10 1607+ 優先使用 `GetDpiForWindow`，舊系統/精簡 WinPE 自動回退 `GetDeviceCaps`）。
pub fn get_window_dpi(hwnd: HWND) -> u32 {
    type GetDpiForWindowFn = unsafe extern "system" fn(HWND) -> u32;
    unsafe {
        let user32 = to_utf16_null("user32.dll");
        let hmod = GetModuleHandleW(user32.as_ptr());
        if !hmod.is_null() {
            let proc = GetProcAddress(hmod, b"GetDpiForWindow\0".as_ptr());
            if let Some(f) = proc {
                let func: GetDpiForWindowFn = std::mem::transmute(f);
                let dpi = func(hwnd);
                if dpi >= 72 {
                    return dpi;
                }
            }
        }
        let hdc = GetDC(hwnd);
        if !hdc.is_null() {
            let dpi = GetDeviceCaps(hdc, LOGPIXELSX as i32);
            ReleaseDC(hwnd, hdc);
            if dpi >= 72 {
                return dpi as u32;
            }
        }
    }
    96
}

/// 關閉單一控制項的 ComCtl v6 視覺主題，讓深色背景上的核取方塊能正確套用 `WM_CTLCOLORSTATIC` 淺色文字。
/// 若精簡 WinPE 未包含 `uxtheme.dll` 則安全略過。
pub fn disable_visual_theme(hwnd: HWND) {
    type SetWindowThemeFn = unsafe extern "system" fn(HWND, *const u16, *const u16) -> i32;
    if hwnd.is_null() {
        return;
    }
    unsafe {
        let dll = to_utf16_null("uxtheme.dll");
        let mut hmod = GetModuleHandleW(dll.as_ptr());
        if hmod.is_null() {
            hmod = LoadLibraryW(dll.as_ptr());
        }
        if !hmod.is_null() {
            if let Some(proc) = GetProcAddress(hmod, b"SetWindowTheme\0".as_ptr()) {
                let func: SetWindowThemeFn = std::mem::transmute(proc);
                let empty = to_utf16_null("");
                func(hwnd, empty.as_ptr(), empty.as_ptr());
            }
        }
    }
}

/// 依 DPI 縮放邏輯像素。
#[inline]
pub fn scale_px(px: i32, dpi: u32) -> i32 {
    ((px as i64 * dpi as i64 + 48) / 96) as i32
}

/// 建立符合繁體中文（含「鈊」U+920A）渲染需求的 ClearType GDI 字型。
pub fn create_zhtw_font(pixel_height: i32, weight: i32, prefer_ui: bool) -> HFONT {
    let face = if prefer_ui {
        "Microsoft JhengHei UI"
    } else {
        "Microsoft JhengHei"
    };
    let face_w = to_utf16_null(face);
    // DEFAULT_CHARSET 允許 GDI 自動回退字型（確保在精簡 WinPE 無微軟正黑體時仍能透過新細明體正常顯示「鈊」）
    unsafe {
        CreateFontW(
            -pixel_height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_TT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            face_w.as_ptr(),
        )
    }
}

/// 全域預建字型集合。
pub struct FontSet {
    pub title: HFONT,
    pub subtitle: HFONT,
    pub section: HFONT,
    pub body: HFONT,
    pub body_bold: HFONT,
    pub small: HFONT,
    pub small_bold: HFONT,
    pub badge: HFONT,
}

impl FontSet {
    pub fn new(dpi: u32) -> Self {
        Self {
            title: create_zhtw_font(scale_px(24, dpi), FW_BOLD as i32, true),
            subtitle: create_zhtw_font(scale_px(12, dpi), FW_NORMAL as i32, true),
            section: create_zhtw_font(scale_px(14, dpi), FW_SEMIBOLD as i32, true),
            body: create_zhtw_font(scale_px(13, dpi), FW_NORMAL as i32, true),
            body_bold: create_zhtw_font(scale_px(13, dpi), FW_BOLD as i32, true),
            small: create_zhtw_font(scale_px(11, dpi), FW_NORMAL as i32, true),
            small_bold: create_zhtw_font(scale_px(11, dpi), FW_BOLD as i32, true),
            badge: create_zhtw_font(scale_px(11, dpi), FW_SEMIBOLD as i32, false),
        }
    }
}

impl Drop for FontSet {
    fn drop(&mut self) {
        unsafe {
            for f in [
                self.title,
                self.subtitle,
                self.section,
                self.body,
                self.body_bold,
                self.small,
                self.small_bold,
                self.badge,
            ] {
                if !f.is_null() {
                    DeleteObject(f);
                }
            }
        }
    }
}

/// 填滿單色矩形。
pub fn fill_rect_color(hdc: HDC, rect: &RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(hdc, rect, brush);
        DeleteObject(brush);
    }
}

/// 繪製垂直或水平線性漸層（純 GDI 兼容所有 WinPE 顯卡驅動，不依賴 msimg32.dll）。
pub fn fill_gradient_h(hdc: HDC, rect: &RECT, left_rgb: (u8, u8, u8), right_rgb: (u8, u8, u8)) {
    let width = rect.right - rect.left;
    if width <= 0 {
        return;
    }
    let steps = width.min(128);
    for i in 0..steps {
        let x0 = rect.left + (i * width) / steps;
        let x1 = rect.left + ((i + 1) * width) / steps;
        let t = if steps > 1 {
            i as f32 / (steps - 1) as f32
        } else {
            0.0
        };
        let r = (left_rgb.0 as f32 + (right_rgb.0 as f32 - left_rgb.0 as f32) * t) as u8;
        let g = (left_rgb.1 as f32 + (right_rgb.1 as f32 - left_rgb.1 as f32) * t) as u8;
        let b = (left_rgb.2 as f32 + (right_rgb.2 as f32 - left_rgb.2 as f32) * t) as u8;
        let strip = RECT {
            left: x0,
            top: rect.top,
            right: x1,
            bottom: rect.bottom,
        };
        fill_rect_color(hdc, &strip, rgb(r, g, b));
    }
}

/// 繪製圓角矩形（填色 + 外框）。
pub fn draw_rounded_rect(
    hdc: HDC,
    rect: &RECT,
    radius: i32,
    fill: COLORREF,
    border: COLORREF,
    border_width: i32,
) {
    unsafe {
        let pen = CreatePen(PS_SOLID, border_width, border);
        let brush = CreateSolidBrush(fill);
        let old_pen = SelectObject(hdc, pen);
        let old_brush = SelectObject(hdc, brush);
        RoundRect(
            hdc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            radius,
            radius,
        );
        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_brush);
        DeleteObject(pen);
        DeleteObject(brush);
    }
}

/// 繪製單行線段。
pub fn draw_line(hdc: HDC, x1: i32, y1: i32, x2: i32, y2: i32, color: COLORREF, width: i32) {
    unsafe {
        let pen = CreatePen(PS_SOLID, width, color);
        let old = SelectObject(hdc, pen);
        MoveToEx(hdc, x1, y1, null_mut());
        LineTo(hdc, x2, y2);
        SelectObject(hdc, old);
        DeleteObject(pen);
    }
}

/// 以透明背景與單行省略方式繪製 UTF-16 繁體中文文字。
pub fn draw_text_ex(hdc: HDC, text: &str, rect: &RECT, font: HFONT, color: COLORREF, align: u32) {
    let mut r = *rect;
    let wide = to_utf16_null(text);
    unsafe {
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, color);
        let old = SelectObject(hdc, font);
        let flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS | align;
        DrawTextW(hdc, wide.as_ptr(), -1, &mut r, flags);
        SelectObject(hdc, old);
        let _ = null::<u8>();
    }
}

/// 繪製小膠囊徽章（Badge Pill），回傳徽章實際寬度。
pub fn draw_pill(
    hdc: HDC,
    x: i32,
    y_center: i32,
    height: i32,
    text: &str,
    font: HFONT,
    bg: COLORREF,
    border: COLORREF,
    fg: COLORREF,
    pad_x: i32,
) -> i32 {
    let est_w = fast_hdd_clone_core::text_zhtw::str_display_width(text) as i32
        * ((height * 4) / 11).max(6)
        + pad_x * 2;
    let r = RECT {
        left: x,
        top: y_center - height / 2,
        right: x + est_w,
        bottom: y_center + height / 2,
    };
    draw_rounded_rect(hdc, &r, height, bg, border, 1);
    draw_text_ex(hdc, text, &r, font, fg, DT_CENTER);
    est_w
}

pub const ALIGN_LEFT: u32 = DT_LEFT;
pub const ALIGN_CENTER: u32 = DT_CENTER;
pub const ALIGN_RIGHT: u32 = DT_RIGHT;
