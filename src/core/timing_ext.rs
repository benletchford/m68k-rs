//! Timing state of the CPU models that is not public API.
//!
//! [`Oep060Timing`](super::timing_060::Oep060Timing) has public fields that
//! hosts construct, so the state of the other models is kept here instead.

/// Timing state that is internal to the crate.
#[derive(Default, Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct TimingExt {
    /// 68020 and 68030: the data accesses of the current instruction, as the
    /// host reports them.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) data_stall: super::memory::DataStall,
    /// 68020 and 68030: clocks the last write still holds the bus.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) write_held: i32,
}
