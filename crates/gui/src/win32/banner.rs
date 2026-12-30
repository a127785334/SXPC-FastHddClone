//! 頂部自繪品牌橫幅（硬碟雙盤對烤視覺插畫 + SXPC 三鈊電腦主軸識別 + 即時環境狀態徽章）。

use super::qr_sxpc::draw_sxpc_qr_card;
use super::theme::{
    draw_line, draw_rounded_rect, draw_text_ex, fill_gradient_h, fill_rect_color, rgb, scale_px,
    FontSet, ALIGN_CENTER, ALIGN_LEFT, C_ACCENT_CYAN, C_ACCENT_CYAN_DIM, C_ACCENT_GOLD,
    C_ACCENT_GOLD_DARK, C_BG_CARD, C_BORDER_SUBTLE, C_GREEN_BG, C_GREEN_OK, C_TEXT_DARK,
    C_TEXT_PRIMARY, C_TEXT_SECONDARY,
};
use fast_hdd_clone_core::simd::CpuIsaInfo;
use fast_hdd_clone_core::{version_badge, APP_NAME, COMPANY_CODE, COMPANY_ZH, TAGLINE};
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::{
    CreatePen, CreateSolidBrush, DeleteObject, Ellipse, Polygon, SelectObject, HDC, PS_SOLID,
};

/// 繪製 106px (DPI 縮放) 頂部硬碟主題品牌橫幅（含 `LINE @sxpc` 二維碼與即時環境狀態徽章）。
pub fn draw_hero_banner(
    hdc: HDC,
    width: i32,
    height: i32,
    dpi: u32,
    fonts: &FontSet,
    is_winpe: bool,
    cpu_isa: &CpuIsaInfo,
) {
    let bg_rect = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    fill_gradient_h(hdc, &bg_rect, (11, 19, 36), (23, 37, 64));

    // 右側裝飾性磁軌微弧線
    let deco_x = width - scale_px(210, dpi);
    let deco_y = height / 2;
    draw_concentric_arc_deco(hdc, deco_x, deco_y, dpi);

    // 底部青藍 + 金色雙強調飾條
    let bar_h = scale_px(3, dpi).max(2);
    let gold_w = scale_px(180, dpi).min(width / 3);
    fill_rect_color(
        hdc,
        &RECT {
            left: 0,
            top: height - bar_h,
            right: gold_w,
            bottom: height,
        },
        C_ACCENT_GOLD,
    );
    fill_rect_color(
        hdc,
        &RECT {
            left: gold_w,
            top: height - bar_h,
            right: width,
            bottom: height,
        },
        C_ACCENT_CYAN,
    );

    // === 左側：程式化自繪雙硬碟對烤向量插畫 ===
    let art_x = scale_px(16, dpi);
    let art_y = scale_px(16, dpi);
    let drv_w = scale_px(50, dpi);
    let drv_h = height - scale_px(32, dpi);
    draw_drive_icon(hdc, art_x, art_y, drv_w, drv_h, dpi, false);

    // 雙硬碟之間的青藍資料串流箭頭 (>>>)
    let arrow_x = art_x + drv_w + scale_px(7, dpi);
    let arrow_mid_y = height / 2;
    for i in 0..3 {
        let cx = arrow_x + i * scale_px(8, dpi);
        let s = scale_px(5, dpi);
        let col = if i == 2 { C_ACCENT_GOLD } else { C_ACCENT_CYAN };
        draw_line(
            hdc,
            cx,
            arrow_mid_y - s,
            cx + s,
            arrow_mid_y,
            col,
            scale_px(2, dpi).max(1),
        );
        draw_line(
            hdc,
            cx + s,
            arrow_mid_y,
            cx,
            arrow_mid_y + s,
            col,
            scale_px(2, dpi).max(1),
        );
    }

    let dst_x = arrow_x + scale_px(27, dpi);
    draw_drive_icon(hdc, dst_x, art_y, drv_w, drv_h, dpi, true);

    // === 右側：執行環境與相容性即時狀態徽章（先計算左緣以精準保留 QR 卡空間） ===
    let right_pad = scale_px(16, dpi);
    let badge_h = scale_px(23, dpi);
    let mode_text = if is_winpe {
        "WinPE 開機救援模式"
    } else {
        "Windows 桌面模式"
    };
    let mode_bg = if is_winpe {
        rgb(120, 53, 15)
    } else {
        C_GREEN_BG
    };
    let mode_border = if is_winpe { C_ACCENT_GOLD } else { C_GREEN_OK };

    let isa_text = if cpu_isa.has_avx2 {
        "CPU: AVX2 加速"
    } else {
        "CPU: SSE2 老機相容"
    };

    let row1_y = height / 2 - scale_px(16, dpi);
    let w_mode = scale_px(142, dpi);
    let mode_rect = RECT {
        left: width - right_pad - w_mode,
        top: row1_y - badge_h / 2,
        right: width - right_pad,
        bottom: row1_y + badge_h / 2,
    };
    draw_rounded_rect(hdc, &mode_rect, badge_h, mode_bg, mode_border, 1);
    draw_text_ex(
        hdc,
        mode_text,
        &mode_rect,
        fonts.small_bold,
        C_TEXT_PRIMARY,
        ALIGN_CENTER,
    );

    let row2_y = height / 2 + scale_px(16, dpi);
    let ver = version_badge();
    let ver_rect = RECT {
        left: width - right_pad - scale_px(76, dpi),
        top: row2_y - badge_h / 2,
        right: width - right_pad,
        bottom: row2_y + badge_h / 2,
    };
    draw_rounded_rect(hdc, &ver_rect, badge_h, C_BG_CARD, C_BORDER_SUBTLE, 1);
    draw_text_ex(
        hdc,
        &ver,
        &ver_rect,
        fonts.small_bold,
        C_ACCENT_CYAN,
        ALIGN_CENTER,
    );

    let isa_w = scale_px(128, dpi);
    let isa_rect = RECT {
        left: ver_rect.left - scale_px(8, dpi) - isa_w,
        top: row2_y - badge_h / 2,
        right: ver_rect.left - scale_px(8, dpi),
        bottom: row2_y + badge_h / 2,
    };
    draw_rounded_rect(hdc, &isa_rect, badge_h, C_BG_CARD, C_ACCENT_CYAN_DIM, 1);
    draw_text_ex(
        hdc,
        isa_text,
        &isa_rect,
        fonts.small,
        C_TEXT_PRIMARY,
        ALIGN_CENTER,
    );

    // === 中右紅框區：SXPC 官方 LINE @sxpc 二維條碼卡片 ===
    let badge_left_edge = isa_rect.left.min(mode_rect.left);
    let qr_card_h = (height - scale_px(14, dpi)).max(scale_px(70, dpi));
    let qr_card_w = scale_px(88, dpi);
    let qr_right = badge_left_edge - scale_px(18, dpi);
    let qr_left = qr_right - qr_card_w;
    let show_qr = qr_left > dst_x + drv_w + scale_px(280, dpi);
    if show_qr {
        let qr_rect = RECT {
            left: qr_left,
            top: (height - bar_h - qr_card_h) / 2,
            right: qr_right,
            bottom: (height - bar_h - qr_card_h) / 2 + qr_card_h,
        };
        draw_sxpc_qr_card(hdc, &qr_rect, dpi, fonts);
    }

    // === 中央：SXPC 三鈊電腦 品牌主軸 ===
    let text_x = dst_x + drv_w + scale_px(20, dpi);
    let text_right = if show_qr {
        qr_left - scale_px(16, dpi)
    } else {
        badge_left_edge - scale_px(14, dpi)
    };
    let pill_w = scale_px(62, dpi);
    let pill_h = scale_px(26, dpi);
    let pill_y = height / 2 - scale_px(26, dpi);
    let pill_rect = RECT {
        left: text_x,
        top: pill_y,
        right: text_x + pill_w,
        bottom: pill_y + pill_h,
    };
    draw_rounded_rect(
        hdc,
        &pill_rect,
        scale_px(8, dpi),
        C_ACCENT_GOLD,
        C_ACCENT_GOLD_DARK,
        1,
    );
    draw_text_ex(
        hdc,
        COMPANY_CODE,
        &pill_rect,
        fonts.body_bold,
        C_TEXT_DARK,
        ALIGN_CENTER,
    );

    let brand_zh_rect = RECT {
        left: pill_rect.right + scale_px(10, dpi),
        top: pill_y - scale_px(5, dpi),
        right: text_right,
        bottom: pill_y + pill_h + scale_px(5, dpi),
    };
    let title_text = format!("{}  {}", COMPANY_ZH, APP_NAME);
    draw_text_ex(
        hdc,
        &title_text,
        &brand_zh_rect,
        fonts.title,
        C_TEXT_PRIMARY,
        ALIGN_LEFT,
    );

    let sub_rect = RECT {
        left: text_x,
        top: pill_y + pill_h + scale_px(8, dpi),
        right: text_right,
        bottom: height - scale_px(12, dpi),
    };
    draw_text_ex(
        hdc,
        TAGLINE,
        &sub_rect,
        fonts.subtitle,
        C_TEXT_SECONDARY,
        ALIGN_LEFT,
    );
}

/// 繪製單顆硬碟向量外殼、磁碟盤、主軸軸承、讀寫臂與四角螺絲。
fn draw_drive_icon(hdc: HDC, x: i32, y: i32, w: i32, h: i32, dpi: u32, is_target: bool) {
    let body = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    let border = if is_target {
        C_ACCENT_GOLD
    } else {
        C_ACCENT_CYAN
    };
    draw_rounded_rect(
        hdc,
        &body,
        scale_px(8, dpi),
        rgb(20, 32, 56),
        border,
        scale_px(2, dpi).max(1),
    );

    // 四角小螺絲
    let sp = scale_px(5, dpi);
    let sr = scale_px(2, dpi).max(1);
    for (sx, sy) in [
        (x + sp, y + sp),
        (x + w - sp, y + sp),
        (x + sp, y + h - sp),
        (x + w - sp, y + h - sp),
    ] {
        fill_rect_color(
            hdc,
            &RECT {
                left: sx - sr,
                top: sy - sr,
                right: sx + sr,
                bottom: sy + sr,
            },
            rgb(100, 116, 139),
        );
    }

    // 磁碟盤
    let cx = x + w / 2;
    let cy = y + (h * 42) / 100;
    let r_out = (w.min(h) * 35) / 100;
    let r_mid = (r_out * 64) / 100;
    let r_in = (r_out * 28) / 100;

    unsafe {
        let platter_fill = if is_target {
            rgb(48, 66, 98)
        } else {
            rgb(30, 58, 92)
        };
        let pen_out = CreatePen(PS_SOLID, 1, border);
        let brush_out = CreateSolidBrush(platter_fill);
        let old_p = SelectObject(hdc, pen_out);
        let old_b = SelectObject(hdc, brush_out);
        Ellipse(hdc, cx - r_out, cy - r_out, cx + r_out, cy + r_out);

        let pen_mid = CreatePen(PS_SOLID, 1, rgb(71, 85, 105));
        let brush_mid = CreateSolidBrush(rgb(18, 28, 48));
        SelectObject(hdc, pen_mid);
        SelectObject(hdc, brush_mid);
        Ellipse(hdc, cx - r_mid, cy - r_mid, cx + r_mid, cy + r_mid);

        let hub_color = if is_target {
            C_ACCENT_GOLD
        } else {
            C_ACCENT_CYAN
        };
        let brush_hub = CreateSolidBrush(hub_color);
        SelectObject(hdc, pen_out);
        SelectObject(hdc, brush_hub);
        Ellipse(hdc, cx - r_in, cy - r_in, cx + r_in, cy + r_in);

        // 讀寫臂（簡潔三角形指針）
        let arm_pts = [
            POINT {
                x: x + w - scale_px(8, dpi),
                y: y + h - scale_px(10, dpi),
            },
            POINT {
                x: x + w - scale_px(14, dpi),
                y: y + h - scale_px(10, dpi),
            },
            POINT {
                x: cx + r_in,
                y: cy + r_in / 2,
            },
        ];
        let brush_arm = CreateSolidBrush(C_TEXT_PRIMARY);
        SelectObject(hdc, brush_arm);
        Polygon(hdc, arm_pts.as_ptr(), 3);

        SelectObject(hdc, old_p);
        SelectObject(hdc, old_b);
        DeleteObject(pen_out);
        DeleteObject(brush_out);
        DeleteObject(pen_mid);
        DeleteObject(brush_mid);
        DeleteObject(brush_hub);
        DeleteObject(brush_arm);
    }

    // 底部指示 LED 條
    fill_rect_color(
        hdc,
        &RECT {
            left: x + scale_px(10, dpi),
            top: y + h - scale_px(7, dpi),
            right: x + w - scale_px(10, dpi),
            bottom: y + h - scale_px(4, dpi),
        },
        border,
    );
}

fn draw_concentric_arc_deco(hdc: HDC, cx: i32, cy: i32, dpi: u32) {
    unsafe {
        let pen = CreatePen(PS_SOLID, 1, rgb(32, 49, 82));
        let old_p = SelectObject(hdc, pen);
        let null_brush = windows_sys::Win32::Graphics::Gdi::GetStockObject(
            windows_sys::Win32::Graphics::Gdi::NULL_BRUSH as i32,
        );
        let old_b = SelectObject(hdc, null_brush);
        for rad in [45, 72, 100, 128] {
            let r = scale_px(rad, dpi);
            Ellipse(hdc, cx - r, cy - r, cx + r, cy + r);
        }
        SelectObject(hdc, old_p);
        SelectObject(hdc, old_b);
        DeleteObject(pen);
    }
}
