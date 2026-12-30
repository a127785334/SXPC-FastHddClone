//! 極速對烤引擎與安全防護層。

pub mod clone_1to1;
pub mod ring_buffer;
pub mod safety;

pub use clone_1to1::{
    clone_1to1, BadSectorPolicy, CloneOptions, ClonePhase, CloneProgress, CloneReport,
};
pub use ring_buffer::AlignedBuffer;
pub use safety::{validate_clone_safety, SafetySummary};
