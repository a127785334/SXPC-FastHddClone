//! 4K / 1MiB 對齊檢測工具。

use serde::{Deserialize, Serialize};

/// 4K 實體磁區對齊基準（位元組）。
pub const ALIGN_4K_BYTES: u64 = 4096;
/// 現代 Windows 預設最佳分割區對齊邊界（1 MiB = 2048 個 512B 磁區）。
pub const ALIGN_1MIB_BYTES: u64 = 1024 * 1024;

/// 分割區對齊狀態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlignmentStatus {
    /// 已對齊至 1 MiB 邊界（現代 SSD / 4Kn / 512e 最佳狀態）
    Optimal1MiB,
    /// 已對齊至 4 KiB 邊界，但非 1 MiB 整數倍
    Aligned4K,
    /// 未 4K 對齊（SSD 寫入放大與降速風險）
    Misaligned {
        offset_bytes: u64,
        remainder_bytes: u64,
    },
}

impl AlignmentStatus {
    /// 依據分割區起始位元組偏移量評估 4K 對齊狀態。
    pub fn evaluate(start_bytes: u64) -> Self {
        if start_bytes > 0 && start_bytes.is_multiple_of(ALIGN_1MIB_BYTES) {
            Self::Optimal1MiB
        } else if start_bytes.is_multiple_of(ALIGN_4K_BYTES) {
            Self::Aligned4K
        } else {
            Self::Misaligned {
                offset_bytes: start_bytes,
                remainder_bytes: start_bytes % ALIGN_4K_BYTES,
            }
        }
    }

    /// 是否已達 4K 對齊要求。
    pub fn is_aligned(&self) -> bool {
        !matches!(self, Self::Misaligned { .. })
    }

    /// 取得繁體中文對齊狀態標籤。
    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::Optimal1MiB => "4K 已對齊 (1MiB 最佳)",
            Self::Aligned4K => "4K 已對齊",
            Self::Misaligned { .. } => "未對齊",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_common_offsets() {
        assert_eq!(
            AlignmentStatus::evaluate(1024 * 1024),
            AlignmentStatus::Optimal1MiB
        );
        assert_eq!(AlignmentStatus::evaluate(4096), AlignmentStatus::Aligned4K);
        // 傳統 XP / Ghost LBA 63 * 512 = 32256 bytes，未 4K 對齊
        match AlignmentStatus::evaluate(63 * 512) {
            AlignmentStatus::Misaligned {
                offset_bytes,
                remainder_bytes,
            } => {
                assert_eq!(offset_bytes, 32256);
                assert_eq!(remainder_bytes, 3584);
            }
            other => panic!("預期未對齊，實際為 {:?}", other),
        }
    }
}
