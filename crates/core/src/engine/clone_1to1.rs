//! M1 極速 1:1 逐扇區對烤引擎（雙執行緒生產者-消費者 Ring Buffer + 執行期 SIMD 全零偵測 + 壞軌降級重試 + xxHash3 校驗）。

use super::ring_buffer::AlignedBuffer;
use crate::disk::BlockDevice;
use crate::error::CloneError;
use crate::simd::is_all_zero;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::Arc;
use std::thread;
use std::time::Instant;
use xxhash_rust::xxh3::Xxh3;

/// 讀取遇壞軌時之處置策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BadSectorPolicy {
    /// 遇無法讀取磁區立即中止
    Abort,
    /// 降級至單磁區重試後跳過並補零（老舊硬碟救援推薦）
    SkipAndZero { max_retries: u32 },
}

/// 1:1 對烤執行參數。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloneOptions {
    /// 單塊緩衝區大小（預設 4 MiB，自動對齊 4 KiB）
    pub chunk_size: usize,
    /// 緩衝池深度（同時在生產者/消費者通道間流通的緩衝區數量）
    pub queue_depth: usize,
    /// 目標碟是否已確認為「全新/已清零」。
    ///
    /// 【重要資料完整性設計】
    /// - 設為 `false`（預設，安全優先）：仍會以 SIMD 偵測並統計全零區塊，但**依然寫入 0x00**，
    ///   確保覆寫曾使用過的舊目標碟時不會殘留舊資料碎片。
    /// - 設為 `true`：僅在使用者確認目標碟全新空白或已清零時，略過全零區塊寫入以大幅提速並保護 SSD 寫入壽命。
    pub target_is_clean_zeroed: bool,
    /// 遇壞軌策略
    pub bad_sector_policy: BadSectorPolicy,
    /// 是否於寫入完成後讀回目標碟並比對全碟 xxHash3 雜湊
    pub verify_after_clone: bool,
}

impl Default for CloneOptions {
    fn default() -> Self {
        Self {
            chunk_size: 4 * 1024 * 1024,
            queue_depth: 4,
            target_is_clean_zeroed: false,
            bad_sector_policy: BadSectorPolicy::SkipAndZero { max_retries: 2 },
            verify_after_clone: false,
        }
    }
}

/// 對烤目前階段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClonePhase {
    Cloning,
    Flushing,
    Verifying,
    Completed,
    Cancelled,
}

impl ClonePhase {
    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::Cloning => "正在 1:1 極速對烤",
            Self::Flushing => "正在同步磁碟快取",
            Self::Verifying => "正在 xxHash3 完整性校驗",
            Self::Completed => "對烤完成",
            Self::Cancelled => "已中止",
        }
    }
}

/// 即時進度回報快照。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloneProgress {
    pub bytes_processed: u64,
    pub total_bytes: u64,
    pub bytes_written: u64,
    pub zero_bytes_detected: u64,
    pub zero_bytes_skipped: u64,
    pub bad_sector_count: usize,
    pub current_speed_mbps: f64,
    pub average_speed_mbps: f64,
    pub eta_seconds: Option<u64>,
    pub phase: ClonePhase,
}

/// 對烤完成總結報表。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloneReport {
    pub total_bytes: u64,
    pub bytes_written: u64,
    pub zero_bytes_detected: u64,
    pub zero_bytes_skipped: u64,
    pub bad_sectors: Vec<u64>,
    pub elapsed_secs: f64,
    pub avg_speed_mbps: f64,
    pub source_xxh3: u64,
    pub target_xxh3: Option<u64>,
    pub verified_ok: bool,
}

struct ChunkPacket {
    offset: u64,
    valid_len: usize,
    is_zero: bool,
    buf: AlignedBuffer,
}

/// 以雙執行緒非同步緩衝池執行 1:1 逐扇區對烤。
pub fn clone_1to1<F>(
    src: Arc<dyn BlockDevice>,
    dst: Arc<dyn BlockDevice>,
    options: &CloneOptions,
    cancel: Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<CloneReport, CloneError>
where
    F: FnMut(&CloneProgress),
{
    let total_bytes = src.size_bytes();
    if total_bytes == 0 {
        return Err(CloneError::InvalidParameter(
            "來源磁碟容量為 0。".to_string(),
        ));
    }
    if dst.size_bytes() < total_bytes {
        return Err(CloneError::SafetyBlocked(
            "目標磁碟容量小於來源磁碟容量，無法執行 1:1 對烤。".to_string(),
        ));
    }

    let lss = src.logical_sector_size().max(512) as u64;
    let chunk_size = options.chunk_size.max(4096).div_ceil(4096) * 4096;
    let queue_depth = options.queue_depth.clamp(2, 16);
    let target_clean_zero = options.target_is_clean_zeroed;
    let bad_policy = options.bad_sector_policy;

    // 預先配置可循環使用的對齊緩衝區，對烤全程零額外配置
    let (free_tx, free_rx) = sync_channel::<AlignedBuffer>(queue_depth);
    let (full_tx, full_rx) = sync_channel::<ChunkPacket>(queue_depth);
    for _ in 0..queue_depth {
        free_tx
            .send(AlignedBuffer::new(chunk_size))
            .expect("建立緩衝池失敗");
    }

    let start_time = Instant::now();
    let reader_cancel = Arc::clone(&cancel);
    let reader_src = Arc::clone(&src);
    let zero_detected_live = Arc::new(AtomicU64::new(0));
    let bad_count_live = Arc::new(AtomicUsize::new(0));
    let r_zero = Arc::clone(&zero_detected_live);
    let r_bad = Arc::clone(&bad_count_live);

    let reader_handle = thread::spawn(move || -> Result<(u64, u64, Vec<u64>), CloneError> {
        let mut hasher = Xxh3::new();
        let mut offset = 0u64;
        let mut zero_detected = 0u64;
        let mut bad_sectors = Vec::new();

        while offset < total_bytes {
            if reader_cancel.load(Ordering::Relaxed) {
                return Err(CloneError::Cancelled);
            }
            let mut buf = match free_rx.recv() {
                Ok(b) => b,
                Err(_) => return Err(CloneError::Cancelled),
            };

            let remaining = total_bytes - offset;
            let to_read = remaining.min(chunk_size as u64) as usize;
            let prev_bad = bad_sectors.len();
            let valid_len = read_chunk_resilient(
                reader_src.as_ref(),
                offset,
                &mut buf[..to_read],
                lss,
                bad_policy,
                &mut bad_sectors,
            )?;
            if bad_sectors.len() > prev_bad {
                r_bad.store(bad_sectors.len(), Ordering::Relaxed);
            }

            let slice = &buf[..valid_len];
            hasher.update(slice);
            let is_zero = is_all_zero(slice);
            if is_zero {
                zero_detected += valid_len as u64;
                r_zero.store(zero_detected, Ordering::Relaxed);
            }

            let packet = ChunkPacket {
                offset,
                valid_len,
                is_zero,
                buf,
            };
            if full_tx.send(packet).is_err() {
                return Err(CloneError::Cancelled);
            }
            offset += valid_len as u64;
        }

        Ok((hasher.digest(), zero_detected, bad_sectors))
    });

    // 主執行緒扮演 Consumer (Writer) 並回報進度
    let mut bytes_processed = 0u64;
    let mut bytes_written = 0u64;
    let mut zero_skipped = 0u64;
    let mut last_tick = start_time;
    let mut last_bytes = 0u64;
    let mut write_err: Option<CloneError> = None;

    for packet in full_rx {
        if cancel.load(Ordering::Relaxed) {
            write_err = Some(CloneError::Cancelled);
            let _ = free_tx.send(packet.buf);
            break;
        }

        let skip = target_clean_zero && packet.is_zero;
        if skip {
            zero_skipped += packet.valid_len as u64;
        } else {
            // 若尾端不是 4K 倍數且為 Raw Device，仍盡量維持原 valid_len 寫入（WindowsRawDisk 內已做對齊處理）
            if let Err(e) = dst.write_at(packet.offset, &packet.buf[..packet.valid_len]) {
                write_err = Some(e);
                let _ = free_tx.send(packet.buf);
                break;
            }
            bytes_written += packet.valid_len as u64;
        }

        bytes_processed += packet.valid_len as u64;
        let _ = free_tx.send(packet.buf);

        let now = Instant::now();
        let dt = now.duration_since(last_tick).as_secs_f64();
        if dt >= 0.1 || bytes_processed == total_bytes {
            let total_dt = now.duration_since(start_time).as_secs_f64().max(0.001);
            let cur_mbps = if dt > 0.0001 {
                ((bytes_processed - last_bytes) as f64 / (1024.0 * 1024.0)) / dt
            } else {
                0.0
            };
            let avg_mbps = (bytes_processed as f64 / (1024.0 * 1024.0)) / total_dt;
            let eta_seconds = if avg_mbps > 0.05 && total_bytes > bytes_processed {
                let rem_mb = (total_bytes - bytes_processed) as f64 / (1024.0 * 1024.0);
                Some((rem_mb / avg_mbps) as u64)
            } else {
                None
            };
            on_progress(&CloneProgress {
                bytes_processed,
                total_bytes,
                bytes_written,
                zero_bytes_detected: zero_detected_live.load(Ordering::Relaxed),
                zero_bytes_skipped: zero_skipped,
                bad_sector_count: bad_count_live.load(Ordering::Relaxed),
                current_speed_mbps: cur_mbps,
                average_speed_mbps: avg_mbps,
                eta_seconds,
                phase: ClonePhase::Cloning,
            });
            last_tick = now;
            last_bytes = bytes_processed;
        }
    }

    // 關閉接收端以便 reader 立即結束
    drop(free_tx);

    let reader_res = reader_handle
        .join()
        .map_err(|_| CloneError::Unsupported("讀取執行緒發生內部異常。".to_string()))?;

    if let Some(err) = write_err {
        return Err(err);
    }
    let (source_xxh3, zero_bytes_detected, bad_sectors) = reader_res?;

    if cancel.load(Ordering::Relaxed) {
        on_progress(&CloneProgress {
            bytes_processed,
            total_bytes,
            bytes_written,
            zero_bytes_detected,
            zero_bytes_skipped: zero_skipped,
            bad_sector_count: bad_sectors.len(),
            current_speed_mbps: 0.0,
            average_speed_mbps: 0.0,
            eta_seconds: None,
            phase: ClonePhase::Cancelled,
        });
        return Err(CloneError::Cancelled);
    }

    on_progress(&CloneProgress {
        bytes_processed: total_bytes,
        total_bytes,
        bytes_written,
        zero_bytes_detected,
        zero_bytes_skipped: zero_skipped,
        bad_sector_count: bad_sectors.len(),
        current_speed_mbps: 0.0,
        average_speed_mbps: (total_bytes as f64 / (1024.0 * 1024.0))
            / start_time.elapsed().as_secs_f64().max(0.001),
        eta_seconds: Some(0),
        phase: ClonePhase::Flushing,
    });
    dst.flush()?;

    let mut target_xxh3 = None;

    if options.verify_after_clone {
        let mut verify_buf = AlignedBuffer::new(chunk_size);
        let mut hasher = Xxh3::new();
        let mut v_off = 0u64;
        let v_start = Instant::now();
        while v_off < total_bytes {
            if cancel.load(Ordering::Relaxed) {
                return Err(CloneError::Cancelled);
            }
            let to_read = (total_bytes - v_off).min(chunk_size as u64) as usize;
            let n = dst.read_at(v_off, &mut verify_buf[..to_read])?;
            if n == 0 {
                return Err(CloneError::InvalidParameter(
                    "校驗時目標磁碟提前到達結尾。".to_string(),
                ));
            }
            hasher.update(&verify_buf[..n]);
            v_off += n as u64;

            let elapsed_v = v_start.elapsed().as_secs_f64().max(0.001);
            let v_mbps = (v_off as f64 / (1024.0 * 1024.0)) / elapsed_v;
            let eta_v = if v_mbps > 0.05 && total_bytes > v_off {
                Some(((total_bytes - v_off) as f64 / (1024.0 * 1024.0) / v_mbps) as u64)
            } else {
                Some(0)
            };
            on_progress(&CloneProgress {
                bytes_processed: v_off,
                total_bytes,
                bytes_written,
                zero_bytes_detected,
                zero_bytes_skipped: zero_skipped,
                bad_sector_count: bad_sectors.len(),
                current_speed_mbps: v_mbps,
                average_speed_mbps: v_mbps,
                eta_seconds: eta_v,
                phase: ClonePhase::Verifying,
            });
        }

        let actual = hasher.digest();
        target_xxh3 = Some(actual);
        if actual != source_xxh3 {
            return Err(CloneError::VerificationMismatch {
                expected: source_xxh3,
                actual,
            });
        }
    }

    let elapsed_secs = start_time.elapsed().as_secs_f64().max(0.0001);
    let avg_speed_mbps = (total_bytes as f64 / (1024.0 * 1024.0)) / elapsed_secs;

    on_progress(&CloneProgress {
        bytes_processed: total_bytes,
        total_bytes,
        bytes_written,
        zero_bytes_detected,
        zero_bytes_skipped: zero_skipped,
        bad_sector_count: bad_sectors.len(),
        current_speed_mbps: 0.0,
        average_speed_mbps: avg_speed_mbps,
        eta_seconds: Some(0),
        phase: ClonePhase::Completed,
    });

    Ok(CloneReport {
        total_bytes,
        bytes_written,
        zero_bytes_detected,
        zero_bytes_skipped: zero_skipped,
        bad_sectors,
        elapsed_secs,
        avg_speed_mbps,
        source_xxh3,
        target_xxh3,
        verified_ok: true,
    })
}

/// 讀取一個大區塊；若失敗且策略允許，自動降級為逐磁區重試並將壞軌補零。
pub(crate) fn read_chunk_resilient(
    src: &dyn BlockDevice,
    offset: u64,
    dst: &mut [u8],
    lss: u64,
    policy: BadSectorPolicy,
    bad_sectors: &mut Vec<u64>,
) -> Result<usize, CloneError> {
    match src.read_at(offset, dst) {
        Ok(n) if n > 0 => Ok(n),
        Ok(_) => Err(CloneError::InvalidParameter(format!(
            "讀取偏移 {} 回傳 0 位元組（提前到達尾端）",
            offset
        ))),
        Err(first_err) => {
            let max_retries = match policy {
                BadSectorPolicy::Abort => return Err(first_err),
                BadSectorPolicy::SkipAndZero { max_retries } => max_retries,
            };

            let sector_len = lss as usize;
            let mut pos = 0usize;
            while pos < dst.len() {
                let step = (dst.len() - pos).min(sector_len);
                let sec_offset = offset + pos as u64;
                let mut ok = false;
                for _attempt in 0..=max_retries {
                    if let Ok(n) = src.read_at(sec_offset, &mut dst[pos..pos + step]) {
                        if n == step {
                            ok = true;
                            break;
                        }
                    }
                }
                if !ok {
                    // 壞軌補零並精準記錄 LBA
                    dst[pos..pos + step].fill(0);
                    bad_sectors.push(sec_offset / lss);
                }
                pos += step;
            }
            Ok(dst.len())
        }
    }
}
