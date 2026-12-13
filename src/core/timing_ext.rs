//! Timing state of the CPU models that is internal to the crate.
//!
//! The public timing state of [`CpuCore`](crate::core::cpu::CpuCore) keeps
//! its shape; what a timing model adds is here, in `CpuCore::timing_ext`.
//! It is serialized with the CPU: it changes future cycle counts.

/// Internal timing state, one field for each model.
#[derive(Default, Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub(crate) struct TimingExt {
    /// 68020 and 68030: the data accesses of the current instruction, as the
    /// host reports them.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) data_stall: super::memory::DataStall,
    /// 68020 and 68030: clocks the last write still holds the bus.
    pub(crate) write_held: i32,
    /// 68060: the FPU, the extension words, the register stalls, the fetch
    /// and the stores; next to the public `CpuCore::oep060`.
    pub(crate) oep060: crate::core::timing_060::Pipeline060,
}
