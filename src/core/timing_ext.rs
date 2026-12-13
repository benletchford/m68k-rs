//! Timing state of the per-model pipeline models that is private to the
//! crate. [`CpuCore`](super::cpu::CpuCore) holds it in one field, so the
//! public timing structs such as
//! [`Oep060Timing`](super::timing_060::Oep060Timing) keep their fields.

use super::timing_040::Pipeline040;
use super::timing_060::Pipeline060;

/// The words behind the operation word that decide clocks, recorded while
/// the instruction executes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct InsnWords {
    /// Index extension words, source operand first.
    pub(crate) index: [u16; 2],
    /// How many of them there are.
    pub(crate) indexes: u8,
    /// The instruction's own extension word: the list of a MOVEM, the
    /// control register of a MOVEC, whether a branch goes backward (1),
    /// the registers of a long multiply or divide, the operation of an FPU
    /// instruction.
    pub(crate) operand: u16,
    /// A bit field in memory spans a long-word boundary.
    pub(crate) crosses_long: bool,
    /// 68030: the tail of the instruction before this one.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) tail: i32,
}

impl InsnWords {
    /// Record an index extension word.
    #[inline]
    pub(crate) fn index(&mut self, word: u16) {
        if let Some(slot) = self.index.get_mut(usize::from(self.indexes)) {
            *slot = word;
            self.indexes += 1;
        }
    }

    /// The recorded index extension words, source operand first.
    #[inline]
    pub(crate) fn indexes(&self) -> impl Iterator<Item = u16> + '_ {
        self.index[..usize::from(self.indexes)].iter().copied()
    }
}

/// Timing state that is not part of the public API (serialized: it changes
/// future cycle counts).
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
    /// Pipeline of the 68040.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) pipeline_040: Pipeline040,
    /// 68020, 68030, 68040 and 68060: extension words of the executing
    /// instruction.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) words: InsnWords,
    /// 68030: the tail of the previous instruction, which the head of the
    /// next one overlaps (MC68030UM 11.3.2).
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) overlap_tail: i32,
    /// 68060: the FPU, the register stalls, the fetch and the loads and
    /// stores; next to the public `CpuCore::oep060`.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) oep060: Pipeline060,
}

impl TimingExt {
    /// Forget the words, and the 68060 loads and stores, of the last
    /// instruction. The 68030 overlap of the previous instruction becomes
    /// the tail of this one.
    #[inline]
    pub(crate) fn begin_instruction(&mut self) {
        self.words = InsnWords {
            tail: std::mem::take(&mut self.overlap_tail),
            ..InsnWords::default()
        };
        self.oep060.begin_instruction();
    }

    /// Discard the overlap with the previous instruction at a pipeline
    /// break (reset, exception, change of execution engine).
    #[inline]
    pub(crate) fn break_pipeline(&mut self) {
        self.overlap_tail = 0;
    }
}

#[cfg(all(test, feature = "serde"))]
mod tests {
    use super::TimingExt;

    #[test]
    fn a_save_without_the_68030_tail_restores() {
        // A save from before the 68030 overlap has extension words without
        // a tail and no overlap.
        let ext: TimingExt = serde_json::from_str(
            r#"{"words":{"index":[1,2],"indexes":2,"operand":32,"crosses_long":true}}"#,
        )
        .expect("restore");
        assert_eq!(ext.words.index, [1, 2]);
        assert_eq!(ext.words.indexes, 2);
        assert_eq!(ext.words.operand, 32);
        assert!(ext.words.crosses_long);
        assert_eq!(ext.words.tail, 0);
        assert_eq!(ext.overlap_tail, 0);
    }
}
