//! 4096-byte 記憶體邊界對齊緩衝區（滿足 Windows `FILE_FLAG_NO_BUFFERING` 與 Linux `O_DIRECT` 要求）。

use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::slice;

/// 預設對齊邊界（4 KiB，同時相容 512e 與 4Kn 磁碟）。
pub const PAGE_ALIGN: usize = 4096;

/// 具有固定對齊邊界的可重複使用緩衝區（供生產者-消費者 Ring Channel 零配置循環使用）。
pub struct AlignedBuffer {
    ptr: NonNull<u8>,
    len: usize,
    layout: Layout,
}

// SAFETY: AlignedBuffer 獨占所配置之堆疊記憶體區塊，無內部可變共享。
unsafe impl Send for AlignedBuffer {}
unsafe impl Sync for AlignedBuffer {}

impl AlignedBuffer {
    /// 配置指定長度且全零初始化的 4 KiB 對齊緩衝區。
    pub fn new(size: usize) -> Self {
        let len = size.max(PAGE_ALIGN);
        let aligned_len = len.div_ceil(PAGE_ALIGN) * PAGE_ALIGN;
        let layout =
            Layout::from_size_align(aligned_len, PAGE_ALIGN).expect("AlignedBuffer layout 無效");
        // SAFETY: aligned_len > 0 且為 PAGE_ALIGN 倍數。
        let raw = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(raw).expect("配置 4K 對齊緩衝區記憶體不足");
        Self {
            ptr,
            len: aligned_len,
            layout,
        }
    }

    /// 取得總容量（位元組）。
    #[inline]
    pub fn capacity(&self) -> usize {
        self.len
    }

    /// 取得位元組切片。
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: ptr 指向有效且已初始化的 len 位元組。
        unsafe { slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    /// 取得可變位元組切片。
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: &mut self 保證獨占存取。
        unsafe { slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    /// 清零指定前綴長度（用於壞軌補零或緩衝區重置）。
    #[inline]
    pub fn zero_prefix(&mut self, prefix_len: usize) {
        let n = prefix_len.min(self.len);
        self.as_mut_slice()[..n].fill(0);
    }
}

impl Deref for AlignedBuffer {
    type Target = [u8];
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl DerefMut for AlignedBuffer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.as_mut_slice()
    }
}

impl Drop for AlignedBuffer {
    fn drop(&mut self) {
        // SAFETY: 與 alloc_zeroed 使用完全相同的 ptr 與 layout。
        unsafe { dealloc(self.ptr.as_ptr(), self.layout) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligned_buffer_respects_4k_boundary() {
        let mut buf = AlignedBuffer::new(5000);
        assert_eq!(buf.capacity(), 8192);
        assert_eq!((buf.as_ptr() as usize) % PAGE_ALIGN, 0);
        assert!(buf.iter().all(|&b| b == 0));
        buf[0] = 0x5A;
        buf[8191] = 0xA5;
        buf.zero_prefix(16);
        assert_eq!(buf[0], 0);
        assert_eq!(buf[8191], 0xA5);
    }
}
