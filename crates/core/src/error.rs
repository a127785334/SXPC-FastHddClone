//! 統一錯誤型別定義（全程繁體中文訊息）

use std::fmt;

/// 核心引擎與磁碟 I/O 錯誤型別。
#[derive(Debug)]
pub enum CloneError {
    /// 底層讀寫或裝置 I/O 錯誤
    IoError {
        context: String,
        source: std::io::Error,
    },
    /// 參數無效或未對齊
    InvalidParameter(String),
    /// 安全防護攔截（例如禁止覆寫系統碟、來源與目標相同等）
    SafetyBlocked(String),
    /// MBR / GPT 分割表解析失敗或結構損壞
    PartitionTableError(String),
    /// 使用者主動中止作業
    Cancelled,
    /// 對烤完成後的 xxHash3 完整性校驗不一致
    VerificationMismatch { expected: u64, actual: u64 },
    /// 權限不足（通常需要系統管理員權限）
    AccessDenied(String),
    /// 平台或功能目前不支援
    Unsupported(String),
}

impl fmt::Display for CloneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IoError { context, source } => {
                write!(f, "磁碟 I/O 錯誤（{}）：{}", context, source)
            }
            Self::InvalidParameter(msg) => write!(f, "參數無效：{}", msg),
            Self::SafetyBlocked(msg) => write!(f, "安全防護已攔截：{}", msg),
            Self::PartitionTableError(msg) => write!(f, "分割表錯誤：{}", msg),
            Self::Cancelled => write!(f, "作業已由使用者安全中止。"),
            Self::VerificationMismatch { expected, actual } => write!(
                f,
                "資料校驗失敗！來源 xxHash3=0x{:016X}，目標 xxHash3=0x{:016X}，請檢查連接線材或硬碟健康狀態。",
                expected, actual
            ),
            Self::AccessDenied(msg) => write!(f, "權限不足：{}", msg),
            Self::Unsupported(msg) => write!(f, "目前不支援：{}", msg),
        }
    }
}

impl std::error::Error for CloneError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::IoError { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl CloneError {
    /// 以繁體中文脈絡包裝 `std::io::Error`。
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::IoError {
            context: context.into(),
            source,
        }
    }
}
