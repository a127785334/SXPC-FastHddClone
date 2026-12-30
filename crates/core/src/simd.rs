//! CPU 指令集偵測與跨世代相容 SIMD 全零區塊偵測。
//!
//! 相容性設計重點：
//! - 編譯基準維持 x86_64 + SSE2，確保 Intel 第 4 代（含無 AVX2 的 Pentium/Celeron）
//!   與第 2/3 代老主機板皆能穩定啟動，絕不觸發 `STATUS_ILLEGAL_INSTRUCTION`。
//! - 僅在執行期透過 `is_x86_feature_detected!("avx2")` 確認 CPU 真正支援時，才分派至 AVX2 路徑。

use serde::{Deserialize, Serialize};

/// 偵測到的 CPU 指令集相容資訊。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CpuIsaInfo {
    /// CPU 架構名稱
    pub arch: String,
    /// 是否支援 SSE2（x86_64 基準）
    pub has_sse2: bool,
    /// 是否支援 AVX2（Intel 4 代 Core i3/i5/i7 起支援；同代 Pentium/Celeron 不支援）
    pub has_avx2: bool,
    /// 顯示用繁體中文標籤
    pub display_label: String,
}

/// 執行期偵測目前處理器支援的 SIMD 加速層級。
pub fn detect_cpu_isa() -> CpuIsaInfo {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        let has_sse2 = std::arch::is_x86_feature_detected!("sse2");
        let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
        let display_label = if has_avx2 {
            "AVX2 高速向量加速"
        } else if has_sse2 {
            "SSE2 相容模式 (老 CPU 友善)"
        } else {
            "純量相容模式"
        };
        CpuIsaInfo {
            arch: std::env::consts::ARCH.to_string(),
            has_sse2,
            has_avx2,
            display_label: display_label.to_string(),
        }
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        CpuIsaInfo {
            arch: std::env::consts::ARCH.to_string(),
            has_sse2: false,
            has_avx2: false,
            display_label: "可攜式純量模式".to_string(),
        }
    }
}

/// 高速檢查位元組緩衝區是否全為 `0x00`（自動依執行期 CPU 分派 AVX2 / SSE2 / 純量）。
#[inline]
pub fn is_all_zero(buf: &[u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: 已於執行期確認 CPU 支援 AVX2。
            return unsafe { is_all_zero_avx2(buf) };
        }
        // SAFETY: x86_64 架構規格強制支援 SSE2。
        unsafe { is_all_zero_sse2(buf) }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        is_all_zero_scalar(buf)
    }
}

/// 可攜式純量全零偵測（以 8-byte `u64` 區塊掃描）。
#[inline]
pub fn is_all_zero_scalar(buf: &[u8]) -> bool {
    let (chunks, remainder) = buf.as_chunks::<8>();
    for c in chunks {
        if u64::from_ne_bytes(*c) != 0 {
            return false;
        }
    }
    remainder.iter().all(|&b| b == 0)
}

/// x86_64 SSE2 基準全零偵測（適用於所有 Intel 4 代與更舊的 x86_64 處理器）。
///
/// # Safety
/// 呼叫端必須確保執行環境支援 SSE2（x86_64 預設保證）。
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
pub unsafe fn is_all_zero_sse2(buf: &[u8]) -> bool {
    use std::arch::x86_64::*;

    let mut ptr = buf.as_ptr();
    let len = buf.len();
    let mut offset = 0usize;

    // 一次處理 64 位元組降低分支開銷
    while offset + 64 <= len {
        let v0 = _mm_loadu_si128(ptr.add(offset) as *const __m128i);
        let v1 = _mm_loadu_si128(ptr.add(offset + 16) as *const __m128i);
        let v2 = _mm_loadu_si128(ptr.add(offset + 32) as *const __m128i);
        let v3 = _mm_loadu_si128(ptr.add(offset + 48) as *const __m128i);
        let acc = _mm_or_si128(_mm_or_si128(v0, v1), _mm_or_si128(v2, v3));
        let cmp = _mm_cmpeq_epi8(acc, _mm_setzero_si128());
        if _mm_movemask_epi8(cmp) != 0xFFFF {
            return false;
        }
        offset += 64;
    }

    while offset + 16 <= len {
        let v = _mm_loadu_si128(ptr.add(offset) as *const __m128i);
        let cmp = _mm_cmpeq_epi8(v, _mm_setzero_si128());
        if _mm_movemask_epi8(cmp) != 0xFFFF {
            return false;
        }
        offset += 16;
    }

    ptr = ptr.add(offset);
    let rem = len - offset;
    for i in 0..rem {
        if *ptr.add(i) != 0 {
            return false;
        }
    }
    true
}

/// x86_64 AVX2 全零偵測（僅在執行期偵測支援 AVX2 時呼叫）。
///
/// # Safety
/// 呼叫端必須已透過 `is_x86_feature_detected!("avx2")` 確認 CPU 支援 AVX2。
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
pub unsafe fn is_all_zero_avx2(buf: &[u8]) -> bool {
    use std::arch::x86_64::*;

    let ptr = buf.as_ptr();
    let len = buf.len();
    let mut offset = 0usize;

    while offset + 128 <= len {
        let v0 = _mm256_loadu_si256(ptr.add(offset) as *const __m256i);
        let v1 = _mm256_loadu_si256(ptr.add(offset + 32) as *const __m256i);
        let v2 = _mm256_loadu_si256(ptr.add(offset + 64) as *const __m256i);
        let v3 = _mm256_loadu_si256(ptr.add(offset + 96) as *const __m256i);
        let acc = _mm256_or_si256(_mm256_or_si256(v0, v1), _mm256_or_si256(v2, v3));
        if _mm256_testz_si256(acc, acc) == 0 {
            return false;
        }
        offset += 128;
    }

    while offset + 32 <= len {
        let v = _mm256_loadu_si256(ptr.add(offset) as *const __m256i);
        if _mm256_testz_si256(v, v) == 0 {
            return false;
        }
        offset += 32;
    }

    is_all_zero_sse2(&buf[offset..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verify_all_paths(buf: &[u8], expected: bool) {
        assert_eq!(
            is_all_zero(buf),
            expected,
            "is_all_zero mismatch len={}",
            buf.len()
        );
        assert_eq!(
            is_all_zero_scalar(buf),
            expected,
            "scalar mismatch len={}",
            buf.len()
        );
        #[cfg(target_arch = "x86_64")]
        unsafe {
            assert_eq!(
                is_all_zero_sse2(buf),
                expected,
                "sse2 mismatch len={}",
                buf.len()
            );
            if std::arch::is_x86_feature_detected!("avx2") {
                assert_eq!(
                    is_all_zero_avx2(buf),
                    expected,
                    "avx2 mismatch len={}",
                    buf.len()
                );
            }
        }
    }

    #[test]
    fn simd_paths_match_across_edge_sizes() {
        let sizes = [
            0,
            1,
            7,
            8,
            15,
            16,
            17,
            31,
            32,
            33,
            63,
            64,
            65,
            127,
            128,
            129,
            4096,
            1024 * 1024,
        ];
        for &sz in &sizes {
            let mut buf = vec![0u8; sz];
            verify_all_paths(&buf, true);

            if sz > 0 {
                // 第一個位元組非零
                buf[0] = 0x01;
                verify_all_paths(&buf, false);
                buf[0] = 0x00;

                // 中間位元組非零
                let mid = sz / 2;
                buf[mid] = 0x80;
                verify_all_paths(&buf, false);
                buf[mid] = 0x00;

                // 最後一個位元組非零
                buf[sz - 1] = 0xFF;
                verify_all_paths(&buf, false);
                buf[sz - 1] = 0x00;
            }
        }
    }

    #[test]
    fn detect_cpu_isa_populates_label() {
        let info = detect_cpu_isa();
        assert!(!info.arch.is_empty());
        assert!(!info.display_label.is_empty());
    }
}
