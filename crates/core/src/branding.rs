//! SXPC 三鈊電腦 品牌識別與開源署名完整性模組 (GPLv3 §7(b))。

/// 公司英文縮寫
pub const COMPANY_CODE: &str = "SXPC";
/// 公司繁體中文名稱（含「鈊」U+920A）
pub const COMPANY_ZH: &str = "三鈊電腦";
/// 公司完整識別名稱
pub const COMPANY_FULL: &str = "SXPC 三鈊電腦";
/// 軟體簡稱
pub const APP_NAME: &str = "FastHddClone (Zh-Tw)";
/// 軟體完整標題
pub const APP_FULL_TITLE: &str = "SXPC(三鈊電腦) FastHddClone (Zh-Tw)";
/// 軟體副標
pub const TAGLINE: &str = "極速硬碟對烤與磁碟整備工具 · 電腦維修業開源專用版";
/// 版權聲明
pub const COPYRIGHT: &str = "Copyright (C) 2026 SXPC 三鈊電腦 (GPLv3 開源專案)";
/// 官方倉庫連結
pub const REPO_URL: &str = "https://github.com/a127785334/SXPC-FastHddClone";
/// 軟體版本
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// 里程碑標籤
pub const MILESTONE_LABEL: &str = "Release";

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// `APP_FULL_TITLE` 的預期 FNV-1a 64-bit 摘要值。
const EXPECTED_FULL_TITLE_HASH: u64 = 0x7399_cc64_a898_2944;
/// `COMPANY_FULL` 的預期 FNV-1a 64-bit 摘要值。
const EXPECTED_COMPANY_FULL_HASH: u64 = 0x5c73_26de_6db0_4025;

/// 以 XOR 遮罩保留的品牌標題備援位元組（防止粗暴十六進位搜尋竄改字串）。
const XOR_KEY: u8 = 0xA5;
const MASKED_FULL_TITLE: [u8; 39] = [
    246, 253, 245, 230, 141, 65, 29, 44, 76, 45, 47, 76, 62, 30, 77, 32, 3, 140, 133, 227, 196,
    214, 209, 237, 193, 193, 230, 201, 202, 203, 192, 133, 141, 255, 205, 136, 241, 210, 140,
];

/// 編譯期 / 執行期共用的 FNV-1a 64-bit 雜湊。
pub const fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    let mut i = 0usize;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
        i += 1;
    }
    hash
}

/// 從 XOR 遮罩常數還原原始官方品牌標題。
pub fn reconstruct_brand_title() -> String {
    let decoded: Vec<u8> = MASKED_FULL_TITLE.iter().map(|b| b ^ XOR_KEY).collect();
    String::from_utf8(decoded).unwrap_or_else(|_| APP_FULL_TITLE.to_string())
}

/// 驗證執行期品牌字串與內建摘要是否一致（符合 GPLv3 §7(b) 來源完整性提示）。
pub fn verify_brand_integrity() -> bool {
    let title_ok = fnv1a_64(APP_FULL_TITLE.as_bytes()) == EXPECTED_FULL_TITLE_HASH;
    let company_ok = fnv1a_64(COMPANY_FULL.as_bytes()) == EXPECTED_COMPANY_FULL_HASH;
    let masked_ok = fnv1a_64(reconstruct_brand_title().as_bytes()) == EXPECTED_FULL_TITLE_HASH;
    title_ok && company_ok && masked_ok
}

/// 取得顯示於視窗與報表的完整版本字串。
pub fn version_badge() -> String {
    format!("v{}-{}", VERSION, MILESTONE_LABEL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brand_integrity_passes() {
        assert!(verify_brand_integrity());
        assert_eq!(reconstruct_brand_title(), APP_FULL_TITLE);
        assert!(APP_FULL_TITLE.contains("SXPC"));
        assert!(APP_FULL_TITLE.contains("三鈊電腦"));
    }
}
