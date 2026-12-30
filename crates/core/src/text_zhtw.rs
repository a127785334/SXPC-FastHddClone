//! 繁體中文 (Zh-Tw) 字串寬度、安全截斷與 UTF-16 轉換工具。
//!
//! 特別注意事項：
//! - 公司名稱中的「鈊」(U+920A) 與常見台灣人名/檔名可能落在 CP950 邊界或難字區，
//!   全專案內部統一使用 UTF-8，與 Windows API 交換時一律透過 `*W` (UTF-16LE) 寬字元介面。
//! - 截斷字串時嚴禁使用 byte index，一律走 Unicode char 邊界與東亞顯示寬度計算，
//!   避免 Big5 / UTF-8 切半導致 panic 或亂碼。

/// 判斷單一 Unicode 字元在等寬終端機與表格中的顯示欄位寬度（0 / 1 / 2）。
pub fn char_display_width(c: char) -> usize {
    let cp = c as u32;

    // 控制字元與常見組合附加符號
    if cp == 0 || cp < 0x20 || (0x7F..=0x9F).contains(&cp) {
        return 0;
    }
    if (0x0300..=0x036F).contains(&cp)
        || (0x1AB0..=0x1AFF).contains(&cp)
        || (0x1DC0..=0x1DFF).contains(&cp)
        || (0x20D0..=0x20FF).contains(&cp)
        || (0xFE00..=0xFE0F).contains(&cp)
        || (0xFE20..=0xFE2F).contains(&cp)
    {
        return 0;
    }

    // 東亞全形 / 寬字元區段（涵蓋 CJK 統一表意文字、擴充區、全形標點與符號）
    if (0x1100..=0x115F).contains(&cp)
        || (0x231A..=0x231B).contains(&cp)
        || (0x2329..=0x232A).contains(&cp)
        || (0x2E80..=0x303E).contains(&cp)
        || (0x3040..=0x3247).contains(&cp)
        || (0x3250..=0x4DBF).contains(&cp)
        || (0x4E00..=0xA4CF).contains(&cp) // 含「三」(U+4E09)、「鈊」(U+920A)、「電」(U+96FB)、「腦」(U+8166)
        || (0xA960..=0xA97F).contains(&cp)
        || (0xAC00..=0xD7A3).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp) // CJK 相容表意文字
        || (0xFE10..=0xFE19).contains(&cp)
        || (0xFE30..=0xFE6F).contains(&cp)
        || (0xFF00..=0xFF60).contains(&cp) // 全形 ASCII 與全形標點
        || (0xFFE0..=0xFFE6).contains(&cp)
        || (0x1F300..=0x1FAFF).contains(&cp)
        || (0x20000..=0x3FFFF).contains(&cp)
    // CJK 擴充 B–I（含台灣難字）
    {
        return 2;
    }

    1
}

/// 計算字串的終端機顯示寬度。
pub fn str_display_width(s: &str) -> usize {
    s.chars().map(char_display_width).sum()
}

/// 依據終端機顯示寬度安全截斷字串（嚴格遵守 UTF-8 字元邊界）。
/// 若發生截斷且 `max_cols >= 1`，會在尾端補上 `…`（寬度視為 1）。
pub fn truncate_display_width(s: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if str_display_width(s) <= max_cols {
        return s.to_string();
    }
    if max_cols == 1 {
        return "…".to_string();
    }

    let limit = max_cols - 1;
    let mut out = String::new();
    let mut width = 0usize;
    for ch in s.chars() {
        let w = char_display_width(ch);
        if width + w > limit {
            break;
        }
        out.push(ch);
        width += w;
    }
    out.push('…');
    out
}

/// 以半形空白向右補齊字串至指定顯示寬度。
pub fn pad_right_display_width(s: &str, target_cols: usize) -> String {
    let w = str_display_width(s);
    if w >= target_cols {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + (target_cols - w));
    out.push_str(s);
    for _ in 0..(target_cols - w) {
        out.push(' ');
    }
    out
}

/// 將 Rust UTF-8 字串轉換為以 `\0` 結尾的 Windows UTF-16 緩衝區。
pub fn to_utf16_null(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

/// 由 UTF-16 切片解碼至第一個 `\0` 並去除前後空白。
/// 若含有無效 surrogate pair，以 U+FFFD 替代字元安全保留，避免 panic。
pub fn from_utf16_trimmed(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len]).trim().to_string()
}

/// 格式化位元組容量為易讀單位（GiB / TiB / MiB / KiB / B）。
pub fn format_bytes_human(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.2} TiB", b / TIB)
    } else if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{} B", bytes)
    }
}

/// 格式化十進位容量（硬碟廠商標示標準 GB / TB）。
pub fn format_bytes_decimal(bytes: u64) -> String {
    const KB: f64 = 1000.0;
    const MB: f64 = KB * 1000.0;
    const GB: f64 = MB * 1000.0;
    const TB: f64 = GB * 1000.0;
    let b = bytes as f64;
    if b >= TB {
        format!("{:.2} TB", b / TB)
    } else if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{} B", bytes)
    }
}

/// 將秒數格式化為 `HH:MM:SS` 或 `MM:SS`。
pub fn format_duration_zh(seconds: u64) -> String {
    let h = seconds / 3600;
    let m = (seconds % 3600) / 60;
    let s = seconds % 60;
    if h > 0 {
        format!("{:02}:{:02}:{:02}", h, m, s)
    } else {
        format!("{:02}:{:02}", m, s)
    }
}

/// 在 Windows 主控台啟動 UTF-8 (code page 65001) 輸入輸出，防止繁中亂碼。
pub fn init_console_utf8() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::{SetConsoleCP, SetConsoleOutputCP};
        const CP_UTF8: u32 = 65001;
        SetConsoleOutputCP(CP_UTF8);
        SetConsoleCP(CP_UTF8);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_rare_zhtw_and_big5_tricky_chars() {
        let samples = [
            "三鈊電腦",
            "SXPC(三鈊電腦) FastHddClone (Zh-Tw)",
            "許功蓋餐閲雙系統",
            "鈊",
        ];
        for s in samples {
            let wide = to_utf16_null(s);
            assert_eq!(wide.last().copied(), Some(0));
            let decoded = from_utf16_trimmed(&wide);
            assert_eq!(decoded, s, "UTF-16 往返轉換失敗: {}", s);
        }
        assert_eq!('鈊' as u32, 0x920A);
    }

    #[test]
    fn display_width_and_truncation_never_panic() {
        let s = "SXPC三鈊電腦-極速對烤許功蓋";
        assert_eq!(str_display_width("三鈊電腦"), 8);
        assert_eq!(str_display_width("SXPC"), 4);

        for max_cols in 0..=50 {
            let t = truncate_display_width(s, max_cols);
            assert!(
                str_display_width(&t) <= max_cols,
                "截斷後寬度超標: max_cols={}, result={:?}",
                max_cols,
                t
            );
            assert!(std::str::from_utf8(t.as_bytes()).is_ok());
        }

        assert_eq!(truncate_display_width("三鈊", 0), "");
        assert_eq!(truncate_display_width("三鈊", 1), "…");
        assert_eq!(truncate_display_width("三鈊", 4), "三鈊");
        assert_eq!(pad_right_display_width("三鈊", 8), "三鈊    ");
    }

    #[test]
    fn from_utf16_handles_trailing_garbage_and_unpaired_surrogate() {
        let mut buf: Vec<u16> = "  三鈊  ".encode_utf16().collect();
        buf.push(0);
        buf.push('X' as u16);
        assert_eq!(from_utf16_trimmed(&buf), "三鈊");

        let invalid = [0x0041u16, 0xD800u16, 0x0042u16, 0];
        let out = from_utf16_trimmed(&invalid);
        assert!(out.starts_with('A') && out.ends_with('B'));
        assert!(out.contains('\u{FFFD}'));
    }
}
