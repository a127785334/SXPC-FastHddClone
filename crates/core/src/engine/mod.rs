//! 極速對烤引擎與安全防護層。

pub mod clone_1to1;
pub mod ring_buffer;
pub mod safety;
pub mod smart_clone;
pub mod vss_hot_clone;
#[cfg(windows)]
pub mod windows_boot;

pub use clone_1to1::{
    clone_1to1, BadSectorPolicy, CloneOptions, ClonePhase, CloneProgress, CloneReport,
};
pub use ring_buffer::AlignedBuffer;
pub use safety::{validate_clone_safety, SafetySummary};
pub use smart_clone::{
    execute_smart_clone, plan_smart_clone, PartitionTransferPlan, SmartCloneMode,
    SmartCloneOptions, SmartClonePlan, SmartCloneProgress, SmartCloneReport,
};
pub use vss_hot_clone::{VssSessionSummary, VssSnapshotEntry};
