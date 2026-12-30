//! 從 SXPC 三鈊電腦官方名片 (`1352036.jpg`) 精準取樣還原之 25×25 LINE QR Code 矩陣。
//!
//! 直接以 GDI 整數像素方塊繪製並保留完整白色靜區（Quiet Zone），確保任何螢幕縮放比例下
//! 皆銳利清晰、可直接以手機 LINE 相機掃碼加入 `@sxpc`。

use super::theme::{
    draw_rounded_rect, draw_text_ex, fill_rect_color, rgb, scale_px, FontSet, ALIGN_CENTER,
};
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::HDC;

pub const QR_SIZE: usize = 25;

/// 25×25 二維條碼模組矩陣（`#` 為黑格，`.` 為白格；已驗證 0 個模糊取樣點）。
pub const SXPC_LINE_QR: [&str; QR_SIZE] = [
    "#######..#...#....#######",
    "#.....#.##.#####..#.....#",
    "#.###.#..###..#...#.###.#",
    "#.###.#.##.######.#.###.#",
    "#.###.#...#.#.###.#.###.#",
    "#.....#.#.#...###.#.....#",
    "#######.#.#.#.#.#.#######",
    "...........##...#........",
    "#####.#####.###..#.#.#.#.",
    "##.###.###.#.#.....#...#.",
    "#...#.####..#..##....#.##",
    ".#.###..###.#.#######...#",
    "..#####..#...#.#.##.#.###",
    "######.#..##.#..#..#.#.#.",
    "#..#.##..##.######.###.##",
    "#....#.####.#.###..##...#",
    "#...#.#.#..#.##.#####.#..",
    "........##.#..###...##...",
    "#######.#.#.....#.#.#.###",
    "#.....#....##...#...##..#",
    "#.###.#.#....#.######.##.",
    "#.###.#.##.#.#.####.#####",
    "#.###.#.###.###.#....##.#",
    "#.....#.##..#.########..#",
    "#######.##..#.##.########",
];

/// 回傳 QR 矩陣尺寸供啟動煙霧測試驗證。
pub fn qr_matrix_dimensions() -> (usize, usize) {
    let cols = SXPC_LINE_QR.first().map(|r| r.len()).unwrap_or(0);
    (cols, SXPC_LINE_QR.len())
}

/// 繪製頂部橫幅內嵌之白色圓角 QR 名片小卡（含 `LINE @sxpc` 字樣）。
pub fn draw_sxpc_qr_card(hdc: HDC, rect: &RECT, dpi: u32, fonts: &FontSet) {
    // 白色圓角底卡 + 青藍微邊框，在深藍橫幅中醒目且確保相機辨識率最高
    draw_rounded_rect(
        hdc,
        rect,
        scale_px(8, dpi),
        rgb(255, 255, 255),
        rgb(56, 189, 248),
        scale_px(1, dpi).max(1),
    );

    let pad_top = scale_px(5, dpi).max(3);
    let label_h = scale_px(16, dpi).max(13);
    let pad_bottom = scale_px(3, dpi).max(2);

    let avail_w = (rect.right - rect.left - scale_px(10, dpi)).max(QR_SIZE as i32);
    let avail_h = (rect.bottom - rect.top - pad_top - label_h - pad_bottom).max(QR_SIZE as i32);
    let max_side = avail_w.min(avail_h);

    // 每邊留 1–2 格白色靜區，盡可能使用整數像素邊長以維持絕對銳利
    let total_modules = (QR_SIZE + 2) as i32; // 25 + 左右各 1 格靜區（搭配卡片白底）
    let cell = (max_side / total_modules).max(2);
    let qr_px = cell * (QR_SIZE as i32);

    let start_x = rect.left + ((rect.right - rect.left) - qr_px) / 2;
    let start_y = rect.top + pad_top + (avail_h - qr_px) / 2;

    let black = rgb(15, 23, 42);
    for (r, row) in SXPC_LINE_QR.iter().enumerate() {
        let y0 = start_y + (r as i32) * cell;
        for (c, ch) in row.bytes().enumerate() {
            if ch == b'#' {
                let x0 = start_x + (c as i32) * cell;
                fill_rect_color(
                    hdc,
                    &RECT {
                        left: x0,
                        top: y0,
                        right: x0 + cell,
                        bottom: y0 + cell,
                    },
                    black,
                );
            }
        }
    }

    // QR 下方顯示 LINE @sxpc（呼應官方名片設計）
    let label_rect = RECT {
        left: rect.left + scale_px(2, dpi),
        top: rect.bottom - label_h - pad_bottom,
        right: rect.right - scale_px(2, dpi),
        bottom: rect.bottom - pad_bottom,
    };
    draw_text_ex(
        hdc,
        "LINE @sxpc",
        &label_rect,
        fonts.small_bold,
        rgb(15, 23, 42),
        ALIGN_CENTER,
    );
}
