//! 跨平台區塊裝置疊加層（Overlay Block Device）：
//! 將底層實體磁碟與一或多個 VSS 凍結快照磁碟區無縫組合，讓既有 1:1 對烤與智慧克隆引擎
//! 在讀取分割表與未掛載磁區時直讀底層磁碟、讀取線上 NTFS 磁碟區時自動導向凍結快照。

use crate::disk::BlockDevice;
use crate::error::CloneError;
use std::sync::Arc;

/// 單一疊加於底層磁碟區間 `[disk_start_bytes, disk_start_bytes + length_bytes)` 之唯讀來源裝置。
#[derive(Clone)]
pub struct VolumeOverlayExtent {
    pub disk_start_bytes: u64,
    pub length_bytes: u64,
    pub device: Arc<dyn BlockDevice>,
    pub label: String,
}

/// 組合底層磁碟與多個快照磁碟區之唯讀虛擬區塊裝置。
pub struct OverlayBlockDevice {
    base: Arc<dyn BlockDevice>,
    extents: Vec<VolumeOverlayExtent>,
}

impl OverlayBlockDevice {
    /// 建立疊加裝置，自動依起始偏移排序並拒絕任何重疊區間。
    pub fn new(
        base: Arc<dyn BlockDevice>,
        mut extents: Vec<VolumeOverlayExtent>,
    ) -> Result<Self, CloneError> {
        extents.retain(|e| e.length_bytes > 0);
        extents.sort_by_key(|e| e.disk_start_bytes);
        for w in extents.windows(2) {
            let end0 = w[0].disk_start_bytes.saturating_add(w[0].length_bytes);
            if end0 > w[1].disk_start_bytes {
                return Err(CloneError::InvalidParameter(format!(
                    "Overlay 快照區間重疊：{} 與 {}",
                    w[0].label, w[1].label
                )));
            }
        }
        Ok(Self { base, extents })
    }

    pub fn overlay_count(&self) -> usize {
        self.extents.len()
    }
}

impl BlockDevice for OverlayBlockDevice {
    fn size_bytes(&self) -> u64 {
        self.base.size_bytes()
    }

    fn logical_sector_size(&self) -> u32 {
        self.base.logical_sector_size()
    }

    fn physical_sector_size(&self) -> u32 {
        self.base.physical_sector_size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, CloneError> {
        let total = self.base.size_bytes();
        if offset >= total || buf.is_empty() {
            return Ok(0);
        }
        let end = offset.saturating_add(buf.len() as u64).min(total);
        let want = (end - offset) as usize;

        let mut done = 0usize;
        while done < want {
            let pos = offset + done as u64;
            let remaining = want - done;

            // 檢查目前偏移是否落在某個 Overlay 快照內
            if let Some(ov) = self.extents.iter().find(|e| {
                pos >= e.disk_start_bytes && pos < e.disk_start_bytes.saturating_add(e.length_bytes)
            }) {
                let ov_end = ov.disk_start_bytes.saturating_add(ov.length_bytes);
                let step = remaining.min((ov_end - pos) as usize);
                let rel = pos - ov.disk_start_bytes;
                let n = ov.device.read_at(rel, &mut buf[done..done + step])?;
                if n == 0 {
                    return Ok(done);
                }
                done += n;
                continue;
            }

            // 未落在 Overlay 內：計算到下一個 Overlay 起點前連續可讀的底層長度
            let next_ov_start = self
                .extents
                .iter()
                .map(|e| e.disk_start_bytes)
                .find(|&s| s > pos)
                .unwrap_or(end);
            let step = remaining.min((next_ov_start - pos) as usize);
            let n = self.base.read_at(pos, &mut buf[done..done + step])?;
            if n == 0 {
                return Ok(done);
            }
            done += n;
        }
        Ok(done)
    }

    fn write_at(&self, _offset: u64, _buf: &[u8]) -> Result<usize, CloneError> {
        Err(CloneError::Unsupported(
            "VSS 快照疊加裝置為唯讀來源，不支援寫入。".to_string(),
        ))
    }

    fn flush(&self) -> Result<(), CloneError> {
        Ok(())
    }
}
