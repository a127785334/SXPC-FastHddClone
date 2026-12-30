//! 類 DiskGenius 風格之自繪磁碟與分割區分佈圖畫布（含 4K 對齊燈號、系統碟警告與浮水印）。

use super::theme::{
    draw_line, draw_rounded_rect, draw_text_ex, fill_rect_color, rgb, scale_px, FontSet,
    ALIGN_CENTER, ALIGN_LEFT, ALIGN_RIGHT, C_ACCENT_CYAN, C_ACCENT_GOLD, C_AMBER_WARN, C_BG_CARD,
    C_BG_CARD_SELECTED, C_BG_PANEL, C_BLUE_DATA, C_BLUE_MSR, C_BORDER_ACTIVE, C_BORDER_SUBTLE,
    C_GREEN_BG, C_GREEN_OK, C_PURPLE_RE, C_RED_BG, C_RED_WARN, C_TEXT_DARK, C_TEXT_PRIMARY,
    C_TEXT_SECONDARY, C_UNALLOC_BG, C_UNALLOC_STRIPE,
};
use fast_hdd_clone_core::disk::DiskInfo;
use fast_hdd_clone_core::partition::PartitionCategory;
use fast_hdd_clone_core::text_zhtw::format_bytes_human;
use fast_hdd_clone_core::COMPANY_FULL;
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::{
    CreateHatchBrush, DeleteObject, FillRect, IntersectClipRect, RestoreDC, SaveDC, HDC,
    HS_BDIAGONAL,
};

/// 每張磁碟卡片在 96 DPI 下的高度與間距。
pub const CARD_HEIGHT_BASE: i32 = 88;
pub const CARD_GAP_BASE: i32 = 10;

/// 繪製可捲動的磁碟清單與分割區條狀視覺圖。
#[allow(clippy::too_many_arguments)]
pub fn draw_disk_canvas(
    hdc: HDC,
    rect: &RECT,
    dpi: u32,
    fonts: &FontSet,
    disks: &[DiskInfo],
    source_idx: Option<usize>,
    target_idx: Option<usize>,
    scroll_y: i32,
) {
    fill_rect_color(hdc, rect, C_BG_PANEL);
    let border_r = RECT {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };
    draw_line(
        hdc,
        border_r.left,
        border_r.top,
        border_r.right,
        border_r.top,
        C_BORDER_SUBTLE,
        1,
    );

    let saved = unsafe { SaveDC(hdc) };
    unsafe {
        IntersectClipRect(hdc, rect.left, rect.top, rect.right, rect.bottom);
    }

    let pad = scale_px(14, dpi);
    let card_h = scale_px(CARD_HEIGHT_BASE, dpi);
    let card_gap = scale_px(CARD_GAP_BASE, dpi);

    if disks.is_empty() {
        let msg_rect = RECT {
            left: rect.left + pad,
            top: rect.top + scale_px(30, dpi),
            right: rect.right - pad,
            bottom: rect.top + scale_px(120, dpi),
        };
        draw_text_ex(
            hdc,
            "尚未偵測到實體磁碟 — 請確認已使用「系統管理員身分」執行，並點擊「重新掃描硬碟」。",
            &msg_rect,
            fonts.section,
            C_TEXT_SECONDARY,
            ALIGN_CENTER,
        );
    } else {
        for (i, disk) in disks.iter().enumerate() {
            let card_top = rect.top + pad + (i as i32) * (card_h + card_gap) - scroll_y;
            let card_bottom = card_top + card_h;
            if card_bottom < rect.top || card_top > rect.bottom {
                continue;
            }
            let card_rect = RECT {
                left: rect.left + pad,
                top: card_top,
                right: rect.right - pad,
                bottom: card_bottom,
            };
            let is_src = source_idx == Some(i);
            let is_dst = target_idx == Some(i);
            draw_disk_card(hdc, &card_rect, dpi, fonts, disk, is_src, is_dst);
        }
    }

    // 畫布右下角內嵌低調品牌浮水印（防盜用 / 維護展示）
    let wm_text = format!(
        "Powered by {} · FastHddClone (GPLv3 開源專案)",
        COMPANY_FULL
    );
    let wm_rect = RECT {
        left: rect.left + pad,
        top: rect.bottom - scale_px(24, dpi),
        right: rect.right - scale_px(14, dpi),
        bottom: rect.bottom - scale_px(4, dpi),
    };
    draw_text_ex(
        hdc,
        &wm_text,
        &wm_rect,
        fonts.small,
        rgb(71, 90, 120),
        ALIGN_RIGHT,
    );

    unsafe {
        RestoreDC(hdc, saved);
    }
}

/// 命中測試：回傳滑鼠點擊處對應的 `disks` 陣列索引。
pub fn hit_test_disk_card(
    rect: &RECT,
    dpi: u32,
    scroll_y: i32,
    disk_count: usize,
    px: i32,
    py: i32,
) -> Option<usize> {
    if px < rect.left || px > rect.right || py < rect.top || py > rect.bottom {
        return None;
    }
    let pad = scale_px(14, dpi);
    let card_h = scale_px(CARD_HEIGHT_BASE, dpi);
    let card_gap = scale_px(CARD_GAP_BASE, dpi);
    for i in 0..disk_count {
        let top = rect.top + pad + (i as i32) * (card_h + card_gap) - scroll_y;
        let bottom = top + card_h;
        if px >= rect.left + pad && px <= rect.right - pad && py >= top && py <= bottom {
            return Some(i);
        }
    }
    None
}

/// 計算磁碟清單總內容高度（用於捲軸範圍）。
pub fn total_content_height(disk_count: usize, dpi: u32) -> i32 {
    if disk_count == 0 {
        return 0;
    }
    let pad = scale_px(14, dpi);
    let card_h = scale_px(CARD_HEIGHT_BASE, dpi);
    let card_gap = scale_px(CARD_GAP_BASE, dpi);
    pad * 2
        + (disk_count as i32) * card_h
        + ((disk_count - 1) as i32) * card_gap
        + scale_px(26, dpi)
}

fn draw_disk_card(
    hdc: HDC,
    card: &RECT,
    dpi: u32,
    fonts: &FontSet,
    disk: &DiskInfo,
    is_src: bool,
    is_dst: bool,
) {
    let bg = if is_src || is_dst {
        C_BG_CARD_SELECTED
    } else {
        C_BG_CARD
    };
    let border = if is_dst {
        C_ACCENT_GOLD
    } else if is_src {
        C_BORDER_ACTIVE
    } else {
        C_BORDER_SUBTLE
    };
    let bw = if is_src || is_dst {
        scale_px(2, dpi).max(2)
    } else {
        1
    };
    draw_rounded_rect(hdc, card, scale_px(8, dpi), bg, border, bw);

    let inner_l = card.left + scale_px(12, dpi);
    let inner_r = card.right - scale_px(12, dpi);
    let header_y = card.top + scale_px(6, dpi);
    let header_h = scale_px(24, dpi);

    // 左側：磁碟編號與角色標籤
    let mut x = inner_l;
    let id_w = scale_px(66, dpi);
    let id_r = RECT {
        left: x,
        top: header_y,
        right: x + id_w,
        bottom: header_y + header_h,
    };
    draw_rounded_rect(
        hdc,
        &id_r,
        scale_px(5, dpi),
        rgb(15, 23, 42),
        C_BORDER_SUBTLE,
        1,
    );
    draw_text_ex(
        hdc,
        &format!("磁碟 {}", disk.index),
        &id_r,
        fonts.body_bold,
        C_ACCENT_CYAN,
        ALIGN_CENTER,
    );
    x += id_w + scale_px(8, dpi);

    // 來源 / 目標標章
    if is_src {
        let bw_s = scale_px(44, dpi);
        let r = RECT {
            left: x,
            top: header_y + scale_px(2, dpi),
            right: x + bw_s,
            bottom: header_y + header_h - scale_px(2, dpi),
        };
        draw_rounded_rect(
            hdc,
            &r,
            scale_px(5, dpi),
            rgb(14, 116, 144),
            C_ACCENT_CYAN,
            1,
        );
        draw_text_ex(
            hdc,
            "來源",
            &r,
            fonts.small_bold,
            C_TEXT_PRIMARY,
            ALIGN_CENTER,
        );
        x += bw_s + scale_px(6, dpi);
    }
    if is_dst {
        let bw_d = scale_px(44, dpi);
        let r = RECT {
            left: x,
            top: header_y + scale_px(2, dpi),
            right: x + bw_d,
            bottom: header_y + header_h - scale_px(2, dpi),
        };
        draw_rounded_rect(hdc, &r, scale_px(5, dpi), C_ACCENT_GOLD, C_ACCENT_GOLD, 1);
        draw_text_ex(hdc, "目標", &r, fonts.small_bold, C_TEXT_DARK, ALIGN_CENTER);
        x += bw_d + scale_px(6, dpi);
    }

    // 右側 badges（從右向左排）
    let mut rx = inner_r;
    let align_ok = !disk.partition_table.has_misaligned_partitions();
    let align_text = disk.partition_table.overall_alignment_label_zh();
    let align_w = scale_px(94, dpi);
    rx -= align_w;
    let align_r = RECT {
        left: rx,
        top: header_y + scale_px(2, dpi),
        right: rx + align_w,
        bottom: header_y + header_h - scale_px(2, dpi),
    };
    draw_rounded_rect(
        hdc,
        &align_r,
        scale_px(10, dpi),
        if align_ok { C_GREEN_BG } else { C_RED_BG },
        if align_ok { C_GREEN_OK } else { C_RED_WARN },
        1,
    );
    draw_text_ex(
        hdc,
        align_text,
        &align_r,
        fonts.badge,
        C_TEXT_PRIMARY,
        ALIGN_CENTER,
    );
    rx -= scale_px(6, dpi);

    // 格式 badge (GPT / MBR / RAW)
    let style_text = disk.partition_table.style.label_zh();
    let style_w = scale_px(70, dpi);
    rx -= style_w;
    let style_r = RECT {
        left: rx,
        top: header_y + scale_px(2, dpi),
        right: rx + style_w,
        bottom: header_y + header_h - scale_px(2, dpi),
    };
    draw_rounded_rect(
        hdc,
        &style_r,
        scale_px(5, dpi),
        rgb(30, 41, 59),
        C_BORDER_SUBTLE,
        1,
    );
    draw_text_ex(
        hdc,
        style_text,
        &style_r,
        fonts.badge,
        C_TEXT_PRIMARY,
        ALIGN_CENTER,
    );
    rx -= scale_px(6, dpi);

    // 介面 badge (NVMe / SATA / USB)
    let bus_w = scale_px(56, dpi);
    rx -= bus_w;
    let bus_r = RECT {
        left: rx,
        top: header_y + scale_px(2, dpi),
        right: rx + bus_w,
        bottom: header_y + header_h - scale_px(2, dpi),
    };
    draw_rounded_rect(
        hdc,
        &bus_r,
        scale_px(5, dpi),
        rgb(23, 37, 84),
        C_ACCENT_CYAN,
        1,
    );
    draw_text_ex(
        hdc,
        disk.bus_type.label_zh(),
        &bus_r,
        fonts.badge,
        C_TEXT_PRIMARY,
        ALIGN_CENTER,
    );
    rx -= scale_px(6, dpi);

    if disk.is_system_disk {
        let sys_w = scale_px(54, dpi);
        rx -= sys_w;
        let sys_r = RECT {
            left: rx,
            top: header_y + scale_px(2, dpi),
            right: rx + sys_w,
            bottom: header_y + header_h - scale_px(2, dpi),
        };
        draw_rounded_rect(hdc, &sys_r, scale_px(5, dpi), C_RED_BG, C_RED_WARN, 1);
        draw_text_ex(
            hdc,
            "系統碟",
            &sys_r,
            fonts.badge,
            C_TEXT_PRIMARY,
            ALIGN_CENTER,
        );
        rx -= scale_px(6, dpi);
    }

    // 中央型號與容量文字
    let title_str = format!(
        "{}   [{} · {} · SMART:{}]",
        disk.model,
        format_bytes_human(disk.size_bytes),
        format!(
            "{}B/{}B",
            disk.logical_sector_size, disk.physical_sector_size
        ),
        disk.smart_health.label_zh()
    );
    draw_text_ex(
        hdc,
        &title_str,
        &RECT {
            left: x,
            top: header_y,
            right: rx - scale_px(6, dpi),
            bottom: header_y + header_h,
        },
        fonts.body,
        C_TEXT_PRIMARY,
        ALIGN_LEFT,
    );

    // === 分割區視覺化長條圖 ===
    let bar_r = RECT {
        left: inner_l,
        top: card.top + scale_px(38, dpi),
        right: inner_r,
        bottom: card.bottom - scale_px(10, dpi),
    };
    draw_partition_bar(hdc, &bar_r, dpi, fonts, disk);
}

fn draw_partition_bar(hdc: HDC, bar: &RECT, dpi: u32, fonts: &FontSet, disk: &DiskInfo) {
    // 先繪製外框與底色，再於內縮 1px 區域疊上斜線紋理，避免底色蓋掉斜線
    draw_rounded_rect(hdc, bar, 0, C_UNALLOC_BG, C_BORDER_SUBTLE, 1);
    let inner = RECT {
        left: bar.left + 1,
        top: bar.top + 1,
        right: (bar.right - 1).max(bar.left + 1),
        bottom: (bar.bottom - 1).max(bar.top + 1),
    };
    unsafe {
        let hatch = CreateHatchBrush(HS_BDIAGONAL as i32, C_UNALLOC_STRIPE);
        let prev_bk = windows_sys::Win32::Graphics::Gdi::SetBkMode(
            hdc,
            windows_sys::Win32::Graphics::Gdi::TRANSPARENT as i32,
        );
        FillRect(hdc, &inner, hatch);
        windows_sys::Win32::Graphics::Gdi::SetBkMode(hdc, prev_bk);
        DeleteObject(hatch);
    }

    if bar.right - bar.left <= 6 || bar.bottom - bar.top <= 4 {
        return;
    }

    let bar_w = (bar.right - bar.left - 2).max(1) as f64;
    let total = disk.size_bytes.max(1) as f64;

    let visible_parts: Vec<_> = disk
        .partition_table
        .partitions
        .iter()
        .filter(|p| !matches!(p.category, PartitionCategory::Extended) && p.size_bytes > 0)
        .collect();

    if visible_parts.is_empty() {
        let msg = if disk.partition_table.partitions.is_empty() {
            "未配置空間 / 尚未初始化"
        } else {
            "（僅含擴展容器）"
        };
        draw_text_ex(hdc, msg, bar, fonts.small, C_TEXT_SECONDARY, ALIGN_CENTER);
        return;
    }

    let min_px = scale_px(26, dpi);
    let inner_l = bar.left + 1;
    let inner_r = bar.right - 1;
    let max_x0 = (inner_r - 1).max(inner_l);
    for p in visible_parts {
        let mut x0 = inner_l + ((p.start_bytes as f64 / total) * bar_w) as i32;
        let mut x1 = inner_l
            + (((p.start_bytes.saturating_add(p.size_bytes)) as f64 / total) * bar_w) as i32;
        if x1 - x0 < min_px {
            x1 = (x0 + min_px).min(inner_r);
        }
        x0 = x0.clamp(inner_l, max_x0);
        let min_x1 = (x0 + 1).min(inner_r);
        x1 = x1.clamp(min_x1, inner_r);

        let color = match p.category {
            PartitionCategory::Efi => C_AMBER_WARN,
            PartitionCategory::Msr => C_BLUE_MSR,
            PartitionCategory::WindowsData => C_BLUE_DATA,
            PartitionCategory::WinRe => C_PURPLE_RE,
            PartitionCategory::Linux => C_GREEN_OK,
            PartitionCategory::Swap => rgb(20, 184, 166),
            PartitionCategory::Extended | PartitionCategory::Other => rgb(100, 116, 139),
        };
        let seg = RECT {
            left: x0,
            top: bar.top + 1,
            right: x1,
            bottom: bar.bottom - 1,
        };
        fill_rect_color(hdc, &seg, color);

        // 未 4K 對齊分割區頂部畫紅色警示線
        if !matches!(p.category, PartitionCategory::Msr) && !p.alignment.is_aligned() {
            fill_rect_color(
                hdc,
                &RECT {
                    left: seg.left,
                    top: seg.top,
                    right: seg.right,
                    bottom: seg.top + scale_px(4, dpi).max(3),
                },
                C_RED_WARN,
            );
        }

        // 右邊分隔線
        draw_line(hdc, x1, seg.top, x1, seg.bottom, C_BG_CARD, 1);

        let seg_w = x1 - x0;
        let text_col = if matches!(p.category, PartitionCategory::Efi) {
            C_TEXT_DARK
        } else {
            C_TEXT_PRIMARY
        };
        if seg_w >= scale_px(80, dpi) {
            let line1 = RECT {
                left: seg.left + scale_px(4, dpi),
                top: seg.top + scale_px(2, dpi),
                right: seg.right - scale_px(4, dpi),
                bottom: seg.top + (seg.bottom - seg.top) / 2 + scale_px(2, dpi),
            };
            let line2 = RECT {
                left: seg.left + scale_px(4, dpi),
                top: seg.top + (seg.bottom - seg.top) / 2 - scale_px(1, dpi),
                right: seg.right - scale_px(4, dpi),
                bottom: seg.bottom - scale_px(2, dpi),
            };
            draw_text_ex(
                hdc,
                &p.name,
                &line1,
                fonts.small_bold,
                text_col,
                ALIGN_CENTER,
            );
            let sub = format_bytes_human(p.size_bytes);
            draw_text_ex(hdc, &sub, &line2, fonts.small, text_col, ALIGN_CENTER);
        } else if seg_w >= scale_px(32, dpi) {
            draw_text_ex(hdc, &p.name, &seg, fonts.small, text_col, ALIGN_CENTER);
        }
    }
}
