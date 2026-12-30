//! `SXPC(三鈊電腦) FastHddClone (Zh-Tw)` 核心函式庫。

pub mod branding;
pub mod disk;
pub mod engine;
pub mod error;
pub mod fs;
pub mod partition;
pub mod simd;
pub mod text_zhtw;
pub mod winpe;

pub use branding::{
    reconstruct_brand_title, verify_brand_integrity, version_badge, APP_FULL_TITLE, APP_NAME,
    COMPANY_CODE, COMPANY_FULL, COMPANY_ZH, COPYRIGHT, REPO_URL, TAGLINE, VERSION,
};
pub use error::CloneError;
