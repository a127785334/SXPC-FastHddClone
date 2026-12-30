//! 底部對烤狀態列、自繪極速進度條與即時數據面板。

use super::theme::{
    draw_line, draw_rounded_rect, draw_text_ex, fill_gradient_h, fill_rect_color, rgb, scale_px,
    FontSet, ALIGN_CENTER, ALIGN_LEFT, ALIGN_RIGHT, C_ACCENT_CYAN, C_ACCENT_GOLD, C_BG_PANEL,
    C_BORDER_SUBTLE, C_GREEN_OK, C_RED_WARN, C_TEXT_PRIMARY, C_TEXT_SECONDARY,
};
use fast_hdd_clone_core::engine::ClonePhase;
use fast_hdd_clone_core::text_zhtw::{format_bytes_human, format_duration_zh};
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::HDC;

/// 即時顯示的 UI 進度快照。
#[derive(Clone)]
pub struct ProgressView {
    pub active: bool,
    pub percent: f64,
    pub processed: u64,
    pub total: u64,
    pub cur_mbps: f64,
    pub avg_mbps: f64,
    pub eta_seconds: Option<u64>,
    pub bad_sectors: usize,
    pub phase_label: String,
    pub status_message: String,
    pub is_error: bool,
    pub is_done: bool,
}

impl Default for ProgressView {
    fn default() -> Self {
        Self {
            active: false,
            percent: 0.0,
            processed: 0,
            total: 0,
            cur_mbps: 0.0,
            avg_mbps: 0.0,
            eta_seconds: None,
            bad_sectors: 0,
            phase_label: "待命".to_string(),
            status_message: "請選擇來源硬碟與目標硬碟（可點擊上方硬碟卡片快速指定來源）。"
                .to_string(),
            is_error: false,
            is_done: false,
        }
    }
}

impl ProgressView {
    pub fn from_phase(phase: ClonePhase) -> String {
        phase.label_zh().to_string()
    }
}

/// 繪製底部控制區背景與即時自繪進度條/速度儀表。
pub fn draw_bottom_panel(
    hdc: HDC,
    rect: &RECT,
    dpi: u32,
    fonts: &FontSet,
    progress: &ProgressView,
) {
    fill_rect_color(hdc, rect, C_BG_PANEL);
    draw_line(
        hdc,
        rect.left,
        rect.top,
        rect.right,
        rect.top,
        C_BORDER_SUBTLE,
        1,
    );

    let pad = scale_px(16, dpi);

    // 控制項標籤文字（原生 ComboBox 由 mod.rs 擺放在對應右側位置）
    let row1_y = rect.top + scale_px(12, dpi);
    let label_h = scale_px(24, dpi);
    draw_text_ex(
        hdc,
        "來源硬碟 (Source):",
        &RECT {
            left: rect.left + pad,
            top: row1_y,
            right: rect.left + pad + scale_px(130, dpi),
            bottom: row1_y + label_h,
        },
        fonts.body_bold,
        C_ACCENT_CYAN,
        ALIGN_LEFT,
    );

    let row2_y = rect.top + scale_px(42, dpi);
    draw_text_ex(
        hdc,
        "目標硬碟 (Target):",
        &RECT {
            left: rect.left + pad,
            top: row2_y,
            right: rect.left + pad + scale_px(130, dpi),
            bottom: row2_y + label_h,
        },
        fonts.body_bold,
        C_ACCENT_GOLD,
        ALIGN_LEFT,
    );

    let row3_y = rect.top + scale_px(74, dpi);
    draw_text_ex(
        hdc,
        "對烤模式 (Mode):",
        &RECT {
            left: rect.left + pad,
            top: row3_y,
            right: rect.left + pad + scale_px(130, dpi),
            bottom: row3_y + label_h,
        },
        fonts.body_bold,
        rgb(167, 139, 250),
        ALIGN_LEFT,
    );

    // 自繪雙層高對比進度條
    let bar_top = rect.top + scale_px(142, dpi);
    let bar_h = scale_px(26, dpi);
    let bar_r = RECT {
        left: rect.left + pad,
        top: bar_top,
        right: rect.right - pad,
        bottom: bar_top + bar_h,
    };
    draw_rounded_rect(
        hdc,
        &bar_r,
        scale_px(6, dpi),
        rgb(11, 19, 36),
        C_BORDER_SUBTLE,
        1,
    );

    let pct = progress.percent.clamp(0.0, 100.0);
    let inner_max = (bar_r.right - bar_r.left - 4).max(0);
    let fill_w = ((inner_max as f64) * (pct / 100.0)) as i32;
    if fill_w > 0 {
        let fill_r = RECT {
            left: bar_r.left + 2,
            top: bar_r.top + 2,
            right: bar_r.left + 2 + fill_w,
            bottom: bar_r.bottom - 2,
        };
        if progress.is_error {
            fill_rect_color(hdc, &fill_r, C_RED_WARN);
        } else if progress.is_done {
            fill_gradient_h(hdc, &fill_r, (22, 163, 74), (34, 197, 94));
        } else {
            fill_gradient_h(hdc, &fill_r, (14, 165, 233), (245, 158, 11));
        }
    }

    let pct_text = if progress.total > 0 {
        format!(
            "[{}] {:.1}%   ({} / {})",
            progress.phase_label,
            pct,
            format_bytes_human(progress.processed),
            format_bytes_human(progress.total)
        )
    } else {
        format!("[{}]  {:.1}%", progress.phase_label, pct)
    };
    draw_text_ex(
        hdc,
        &pct_text,
        &bar_r,
        fonts.small_bold,
        C_TEXT_PRIMARY,
        ALIGN_CENTER,
    );

    // 速度與剩餘時間遙測列
    let tel_top = bar_r.bottom + scale_px(6, dpi);
    let tel_h = scale_px(21, dpi);
    let eta_str = progress
        .eta_seconds
        .map(format_duration_zh)
        .unwrap_or_else(|| "--:--".to_string());
    let tel_left = format!(
        "即時速度：{:.1} MB/s   |   平均速度：{:.1} MB/s   |   預估剩餘：{}   |   壞軌：{}",
        progress.cur_mbps, progress.avg_mbps, eta_str, progress.bad_sectors
    );
    draw_text_ex(
        hdc,
        &tel_left,
        &RECT {
            left: rect.left + pad,
            top: tel_top,
            right: rect.right - pad - scale_px(300, dpi),
            bottom: tel_top + tel_h,
        },
        fonts.small,
        C_TEXT_SECONDARY,
        ALIGN_LEFT,
    );

    let msg_color = if progress.is_error {
        C_RED_WARN
    } else if progress.is_done {
        C_GREEN_OK
    } else {
        C_TEXT_PRIMARY
    };
    draw_text_ex(
        hdc,
        &progress.status_message,
        &RECT {
            left: rect.left + pad,
            top: tel_top + tel_h,
            right: rect.right - pad,
            bottom: tel_top + tel_h * 2,
        },
        fonts.small,
        msg_color,
        ALIGN_LEFT,
    );

    draw_text_ex(
        hdc,
        "SXPC 三鈊電腦 v1.0.0 · 支援 VSS 熱克隆 / 4K 平移 / 內建 WinPE 製作器",
        &RECT {
            left: rect.right - pad - scale_px(430, dpi),
            top: tel_top,
            right: rect.right - pad,
            bottom: tel_top + tel_h,
        },
        fonts.small,
        rgb(100, 116, 139),
        ALIGN_RIGHT,
    );
}
