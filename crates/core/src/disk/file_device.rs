//! 以一般檔案實作的虛擬區塊裝置（供單元測試、CLI 映像檔對烤與壞軌模擬使用）。

use super::{BlockDevice, BusType, DiskInfo, SmartHealthStatus};
use crate::error::CloneError;
use crate::partition::analyze_partition_table;
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// 檔案型虛擬區塊裝置，支援可注入的壞軌 LBA 清單。
pub struct FileBlockDevice {
    file: File,
    path: PathBuf,
    size_bytes: u64,
    logical_sector_size: u32,
    physical_sector_size: u32,
    readonly: bool,
    /// 模擬壞軌的邏輯磁區編號 (LBA)，讀取時會回傳 I/O 錯誤。
    bad_lbas: HashSet<u64>,
}

impl FileBlockDevice {
    /// 以唯讀模式開啟既有映像檔。
    pub fn open_readonly(
        path: impl AsRef<Path>,
        logical_sector_size: u32,
    ) -> Result<Self, CloneError> {
        let p = path.as_ref().to_path_buf();
        let file = OpenOptions::new()
            .read(true)
            .open(&p)
            .map_err(|e| CloneError::io(format!("開啟映像檔 {}", p.display()), e))?;
        let size_bytes = file
            .metadata()
            .map_err(|e| CloneError::io(format!("取得映像檔大小 {}", p.display()), e))?
            .len();
        let lss = logical_sector_size.max(512);
        Ok(Self {
            file,
            path: p,
            size_bytes,
            logical_sector_size: lss,
            physical_sector_size: 4096.max(lss),
            readonly: true,
            bad_lbas: HashSet::new(),
        })
    }

    /// 以讀寫模式開啟既有映像檔。
    pub fn open_readwrite(
        path: impl AsRef<Path>,
        logical_sector_size: u32,
    ) -> Result<Self, CloneError> {
        let p = path.as_ref().to_path_buf();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&p)
            .map_err(|e| CloneError::io(format!("開啟可寫映像檔 {}", p.display()), e))?;
        let size_bytes = file
            .metadata()
            .map_err(|e| CloneError::io(format!("取得映像檔大小 {}", p.display()), e))?
            .len();
        let lss = logical_sector_size.max(512);
        Ok(Self {
            file,
            path: p,
            size_bytes,
            logical_sector_size: lss,
            physical_sector_size: 4096.max(lss),
            readonly: false,
            bad_lbas: HashSet::new(),
        })
    }

    /// 建立指定大小的全新虛擬磁碟映像檔（若已存在則覆寫）。
    pub fn create_sized(
        path: impl AsRef<Path>,
        size_bytes: u64,
        logical_sector_size: u32,
    ) -> Result<Self, CloneError> {
        let p = path.as_ref().to_path_buf();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&p)
            .map_err(|e| CloneError::io(format!("建立映像檔 {}", p.display()), e))?;
        file.set_len(size_bytes)
            .map_err(|e| CloneError::io(format!("設定映像檔大小 {}", p.display()), e))?;
        let lss = logical_sector_size.max(512);
        Ok(Self {
            file,
            path: p,
            size_bytes,
            logical_sector_size: lss,
            physical_sector_size: 4096.max(lss),
            readonly: false,
            bad_lbas: HashSet::new(),
        })
    }

    /// 注入模擬壞軌 LBA 集合（僅供測試驗證壞軌跳過與補零流程）。
    pub fn with_bad_lbas(mut self, lbas: impl IntoIterator<Item = u64>) -> Self {
        self.bad_lbas = lbas.into_iter().collect();
        self
    }

    /// 設定實體磁區大小（例如模擬 512e 或 4Kn）。
    pub fn with_physical_sector_size(mut self, physical: u32) -> Self {
        self.physical_sector_size = physical.max(self.logical_sector_size);
        self
    }

    /// 是否唯讀。
    pub fn is_readonly(&self) -> bool {
        self.readonly
    }

    /// 映像檔路徑。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 檢查讀取區間是否命中模擬壞軌。
    fn check_bad_lba(&self, offset: u64, len: usize) -> Result<(), CloneError> {
        if self.bad_lbas.is_empty() || len == 0 {
            return Ok(());
        }
        let lss = self.logical_sector_size as u64;
        let first_lba = offset / lss;
        let last_byte = offset.saturating_add(len as u64 - 1);
        let last_lba = last_byte / lss;
        for &bad in &self.bad_lbas {
            if bad >= first_lba && bad <= last_lba {
                return Err(CloneError::io(
                    format!("模擬讀取壞軌 LBA {}", bad),
                    io::Error::from_raw_os_error(5), // EIO
                ));
            }
        }
        Ok(())
    }

    /// 將此虛擬映像檔封裝為 `DiskInfo`（自動解析 MBR/GPT 與 4K 對齊）。
    pub fn to_disk_info(&self, index: u32) -> Result<DiskInfo, CloneError> {
        let partition_table = analyze_partition_table(self)?;
        let file_name = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| self.path.display().to_string());
        Ok(DiskInfo {
            index,
            device_path: self.path.display().to_string(),
            model: format!("虛擬映像 ({})", file_name),
            serial: format!("SXPC-IMG-{:04}", index),
            bus_type: BusType::Virtual,
            size_bytes: self.size_bytes,
            logical_sector_size: self.logical_sector_size,
            physical_sector_size: self.physical_sector_size,
            is_removable: false,
            is_system_disk: false,
            is_readonly: self.readonly,
            smart_health: SmartHealthStatus::Unavailable,
            partition_table,
        })
    }
}

impl BlockDevice for FileBlockDevice {
    fn size_bytes(&self) -> u64 {
        self.size_bytes
    }

    fn logical_sector_size(&self) -> u32 {
        self.logical_sector_size
    }

    fn physical_sector_size(&self) -> u32 {
        self.physical_sector_size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, CloneError> {
        if offset >= self.size_bytes || buf.is_empty() {
            return Ok(0);
        }
        let avail = (self.size_bytes - offset) as usize;
        let to_read = buf.len().min(avail);
        self.check_bad_lba(offset, to_read)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            let mut total = 0usize;
            while total < to_read {
                let n = self
                    .file
                    .read_at(&mut buf[total..to_read], offset + total as u64)
                    .map_err(|e| {
                        CloneError::io(format!("讀取偏移 {}", offset + total as u64), e)
                    })?;
                if n == 0 {
                    break;
                }
                total += n;
            }
            Ok(total)
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            let mut total = 0usize;
            while total < to_read {
                let n = self
                    .file
                    .seek_read(&mut buf[total..to_read], offset + total as u64)
                    .map_err(|e| {
                        CloneError::io(format!("讀取偏移 {}", offset + total as u64), e)
                    })?;
                if n == 0 {
                    break;
                }
                total += n;
            }
            Ok(total)
        }
    }

    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<usize, CloneError> {
        if self.readonly {
            return Err(CloneError::SafetyBlocked(
                "虛擬映像檔以唯讀模式開啟，禁止寫入。".to_string(),
            ));
        }
        if offset >= self.size_bytes || buf.is_empty() {
            return Ok(0);
        }
        let avail = (self.size_bytes - offset) as usize;
        let to_write = buf.len().min(avail);

        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            let mut total = 0usize;
            while total < to_write {
                let n = self
                    .file
                    .write_at(&buf[total..to_write], offset + total as u64)
                    .map_err(|e| {
                        CloneError::io(format!("寫入偏移 {}", offset + total as u64), e)
                    })?;
                if n == 0 {
                    break;
                }
                total += n;
            }
            Ok(total)
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            let mut total = 0usize;
            while total < to_write {
                let n = self
                    .file
                    .seek_write(&buf[total..to_write], offset + total as u64)
                    .map_err(|e| {
                        CloneError::io(format!("寫入偏移 {}", offset + total as u64), e)
                    })?;
                if n == 0 {
                    break;
                }
                total += n;
            }
            Ok(total)
        }
    }

    fn flush(&self) -> Result<(), CloneError> {
        self.file
            .sync_all()
            .map_err(|e| CloneError::io("同步映像檔至磁碟", e))
    }
}
