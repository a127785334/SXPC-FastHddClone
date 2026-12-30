//! 檔案系統分析與格式化模組（NTFS `$Bitmap`、FAT32 >32GB 與 Windows 原生整合）。

pub mod fat32;
pub mod ntfs;
pub mod usage;
#[cfg(windows)]
pub mod windows_format;

pub use fat32::{
    analyze_fat32_partition, compute_fat32_layout, format_fat32, Fat32FormatOptions,
    Fat32FormatReport, Fat32Layout, Fat32UsageInfo, FAT32_MIN_CLUSTERS,
};
pub use ntfs::{
    analyze_ntfs_partition, coalesce_byte_ranges, update_ntfs_boot_total_sectors, ByteRange,
    NtfsUsageInfo, DEFAULT_COALESCE_GAP_BYTES,
};
pub use usage::{
    analyze_disk_usage, detect_fs_kind, DiskUsageReport, FsDetectedKind, PartitionUsageReport,
};
