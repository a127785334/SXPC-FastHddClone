//! 檔案系統格式化模組（純 Rust FAT32 >32GB 引擎與 Windows 原生格式化整合）。

pub mod fat32;
#[cfg(windows)]
pub mod windows_format;

pub use fat32::{
    compute_fat32_layout, format_fat32, Fat32FormatOptions, Fat32FormatReport, Fat32Layout,
    FAT32_MIN_CLUSTERS,
};
