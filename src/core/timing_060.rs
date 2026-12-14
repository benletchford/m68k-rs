//! 68060 instruction timing from the MC68060 User's Manual, section 10.
//!
//! Every clock count here is a figure of the manual's tables 10-5 to 10-25
//! for the case the tables assume: instruction and operand are in the
//! caches and aligned, and memory latency is billed by the host bus at
//! access time.  `info_060x` holds what the operation word decides (the
//! dispatch class of tables 10-2 to 10-4 and the clocks); the words that
//! follow it are recorded by the handlers in `InsnWords` and add the rest
//! (the full index format, the register count of a MOVEM, the operation of
//! an FPU instruction).  Where the manual gives a maximum ("<="), the
//! maximum is used.  `tests/manual_timing_tests.rs` runs each row of the
//! tables through the core.
//!
//! The encoding and the state of this model are internal to the crate: the
//! state is in `CpuCore::timing_ext`, next to [`Oep060Timing`].  The public
//! classifier of the earlier model ([`Info060`], [`classify_060_opcode`],
//! [`info_060`], [`reg_masks_060`]) stays as it was, in `compat`.

use super::cpu::CpuCore;
use std::sync::OnceLock;

mod compat;
pub use compat::{
    CYC_060_BRANCH_NOT_TAKEN, CYC_060_BRANCH_TAKEN, CYC_060_DBCC_EXPIRED, CYC_060_DBCC_TAKEN,
    CYC_060_FLOW_MIN, CYC_060_MISPREDICT, F_BRANCH, F_DBCC, F_DEFINES_CCR, F_EA_INDEXED,
    F_READS_MEM, F_UNCLASSIFIED, F_USES_CCR_LATE, F_VARIABLE, F_WRITES_MEM, Info060,
    classify_060_opcode, info_060, reg_masks_060,
};

/// Dispatch classes of tables 10-2 to 10-4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OepClass {
    /// May execute in either pipeline.
    PoepSoep = 0,
    /// Occupies the pOEP; nothing dispatches to the sOEP with it.
    PoepOnly = 1,
    /// More than one clock in the pOEP; a partner may join the last one.
    PoepUntilLast = 2,
    /// Must execute in the pOEP, but a pOEP|sOEP successor may join it.
    PoepButAllowsSoep = 3,
}

/// What the operation word decides: class(2) | clocks(10) | flags. The
/// encoding of this model, internal to the crate: the public [`Info060`]
/// is that of the earlier model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Info060x(pub(crate) u32);

const CLOCKS_SHIFT: u32 = 2;
const CLOCKS_MASK: u32 = 0x3FF;

/// Bcc, BRA, BSR, DBcc: table 10-17.
const X_BRANCH: u32 = 1 << 12;
/// DBcc.
const X_DBCC: u32 = 1 << 13;
/// JMP or JSR to an address the operation and extension words name, which
/// the branch cache predicts: table 10-18.
const X_JUMP: u32 = 1 << 14;
/// MOVEM: one clock for each register on top of the clocks.
const X_MOVEM: u32 = 1 << 15;
/// A bit field in memory: table 10-16 has a second row for five bytes.
const X_BITFIELD: u32 = 1 << 16;
/// MOVEC: the clocks depend on the control register.
const X_MOVEC: u32 = 1 << 17;
/// A general FPU instruction: table 10-25.
const X_FPU: u32 = 1 << 18;
/// FBcc: table 10-17.
const X_FBCC: u32 = 1 << 19;
/// Reads or writes a memory operand.
const X_MEMORY: u32 = 1 << 20;
/// An addressing mode the sOEP does not have (dispatch test 3).
const X_PC_RELATIVE: u32 = 1 << 21;
/// The manual has no figure: a quarter of the 68000's clocks.
const X_UNLISTED: u32 = 1 << 22;

impl Info060x {
    const fn new(class: OepClass, clocks: u32, flags: u32) -> Self {
        Self(class as u32 | clocks << CLOCKS_SHIFT | flags)
    }

    /// The dispatch class.
    pub(crate) fn class(self) -> OepClass {
        match self.0 & 3 {
            0 => OepClass::PoepSoep,
            1 => OepClass::PoepOnly,
            2 => OepClass::PoepUntilLast,
            _ => OepClass::PoepButAllowsSoep,
        }
    }

    /// Clocks in the pOEP, before what the extension words add.
    pub(crate) fn cycles(self) -> i32 {
        (self.0 >> CLOCKS_SHIFT & CLOCKS_MASK) as i32
    }

    /// Whether `flag` is set.
    pub(crate) fn has(self, flag: u32) -> bool {
        self.0 & flag != 0
    }
}

/// The 68060's 256-entry branch cache, modeled as a direct-mapped table of
/// branch PCs which predicts the direction of the last time. Measured on a
/// 68060: a loop that is left and entered again mispredicts twice, at its
/// end and at the first branch back, and a backward branch which is never
/// taken does so once. Entries record the privilege mode at allocation so
/// CACR.CUBC can clear only user entries. The cache changes cycle counts
/// and cycle counts change chipset interleaving, so it is serialized with
/// the rest of the CPU.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BranchCache060 {
    /// Full branch PC per slot (the tag).
    tags: Vec<u32>,
    /// Valid, allocated in user mode, taken the last time.
    state: Vec<u8>,
}

const BC_VALID: u8 = 1 << 2;
const BC_USER: u8 = 1 << 3;
const BC_TAKEN: u8 = 1;

impl Default for BranchCache060 {
    fn default() -> Self {
        Self {
            tags: vec![0; 256],
            state: vec![0; 256],
        }
    }
}

impl BranchCache060 {
    #[inline]
    fn slot(pc: u32) -> usize {
        ((pc >> 1) & 0xFF) as usize
    }

    /// Invalidate every branch-cache entry (CACR.CABC).
    pub fn clear_all(&mut self) {
        self.state.iter_mut().for_each(|s| *s = 0);
    }

    /// CACR.CUBC: clear only entries allocated in user mode.
    pub fn clear_user(&mut self) {
        for s in self.state.iter_mut() {
            if *s & BC_USER != 0 {
                *s = 0;
            }
        }
    }

    /// Prediction for the branch at `pc`: Some(taken?) on a hit, None on a
    /// miss.
    fn predict(&self, pc: u32) -> Option<bool> {
        let i = Self::slot(pc);
        if self.state[i] & BC_VALID != 0 && self.tags[i] == pc {
            Some(self.state[i] & BC_TAKEN != 0)
        } else {
            None
        }
    }

    /// Record an executed branch. A miss that falls through allocates only
    /// when its direction predicted it as taken.
    fn update(&mut self, pc: u32, taken: bool, mispredicted: bool, user: bool) {
        let i = Self::slot(pc);
        let hit = self.state[i] & BC_VALID != 0 && self.tags[i] == pc;
        if hit {
            self.state[i] = (self.state[i] & !BC_TAKEN) | u8::from(taken);
        } else if taken || mispredicted {
            self.tags[i] = pc;
            self.state[i] = BC_VALID | if user { BC_USER } else { 0 } | u8::from(taken);
        }
    }
}

/// The words behind the operation word that decide clocks, recorded while
/// the instruction executes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct InsnWords {
    /// Index extension words, source operand first.
    pub index: [u16; 2],
    /// How many of them there are.
    pub indexes: u8,
    /// The instruction's own extension word: the list of a MOVEM, the
    /// control register of a MOVEC, whether a branch goes backward (1), the registers of a long multiply or
    /// divide, the operation of an FPU instruction.
    pub operand: u16,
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

    fn indexes(&self) -> impl Iterator<Item = u16> + '_ {
        self.index[..usize::from(self.indexes)].iter().copied()
    }

    /// Table 10-5: the full format takes one clock and a memory indirect
    /// address two more; every other addressing mode is free.
    fn ea_clocks(&self) -> i32 {
        self.indexes()
            .filter(|w| w & 0x0100 != 0)
            .map(|w| if w & 7 != 0 { 3 } else { 1 })
            .sum()
    }
}

/// An instruction resident in the pOEP with its sOEP slot still open,
/// waiting for the next instruction to try the dispatch test. The public
/// shape of the earlier model: [`Oep060Timing::pending_head`] is `Some`
/// while a slot is open, and the 68060 model keeps the details in
/// `Head060`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PendingHead060 {
    /// Registers the head writes (D0-D7 = bits 0-7, A0-A7 = 8-15).
    pub def_mask: u16,
    /// The head defines the CCR (late CCR consumers cannot pair behind it).
    pub defines_ccr: bool,
    /// The head has a memory operand (v1: at most one per pair).
    pub accessed_mem: bool,
    /// The head's opcode fetch hit the instruction cache.
    pub head_cached: bool,
}

/// The instruction in the pOEP whose sOEP slot is still open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct Head060 {
    /// Execute_result: registers the integer execute engine writes
    /// (D0-D7 = bits 0-7, A0-A7 = 8-15).
    pub execute_result: u16,
    /// Address_result: registers the address generation unit writes.
    pub address_result: u16,
    /// A "move long to register", whose result the sOEP can use.
    pub long_move: bool,
    /// The execute result is a long word.
    pub long_result: bool,
    /// It has a memory operand.
    pub memory: bool,
    /// Its fetch hit the instruction cache.
    pub cached: bool,
}

/// When a register can be used in an address without a stall (10.2, 3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct RegisterUse060 {
    /// Clock at which the instruction that wrote it was complete.
    written: u32,
    /// Stall of an address that uses it as the base right behind.
    base: u8,
    /// As an index, long and scaled by 1 or 4.
    index: u8,
    /// As an index, a word or scaled by 2 or 8.
    slow_index: u8,
    /// As an operand (only EXG is late: measured on a 68060).
    operand: u8,
}

/// The instruction fetch pipeline: it delivers four bytes a clock into a
/// buffer of 96 bytes, along the predicted path. The tables assume that the
/// words of an instruction are always there (10.2, 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct Fetch060 {
    /// Clock at which the last four bytes were there.
    ready: u32,
    /// The address behind them, unless the stream starts again.
    next: Option<u32>,
}

impl Default for Fetch060 {
    /// A full buffer.
    fn default() -> Self {
        Self {
            ready: 0u32.wrapping_sub(Self::BUFFER),
            next: None,
        }
    }
}

impl Fetch060 {
    /// Clocks that the fetch can run ahead of the execution.
    const BUFFER: u32 = 24;

    /// How many clocks after `clock` the words of an instruction from
    /// `start` to `end` are there; negative when they wait in the buffer.
    /// `miss` clocks are for the instruction cache.
    fn wait(&mut self, clock: u32, start: u32, end: u32, miss: u32) -> i32 {
        let next = self
            .next
            .filter(|n| n.wrapping_sub(start) <= 4)
            .unwrap_or(start);
        let missing = (end.wrapping_sub(next) as i32).max(0) as u32;
        let count = missing.div_ceil(4);
        if (self.ready.wrapping_sub(clock) as i32) < -(Self::BUFFER as i32) {
            self.ready = clock.wrapping_sub(Self::BUFFER);
        }
        self.ready = self.ready.wrapping_add(count).wrapping_add(miss);
        self.next = Some(next.wrapping_add(4 * count));
        self.ready.wrapping_sub(clock) as i32
    }

    /// The buffer is empty, and the first four bytes are there at `clock`.
    fn restart(&mut self, clock: u32) {
        self.ready = clock.wrapping_sub(1);
        self.next = None;
    }

    /// The stream continues at the target of a predicted branch.
    fn redirect(&mut self) {
        self.next = None;
    }
}

/// A data access of the executing instruction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct Access060 {
    address: u32,
    pub(crate) bytes: u8,
    /// Clock of a store.
    clock: u32,
    /// A store of an instruction that read the operand first.
    modified: bool,
    /// A floating-point operand.
    float: bool,
}

impl Access060 {
    /// A store of more than one transfer is one access.
    pub(crate) fn add(&mut self, address: u32, bytes: u8) {
        if self.bytes != 0 && address == self.address.wrapping_add(u32::from(self.bytes)) {
            self.bytes = self.bytes.saturating_add(bytes);
        } else if self.bytes != 0 && address.wrapping_add(u32::from(bytes)) == self.address {
            *self = Self::new(address, self.bytes.saturating_add(bytes)); // MOVEM to -(An)
        } else {
            *self = Self::new(address, bytes);
        }
    }

    /// Only the first operand of a load counts, with all its transfers.
    pub(crate) fn extend(&mut self, address: u32, bytes: u8) {
        if self.bytes == 0 || address == self.address.wrapping_add(u32::from(self.bytes)) {
            self.add(address, bytes);
        }
    }

    pub(crate) fn new(address: u32, bytes: u8) -> Self {
        Self {
            address,
            bytes,
            ..Self::default()
        }
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.bytes != 0
            && other.bytes != 0
            && (self.address.wrapping_sub(other.address) < u32::from(other.bytes)
                || other.address.wrapping_sub(self.address) < u32::from(self.bytes))
    }
}

/// 68060 pipeline timing state carried on the CPU (serialized: it changes
/// future cycle counts, and cycle counts change chipset interleaving). The
/// rest of the state of the 68060 model is internal to the crate
/// (`Pipeline060` in `CpuCore::timing_ext`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Oep060Timing {
    /// Direct-mapped 68060 branch-prediction cache.
    pub branch_cache: BranchCache060,
    /// Retrospective pairing: the previous instruction, when it left an
    /// sOEP slot open. None after any pipeline break.
    pub pending_head: Option<PendingHead060>,
}

/// The state of the 68060 model that is not in [`Oep060Timing`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub(crate) struct Pipeline060 {
    /// Clocks the FPU still needs for the operation it is executing. The
    /// instructions that follow run meanwhile; the next floating-point
    /// instruction waits for it.
    pub(crate) fpu_busy: i32,
    /// Extension words of the executing instruction.
    pub(crate) words: InsnWords,
    /// The instruction whose sOEP slot is open, while
    /// [`Oep060Timing::pending_head`] is `Some`.
    head: Head060,
    /// Clocks of the integer pipeline, for the register stalls.
    clock: u32,
    registers: [RegisterUse060; 16],
    /// Instruction fetch pipeline.
    fetch: Fetch060,
    /// The first load and the last store of the executing instruction.
    pub(crate) load: Access060,
    pub(crate) store: Access060,
    /// The last stores, which a load of the same bytes waits for.
    stores: [Access060; 4],
    /// Every other reload behind a store of the same size takes a clock more.
    reload: bool,
    /// Clocks of the instruction cache for the executing instruction.
    #[cfg_attr(feature = "serde", serde(skip))]
    fetch_stall: u32,
    /// The previous instruction was a branch that took no clock.
    folded: bool,
}

impl Pipeline060 {
    /// Forget the words of the last instruction.
    #[inline]
    pub(crate) fn begin_instruction(&mut self) {
        // This runs for each instruction: the rest is unused while these are 0.
        self.words.indexes = 0;
        self.words.operand = 0;
        self.load.bytes = 0;
        self.store.bytes = 0;
    }
}

/// Table 10-25: clocks for a general floating-point instruction, from the
/// operation word and the first extension word: the clocks of the operand
/// transfer and those of the operation. Their sum less one is the table's
/// figure. The full index format adds the clocks of table 10-5.
///
/// `None` for what the table does not list: packed decimal and the
/// instructions the 68060 traps.
pub fn fpu_cycles_060(opcode: u16, w2: u16) -> Option<(i32, i32)> {
    if opcode & 0xFFC0 != 0xF200 {
        return None;
    }
    let (mode, reg) = ((opcode >> 3) & 7, opcode & 7);
    let opmode = w2 & 0x7F;
    // 0: address register, d16 and (d16,PC); 1: index and absolute.
    let simple = matches!((mode, reg), (2..=5, _) | (7, 2));
    let ea = i32::from(!simple);
    let data_register = mode == 0;
    let immediate = mode == 7 && reg == 4;
    let operation = || {
        Some(match opmode {
            0x00 | 0x40 | 0x44 => 1,         // FMOVE, FSMOVE, FDMOVE
            0x01 | 0x03 => 3,                // FINT, FINTRZ
            0x04 | 0x41 | 0x45 => 68,        // FSQRT
            0x18 | 0x58 | 0x5C => 1,         // FABS
            0x1A | 0x5A | 0x5E => 1,         // FNEG
            0x20 | 0x60 | 0x64 | 0x24 => 37, // FDIV, FSGLDIV
            0x22 | 0x62 | 0x66 => 3,         // FADD
            0x23 | 0x63 | 0x67 | 0x27 => 3,  // FMUL, FSGLMUL
            0x28 | 0x68 | 0x6C => 3,         // FSUB
            0x38 | 0x3A => 1,                // FCMP, FTST
            _ => return None,
        })
    };
    // Bits 12-10 of an <ea> operand: 0 long, 1 single, 2 extended, 3
    // packed, 4 word, 5 double, 6 byte (notes 2 and 3 of the table).
    let format = || match (w2 >> 10) & 7 {
        0 | 4 | 6 => Some(3),
        1 | 5 => Some(0),
        2 => Some(2),
        _ => None,
    };
    match w2 >> 13 {
        0 => Some((1, operation()?)),
        2 => {
            let operand = match opmode {
                // FINT and FINTRZ have their own columns.
                0x01 | 0x03 => i32::from(data_register),
                _ if data_register => 2,
                0x00 | 0x40 | 0x44 | 0x3A | 0x28 | 0x68 | 0x6C if immediate => 0,
                _ => ea,
            };
            let double_immediate = i32::from(immediate && (w2 >> 10) & 7 == 5);
            Some((1 + operand + format()? + double_immediate, operation()?))
        }
        3 => Some((1 + if data_register { 2 } else { ea } + format()?, 1)),
        // FMOVE and FMOVEM of the control registers.
        4 if (w2 >> 10 & 7).count_ones() > 1 => Some((7 + ea, 1)),
        5 if (w2 >> 10 & 7).count_ones() > 1 => Some((5 + ea, 1)),
        4 => Some((6 + if data_register { 2 } else { ea }, 1)),
        5 => Some((2 + if data_register { 2 } else { ea }, 1)),
        // FMOVEM: three clocks for each register.
        6 | 7 => Some((1 + ea + 3 * (w2 & 0xFF).count_ones() as i32, 1)),
        _ => None,
    }
}

/// An `<ea>` field: not a register and not an immediate.
const fn is_memory(mode: u16, reg: u16) -> bool {
    mode >= 2 && !(mode == 7 && reg == 4)
}

/// (An), (An)+, -(An), (d16,An), (d16,PC) and registers: the modes without
/// the extra clock of the notes to tables 10-9 and 10-11.
const fn is_simple(mode: u16, reg: u16) -> bool {
    mode <= 5 || (mode == 7 && (reg == 2 || reg == 4))
}

const fn ea_flags(mode: u16, reg: u16) -> u32 {
    let mut flags = 0;
    if is_memory(mode, reg) {
        flags |= X_MEMORY;
    }
    if mode == 7 && (reg == 2 || reg == 3) {
        flags |= X_PC_RELATIVE;
    }
    flags
}

/// Classify one operation word, in the order of
/// `decode::dispatch_instruction`.
fn classify_060x(op: u16) -> Info060x {
    use OepClass::{PoepButAllowsSoep, PoepOnly, PoepSoep, PoepUntilLast};
    let mode = (op >> 3) & 7;
    let reg = op & 7;
    let size = (op >> 6) & 3;
    let ea = ea_flags(mode, reg);
    let memory = is_memory(mode, reg);
    let complex = !is_simple(mode, reg) as u32;
    // Note 3 of table 10-9 does not except an immediate operand.
    let long_operand = complex | (mode == 7 && reg == 4) as u32;
    let standard = Info060x::new(PoepSoep, 1, ea);
    // Register form, memory form: table 10-21.
    let multiprecision = Info060x::new(
        PoepOnly,
        if mode == 0 { 1 } else { 2 },
        if mode == 0 { 0 } else { X_MEMORY },
    );
    let unlisted = Info060x::new(PoepOnly, 1, X_UNLISTED);
    // Table 10-10 and the static half of 10-15: an immediate and a memory
    // operand with extension words of its own take two clocks.
    let immediate = match mode {
        0..=4 => Info060x::new(PoepSoep, 1, ea),
        _ => Info060x::new(PoepUntilLast, 2, ea),
    };
    match op >> 12 {
        0x0 => {
            if op & 0x0138 == 0x0108 {
                unlisted // MOVEP: not implemented
            } else if op & 0x0100 != 0 {
                Info060x::new(PoepOnly, 1, ea) // Bit operations with Dn
            } else if op & 0x0F00 == 0x0800 {
                immediate // Bit operations with an immediate
            } else if op & 0x0F00 == 0x0E00 && size != 3 {
                Info060x::new(PoepOnly, 1 + (mode > 5) as u32, ea) // MOVES
            } else if op & 0x09C0 == 0x08C0 {
                Info060x::new(PoepOnly, 19 + complex, ea) // CAS
            } else if size == 3 {
                unlisted // CMP2, CHK2: not implemented
            } else if mode == 7 && reg == 4 {
                // ORI, ANDI, EORI to CCR and SR.
                let to_sr = if op & 0x0F00 == 0 { 5 } else { 12 };
                Info060x::new(PoepOnly, if size == 0 { 1 } else { to_sr }, 0)
            } else {
                immediate
            }
        }
        // MOVE: tables 10-6 and 10-7.
        0x1..=0x3 => {
            let (dst_mode, dst_reg) = ((op >> 6) & 7, (op >> 9) & 7);
            let to_memory = is_memory(dst_mode, dst_reg);
            let flags = ea | ea_flags(dst_mode, dst_reg);
            if !to_memory || mode <= 1 {
                Info060x::new(PoepSoep, 1, flags)
            } else if memory || dst_mode >= 5 {
                Info060x::new(PoepUntilLast, 2, flags)
            } else {
                Info060x::new(PoepUntilLast, 1, flags)
            }
        }
        0x4 => match op & 0x0FC0 {
            0x00C0 | 0x02C0 => Info060x::new(PoepOnly, 1, ea), // from SR, CCR
            0x04C0 => standard,                                // to CCR
            0x06C0 => Info060x::new(PoepOnly, 12, ea),         // to SR
            0x0800 if mode == 1 => Info060x::new(PoepUntilLast, 2, X_MEMORY), // LINK.L
            0x0800 => Info060x::new(PoepOnly, 1, ea),          // NBCD
            0x0840 if mode == 0 => Info060x::new(PoepOnly, 1, 0), // SWAP
            0x0840 if mode == 1 => unlisted,                   // BKPT
            // PEA: an index or displacement costs a clock with An, the
            // index alone with the PC, where the full format has it
            // included (table 10-20).
            0x0840 => Info060x::new(
                PoepOnly,
                1 + matches!((mode, reg), (5 | 6, _) | (7, 3)) as u32,
                X_MEMORY,
            ),
            0x0880 | 0x08C0 | 0x09C0 if mode == 0 => standard, // EXT, EXTB
            0x0880 | 0x08C0 | 0x0C80 | 0x0CC0 => Info060x::new(PoepOnly, complex, ea | X_MOVEM),
            0x0AC0 => Info060x::new(PoepOnly, if memory { 17 } else { 1 }, ea), // TAS
            0x0C00 => Info060x::new(PoepOnly, 2 + long_operand, ea),            // MULU.L, MULS.L
            0x0C40 => Info060x::new(PoepOnly, 38 + long_operand, ea),           // DIVU.L, DIVS.L
            0x0E40 => match op & 0x3F {
                0x00..=0x0F => unlisted,                                  // TRAP
                0x10..=0x17 => Info060x::new(PoepUntilLast, 2, X_MEMORY), // LINK.W
                0x18..=0x1F => Info060x::new(PoepOnly, 1, X_MEMORY),      // UNLK
                0x20..=0x27 => Info060x::new(PoepOnly, 2, 0),             // MOVE to USP
                0x28..=0x2F => Info060x::new(PoepOnly, 1, 0),             // MOVE from USP
                0x30 => Info060x::new(PoepOnly, 520, 0),                  // RESET
                0x31 => Info060x::new(PoepOnly, 9, 0),                    // NOP
                0x32 => Info060x::new(PoepOnly, 8, 0),                    // STOP
                0x33 => Info060x::new(PoepOnly, 17, X_MEMORY),            // RTE
                0x34 | 0x35 => Info060x::new(PoepOnly, 7, X_MEMORY),      // RTD, RTS
                0x36 => Info060x::new(PoepOnly, 1, 0),                    // TRAPV
                0x37 => Info060x::new(PoepOnly, 8, X_MEMORY),             // RTR
                0x3A | 0x3B => Info060x::new(PoepOnly, 11, X_MOVEC),
                _ => unlisted,
            },
            // JSR, JMP: (d16,PC) and the absolute modes are predicted.
            0x0E80 | 0x0EC0 => {
                let flags = if op & 0x40 == 0 { X_MEMORY } else { 0 };
                if mode == 7 && reg <= 2 {
                    Info060x::new(PoepOnly, 3, flags | X_JUMP)
                } else {
                    Info060x::new(PoepOnly, 5, flags)
                }
            }
            _ if op & 0x01C0 == 0x01C0 => Info060x::new(PoepSoep, 1, ea & !X_MEMORY), // LEA
            _ if op & 0x0140 == 0x0100 => Info060x::new(PoepOnly, 2, ea),             // CHK
            _ if op & 0x0F00 == 0 => Info060x::new(PoepOnly, 1, ea),                  // NEGX
            _ => standard, // CLR, NEG, NOT, TST
        },
        0x5 => {
            if size != 3 {
                standard // ADDQ, SUBQ
            } else if mode == 1 {
                Info060x::new(PoepOnly, 3, X_BRANCH | X_DBCC)
            } else if mode == 7 && (2..=4).contains(&reg) {
                // TRAPF pairs, the other TRAPcc do not.
                let class = if op & 0x0F00 == 0x0100 {
                    PoepSoep
                } else {
                    PoepOnly
                };
                Info060x::new(class, 1, 0)
            } else {
                Info060x::new(PoepButAllowsSoep, 1, ea) // Scc
            }
        }
        0x6 => Info060x::new(PoepOnly, 3, X_BRANCH),
        0x7 => standard,                                     // MOVEQ
        0x8 if size == 3 => Info060x::new(PoepOnly, 22, ea), // DIVU.W, DIVS.W
        0x8 if op & 0x01F0 == 0x0100 => multiprecision,      // SBCD
        // PACK, UNPK
        0x8 if op & 0x01B0 == 0x0100 || op & 0x01F0 == 0x0180 => {
            Info060x::new(PoepOnly, 2, if mode == 0 { 0 } else { X_MEMORY })
        }
        // ADDX, SUBX
        0x9 | 0xD if size != 3 && op & 0x0130 == 0x0100 => multiprecision,
        // ADDA, SUBA, CMPA: one more when the source steps the same An.
        0x9 | 0xB | 0xD if size == 3 => {
            let same = matches!(mode, 3 | 4) && reg == (op >> 9) & 7;
            Info060x::new(PoepSoep, 1 + same as u32, ea)
        }
        // CMPM
        0xB if op & 0x0138 == 0x0108 => Info060x::new(PoepUntilLast, 2, X_MEMORY),
        0xC if size == 3 => Info060x::new(PoepOnly, 2, ea), // MULU.W, MULS.W
        0xC if op & 0x01F0 == 0x0100 => multiprecision,     // ABCD
        0xC if matches!(op & 0x01F8, 0x0140 | 0x0148 | 0x0188) => Info060x::new(PoepOnly, 1, 0), // EXG
        0x8..=0x9 | 0xB..=0xD => standard,
        0xE if op & 0x08C0 == 0x08C0 => {
            // Bit fields, table 10-16: fewer than five bytes.
            let clocks = match (op >> 8) & 7 {
                2 | 4 | 6 => 8, // BFCHG, BFCLR, BFSET
                5 => 9,         // BFFFO
                _ => 6,         // BFTST, BFEXTU, BFEXTS, BFINS
            };
            Info060x::new(PoepOnly, clocks + complex, ea | X_BITFIELD)
        }
        0xE => {
            // Shifts and rotates; the ones through X are pOEP-only.
            let kind = if size == 3 { op >> 9 } else { op >> 3 } & 3;
            let class = if kind == 2 { PoepOnly } else { PoepSoep };
            Info060x::new(class, 1, if size == 3 { ea } else { 0 })
        }
        0xF => match op & 0x0FC0 {
            0x0200 => Info060x::new(PoepButAllowsSoep, 1, ea | X_FPU),
            0x0280 | 0x02C0 => Info060x::new(PoepOnly, 2, X_FBCC),
            0x0300 => Info060x::new(PoepOnly, 3, ea), // FSAVE
            0x0340 => Info060x::new(PoepOnly, 6, ea), // FRESTORE
            // CINVL, CINVP, CINVA and CPUSHL; CPUSHP and CPUSHA depend on
            // the number of modified lines.
            0x0400..=0x04C0 => match (op & 0x20 != 0, (op >> 3) & 3) {
                (false, 1) => Info060x::new(PoepOnly, 18, 0),
                (false, 2) => Info060x::new(PoepOnly, 274, 0),
                (false, 3) => Info060x::new(PoepOnly, 17, 0),
                (true, 1) => Info060x::new(PoepOnly, 26, 0),
                _ => unlisted,
            },
            0x0500 => Info060x::new(PoepOnly, if mode >= 2 { 33 } else { 18 }, 0), // PFLUSH
            0x0580 | 0x05C0 => Info060x::new(PoepOnly, 15, 0),                     // PLPA
            0x0600 => Info060x::new(PoepOnly, 18, X_MEMORY),                       // MOVE16
            0x0800 => Info060x::new(PoepOnly, 15, X_MEMORY),                       // LPSTOP
            _ => unlisted,
        },
        _ => unlisted,
    }
}

/// The 64K classification table, built once per process. Pure function of
/// the opcode word; never serialized.
fn info_table() -> &'static [u32; 0x10000] {
    static TABLE: OnceLock<Box<[u32; 0x10000]>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let table: Vec<u32> = (0..=u16::MAX).map(|op| classify_060x(op).0).collect();
        table.into_boxed_slice().try_into().unwrap()
    })
}

/// Look up the timing entry of an operation word.
#[inline]
pub(crate) fn info_060x(op: u16) -> Info060x {
    Info060x(info_table()[op as usize])
}

/// The resources of 10.1: which registers an instruction uses in which part
/// of the pipeline (D0-D7 = bits 0-7, A0-A7 = bits 8-15).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Resources {
    /// Base registers of the address generation unit.
    base: u16,
    /// A and B inputs of the execute engine.
    data: u16,
    execute_result: u16,
    address_result: u16,
    /// MOVE.L or MOVEA.L to a register.
    long_move: bool,
    long_result: bool,
    /// MOVE.L of a register to memory, and the register.
    stores: u16,
    /// The execute result can be the base of an address right away: the
    /// list in 10.2, 3, and measured on a 68060 also a MOVE.L between
    /// registers, ADDQ and SUBQ.
    base_free: bool,
    /// Or a long index scaled by 1 or 4: the same, and ADD.L and SUB.L
    /// without a memory operand.
    index_free: bool,
    /// EXG.
    exchange: bool,
    /// An address register loaded from memory: one clock of stall.
    loads_address: bool,
}

fn resources(op: u16, words: &InsnWords) -> Resources {
    let mode = (op >> 3) & 7;
    let reg = op & 7;
    let high = (op >> 9) & 7;
    let size = (op >> 6) & 3;
    let dn = |r: u16| 1u16 << r;
    let an = |r: u16| 1u16 << (8 + r);
    let mut r = Resources::default();
    let address = |r: &mut Resources, mode: u16, reg: u16| match mode {
        0 => r.data |= dn(reg),
        1 => r.data |= an(reg),
        2 | 5 | 6 => r.base |= an(reg),
        3 | 4 => {
            r.base |= an(reg);
            r.address_result |= an(reg);
        }
        _ => {}
    };
    // One operand that is read and written.
    let modify = |r: &mut Resources| match mode {
        0 => r.execute_result |= dn(reg),
        1 => r.execute_result |= an(reg),
        _ => {}
    };
    match op >> 12 {
        0x1..=0x3 => {
            address(&mut r, mode, reg);
            let dst_mode = (op >> 6) & 7;
            let long = op >> 12 == 2;
            match dst_mode {
                0 => r.execute_result = dn(high),
                1 => r.execute_result = an(high),
                _ => {
                    if long {
                        r.stores = r.data;
                    }
                    address(&mut r, dst_mode, high);
                }
            }
            r.long_move = long && dst_mode <= 1;
            r.long_result = long || dst_mode == 1;
            r.base_free = r.long_move && !is_memory(mode, reg);
            r.index_free = r.base_free;
            r.loads_address = long && dst_mode == 1 && is_memory(mode, reg);
        }
        0x7 => {
            r.execute_result = dn(high);
            (r.long_result, r.base_free, r.index_free) = (true, true, true);
        }
        0x0 => {
            address(&mut r, mode, reg);
            if op & 0x0100 != 0 {
                r.data |= dn(high);
            }
            if op & 0x0F00 != 0x0C00 {
                modify(&mut r);
            }
            r.long_result = size == 2;
            // ADDI.L, SUBI.L
            r.index_free = size == 2 && matches!(op & 0x0F00, 0x0400 | 0x0600);
        }
        0x5 => {
            address(&mut r, mode, reg);
            modify(&mut r);
            r.long_result = size == 2 || mode == 1;
            r.base_free = size != 3;
            r.index_free = size != 3 && r.long_result;
        }
        0x8 | 0x9 | 0xB | 0xC | 0xD => {
            address(&mut r, mode, reg);
            let address_operation = size == 3 && matches!(op >> 12, 0x9 | 0xB | 0xD);
            let compare = op >> 12 == 0xB && (op & 0x0100 == 0 || size == 3);
            let target = if address_operation {
                an(high)
            } else {
                dn(high)
            };
            r.data |= target;
            if op >> 12 == 0xC && matches!(op & 0x01F8, 0x0140 | 0x0148 | 0x0188) {
                // EXG
                r.data = match op & 0x00F8 {
                    0x40 => dn(high) | dn(reg),
                    0x48 => an(high) | an(reg),
                    _ => dn(high) | an(reg),
                };
                r.execute_result = r.data;
                r.exchange = true;
            } else if op & 0x0100 != 0 && size != 3 && op & 0x0138 != 0x0108 {
                // Dn to <ea>; the register form is EOR or an X operation.
                if op >> 12 == 0xB {
                    modify(&mut r);
                } else if mode == 0 {
                    r.execute_result = dn(high);
                }
            } else if !compare {
                r.execute_result = target;
            }
            r.long_result = size == 2 || size == 3;
            r.index_free = matches!(op >> 12, 0x9 | 0xD)
                && size == 2
                && op & 0x0100 == 0
                && !is_memory(mode, reg);
        }
        0xE if size != 3 => {
            r.data = dn(reg) | if op & 0x20 != 0 { dn(high) } else { 0 };
            r.execute_result = dn(reg);
            r.long_result = size == 2;
        }
        0xE => {
            address(&mut r, mode, reg);
            if op & 0x0800 != 0 {
                match (op >> 8) & 7 {
                    1 | 3 | 5 => r.execute_result = dn((words.operand >> 12) & 7),
                    0 => {}
                    _ => modify(&mut r),
                }
            }
        }
        0x4 => {
            address(&mut r, mode, reg);
            match op & 0x0FC0 {
                0x0200..=0x0280 => {
                    r.data = 0; // CLR
                    modify(&mut r);
                    r.long_result = size == 2;
                    r.base_free = size == 2;
                    r.index_free = size == 2;
                }
                0x0A00..=0x0A80 => {} // TST
                0x0C00 => {
                    let w = words.operand;
                    r.data |= dn((w >> 12) & 7);
                    r.execute_result = dn((w >> 12) & 7);
                }
                0x0C40 => {
                    let w = words.operand;
                    r.data |= dn((w >> 12) & 7);
                    r.execute_result = dn((w >> 12) & 7) | dn(w & 7);
                }
                0x0880 | 0x08C0 | 0x0C80 | 0x0CC0 if mode != 0 => {}
                0x0E40 => {
                    // The low bits are not an <ea>, except of LINK and UNLK.
                    r = Resources::default();
                    if op & 0x3F8 == 0x258 {
                        r.base = an(reg); // UNLK
                        r.execute_result = an(reg);
                    } else if op & 0x3F8 == 0x250 {
                        r.data = an(reg); // LINK
                        r.execute_result = an(reg);
                    }
                }
                0x0E80 | 0x0EC0 => {}
                _ if op & 0x01C0 == 0x01C0 && op & 0x0FF8 != 0x09C0 => {
                    r.address_result = an(high); // LEA
                }
                _ => modify(&mut r),
            }
            if op & 0x0F00 < 0x0700 && size != 3 {
                r.long_result = size == 2;
            }
        }
        _ => address(&mut r, mode, reg),
    }
    r
}

/// An instruction the 68060 leaves to its software package, when the host
/// lets the core execute it: the exception and the return (tables 10-26 and
/// 10-19). The time of the package itself is not in the manual, so this is
/// a lower bound.
pub(crate) const CYC_060_SOFTWARE: i32 = 19 + 17;
/// The same for a multiply or divide with a 64-bit operand: MULU.L D3,D4:D2
/// measured on a 68060 with AmigaOS, with the time of the package.
pub(crate) const CYC_060_SOFTWARE_64: i32 = 239;

/// The integer instructions the 68060 does not implement: MOVEP, CMP2,
/// CHK2, CAS2, and the multiply and divide with a 64-bit operand.
fn software_060(op: u16, words: &InsnWords) -> bool {
    match op >> 12 {
        0x0 => info_060x(op).has(X_UNLISTED),
        0x4 => op & 0x0F80 == 0x0C00 && words.operand & 0x0400 != 0,
        _ => false,
    }
}

impl CpuCore {
    /// 68060 cycle cost for the instruction that just retired normally
    /// (exception entries keep the handlers' own costs). `raw` is the
    /// handler's 68000-reference count, for what the manual does not list;
    /// `fetch_cached` says whether the instruction came from the cache
    /// (pairing and branch prediction need that).
    pub(crate) fn cycles_060(&mut self, raw: i32, fetch_cached: bool) -> i32 {
        let op = self.ir as u16;
        let info = info_060x(op);
        let clock = self.timing_ext.oep060.clock;
        // The fetch pipeline runs ahead of the execution, which waits only
        // when the buffer is empty. The host bills a miss.
        let late = if fetch_cached {
            let end = self.instruction_end_060(op);
            let miss = self.timing_ext.oep060.fetch_stall;
            self.timing_ext
                .oep060
                .fetch
                .wait(clock, self.ppc, end, miss)
        } else {
            self.timing_ext.oep060.fetch.restart(clock);
            0
        };
        let cycles = self.cycles_060_issue(op, info, raw, fetch_cached, late);
        let end = clock.wrapping_add(cycles as u32);
        if self.change_of_flow || info.has(X_BRANCH | X_JUMP | X_FBCC) {
            // Three clocks and more are a refill.
            if cycles - late.max(0) >= 3 {
                // Measured on a 68060: the words behind a return are there a
                // clock later than behind another refill.
                let returns = matches!(op, 0x4E73..=0x4E75 | 0x4E77);
                let first = end.wrapping_add(u32::from(returns));
                self.timing_ext.oep060.fetch.restart(first);
            } else if self.pc != self.instruction_end_060(op) {
                self.timing_ext.oep060.fetch.redirect();
            }
        }
        let store = self.timing_ext.oep060.store;
        if store.bytes != 0 {
            self.timing_ext.oep060.stores.rotate_right(1);
            self.timing_ext.oep060.stores[0] = Access060 {
                clock: end.wrapping_sub(1),
                modified: self.timing_ext.oep060.load.bytes != 0
                    && store.overlaps(&self.timing_ext.oep060.load),
                float: op >> 12 == 0xF,
                ..store
            };
        }
        if !info.has(X_FPU) {
            self.timing_ext.oep060.fpu_busy = (self.timing_ext.oep060.fpu_busy - cycles).max(0);
        }
        self.timing_ext.oep060.clock = self.timing_ext.oep060.clock.wrapping_add(cycles as u32);
        cycles
    }

    /// Clocks an FPU instruction holds the integer pipeline, and the state
    /// of the FPU after it.  A one-clock operation (a move, compare or
    /// test, or a move to memory) needs the result of the operation before
    /// it and then takes its own time.  A longer one hands its operand
    /// over while the FPU finishes the operation before it, and the
    /// instructions after it run while the FPU executes: on a 68060 at
    /// 50 MHz, `fsmul.s (a0),fp0` in a `subq`/`bne` loop takes 3 clocks for
    /// each iteration and `fsmul.s d1,fp0` 4, where the sum of the table's
    /// figures is 4 and 6; `fsmul.s d1,fp0` with `fmove.s fp0,d2` behind
    /// it takes the 9 of the table.
    pub(crate) fn fpu_issue(&mut self, transfer: i32, operation: i32) -> i32 {
        let busy = std::mem::take(&mut self.timing_ext.oep060.fpu_busy);
        if operation >= 3 {
            self.timing_ext.oep060.fpu_busy = operation - 1;
            transfer.max(busy + 1)
        } else {
            busy + transfer
        }
    }

    /// Address behind the instruction, also when it was a taken branch.
    fn instruction_end_060(&self, op: u16) -> u32 {
        if !self.change_of_flow && op & 0xF0F8 != 0x50C8 {
            return self.pc;
        }
        let length = match op >> 12 {
            0x6 => match op as u8 {
                0 => 4,
                0xFF => 6,
                _ => 2,
            },
            0x5 => 4,
            0xF if op & 0x40 != 0 => 6,
            0xF => 4,
            _ => match op & 0x3F {
                0x39 if op & 0x0F80 == 0x0E80 => 6, // JMP, JSR
                0x28..=0x38 | 0x3A | 0x3B if op & 0x0F80 == 0x0E80 => 4,
                0x34 => 4, // RTD
                _ => 2,
            },
        };
        self.ppc.wrapping_add(length)
    }

    /// The wait of a load for a store of the same bytes, measured on a
    /// 68060: the data is in the cache four clocks behind the store. An
    /// integer load of the same size right behind it gets the data from the
    /// store after one clock or two (1.5 on average).
    fn store_wait_060(&mut self, op: u16) -> i32 {
        let load = self.timing_ext.oep060.load;
        if load.bytes == 0 {
            return 0;
        }
        let clock = self.timing_ext.oep060.clock;
        let Some(store) = self
            .timing_ext
            .oep060
            .stores
            .iter()
            .find(|s| s.overlaps(&load))
        else {
            return 0;
        };
        let passed = clock.wrapping_sub(store.clock) as i32;
        let same = (store.address, store.bytes) == (load.address, load.bytes);
        // The load of a return address has no such shortcut.
        if passed == 1
            && same
            && !self.change_of_flow
            && !store.modified
            && !store.float
            && op >> 12 != 0xF
        {
            self.timing_ext.oep060.reload = !self.timing_ext.oep060.reload;
            return 1 + i32::from(self.timing_ext.oep060.reload);
        }
        (4 - passed).max(0)
    }

    fn cycles_060_issue(
        &mut self,
        op: u16,
        info: Info060x,
        raw: i32,
        fetch_cached: bool,
        late: i32,
    ) -> i32 {
        let words = self.timing_ext.oep060.words;
        let after_folded = std::mem::take(&mut self.timing_ext.oep060.folded);
        if info.has(X_BRANCH | X_JUMP | X_FBCC) {
            let cost = self.branch_clocks_060(op, info, fetch_cached) + late.max(0);
            // Two branches in a row cannot both be folded into the
            // instruction before them, and `bra.s *` has to take time.
            self.timing_ext.oep060.folded = cost == 0;
            return if after_folded { cost.max(1) } else { cost };
        }
        if software_060(op, &words) {
            self.oep060.pending_head = None;
            return if op >> 12 == 4 {
                CYC_060_SOFTWARE_64
            } else {
                CYC_060_SOFTWARE.max(raw / 4)
            };
        }
        let mut class = info.class();
        let mut cycles = info.cycles() + words.ea_clocks();
        if info.has(X_FPU) {
            let Some((mut transfer, operation)) = fpu_cycles_060(op, words.operand) else {
                self.oep060.pending_head = None;
                return CYC_060_SOFTWARE.max(raw / 4);
            };
            transfer += words.ea_clocks();
            // FINT and FINTRZ: 3 clocks with an index, 5 with the full format.
            let source = words.operand >> 13 == 2;
            if source && matches!(words.operand & 0x7F, 1 | 3) && words.ea_clocks() != 0 {
                transfer += 1;
            }
            cycles = self.fpu_issue(transfer, operation);
            // Table 10-4, note 1, and the control register and multiple moves.
            let (mode, reg) = ((op >> 3) & 7, op & 7);
            let extended = (words.operand >> 10) & 7 == 2;
            if words.operand & 0x8000 != 0
                || source && (mode == 0 || mode == 7 && reg == 4 || extended)
            {
                class = OepClass::PoepOnly;
            }
        } else if info.has(X_MOVEM) {
            cycles = (cycles + words.operand.count_ones() as i32).max(1);
        } else if info.has(X_BITFIELD) {
            if info.has(X_MEMORY) && self.bitfield_mem_wide_span {
                // Five bytes: 12 for 8, 8 for 6, 11 for 9 and 6 for BFINS.
                cycles += match (op >> 8) & 7 {
                    2 | 4 | 6 => 4,
                    7 => 0,
                    _ => 2,
                };
            }
        } else if info.has(X_MOVEC) {
            // Table 10-24: 11 from and 12 to SFC, DFC, USP, VBR and PCR,
            // three more for the registers of the caches and the MMU.
            let other = !matches!(words.operand & 0xFFF, 0x000 | 0x001 | 0x800 | 0x801 | 0x808);
            cycles += i32::from(op & 1 != 0) + if other { 3 } else { 0 };
        } else if info.has(X_UNLISTED) {
            self.oep060.pending_head = None;
            return (raw / 4).max(1);
        } else if op & 0xFFC0 == 0x4840 && op & 0x3F == 0x3B && words.ea_clocks() != 0 {
            cycles -= 1; // PEA (bd,PC,Xn)
        }
        if self.change_of_flow {
            self.oep060.pending_head = None;
            let stall = self.address_stall_060(op, &words).max(late);
            return cycles + stall.max(self.store_wait_060(op));
        }

        let used = resources(op, &words);
        let stall = self
            .address_stall_060(op, &words)
            .max(self.store_wait_060(op));
        let head = self.take_head_060();
        // The partner needs its words a clock earlier, with the head.
        let paired = stall == 0
            && late < 0
            && cycles == 1
            && class == OepClass::PoepSoep
            && fetch_cached
            && head.is_some_and(|head| self.soep_dispatch_test(&head, info, &used, &words));
        if !paired && class != OepClass::PoepOnly {
            self.set_head_060(
                op,
                Head060 {
                    execute_result: used.execute_result,
                    address_result: used.address_result,
                    long_move: used.long_move,
                    long_result: used.long_result,
                    memory: info.has(X_MEMORY),
                    cached: fetch_cached,
                },
            );
        }
        let cycles = if paired { 0 } else { cycles + stall.max(late) };
        self.record_results_060(&used, cycles);
        cycles
    }

    /// The instruction whose sOEP slot is open, if there is one; the slot
    /// closes.
    fn take_head_060(&mut self) -> Option<Head060> {
        self.oep060
            .pending_head
            .take()
            .map(|_| self.timing_ext.oep060.head)
    }

    /// Open the sOEP slot behind `op`. The public [`PendingHead060`] gets
    /// the summary of the earlier model's shape.
    fn set_head_060(&mut self, op: u16, head: Head060) {
        self.timing_ext.oep060.head = head;
        self.oep060.pending_head = Some(PendingHead060 {
            def_mask: head.execute_result | head.address_result,
            defines_ccr: info_060(op).has(F_DEFINES_CCR),
            accessed_mem: head.memory,
            head_cached: head.cached,
        });
    }

    /// Dispatch tests 2 to 6 of 10.1 for an instruction of the pOEP|sOEP
    /// class behind `head`. Test 1 (the words are in the instruction
    /// buffer) is the instruction cache hit.
    fn soep_dispatch_test(
        &self,
        head: &Head060,
        info: Info060x,
        used: &Resources,
        words: &InsnWords,
    ) -> bool {
        // PCR.ESS enables superscalar dispatch (68060.library sets it).
        if self.pcr & super::cpu::PCR_ESS == 0 || !head.cached {
            return false;
        }
        // Test 3: no PC-relative modes and no full index format.
        if info.has(X_PC_RELATIVE) || words.indexes().any(|w| w & 0x0100 != 0) {
            return false;
        }
        // Test 4: one operand reference in the pair.
        if head.memory && info.has(X_MEMORY) {
            return false;
        }
        // Test 5: base and index against both results.
        let index = words.indexes().fold(0, |m, w| m | 1u16 << (w >> 12));
        if (used.base | index) & (head.execute_result | head.address_result) != 0 {
            return false;
        }
        // Test 6: the operands against the execute result, except behind a
        // "move long to register" and for a long result that is stored.
        used.data & head.execute_result == 0
            || head.long_move
            || head.long_result && used.stores != 0 && used.stores == used.data
    }

    /// The stall of an address that uses a register an instruction before
    /// it changed (10.2, assumption 3).
    fn address_stall_060(&self, op: u16, words: &InsnWords) -> i32 {
        let clock = self.timing_ext.oep060.clock;
        let left = |register: usize, stall: fn(&RegisterUse060) -> u8| {
            let r = &self.timing_ext.oep060.registers[register];
            let passed = clock.wrapping_sub(r.written);
            u32::from(stall(r)).saturating_sub(passed) as i32
        };
        let used = resources(op, words);
        let mut stall = 0;
        let mut data = used.data;
        while data != 0 {
            stall = stall.max(left(data.trailing_zeros() as usize, |r| r.operand));
            data &= data - 1;
        }
        let mut base = used.base;
        while base != 0 {
            stall = stall.max(left(base.trailing_zeros() as usize, |r| r.base));
            base &= base - 1;
        }
        for w in words.indexes() {
            if w & 0x0140 == 0x0140 {
                continue; // index suppressed
            }
            let fast = w & 0x0800 != 0 && matches!((w >> 9) & 3, 0 | 2);
            let register = usize::from(w >> 12);
            stall = stall.max(if fast {
                left(register, |r| r.index)
            } else {
                left(register, |r| r.slow_index)
            });
        }
        stall
    }

    fn record_results_060(&mut self, used: &Resources, cycles: i32) {
        let written = self.timing_ext.oep060.clock.wrapping_add(cycles as u32);
        let operand = if used.exchange { 2 } else { 0 };
        let mut record = |mut mask: u16, base: u8, index: u8| {
            while mask != 0 {
                self.timing_ext.oep060.registers[mask.trailing_zeros() as usize] = RegisterUse060 {
                    written,
                    base,
                    index,
                    slow_index: 3,
                    operand,
                };
                mask &= mask - 1;
            }
        };
        record(used.address_result, 0, 0);
        let loaded = used.loads_address;
        let stall = |free: bool| match (free, loaded) {
            (true, _) => 0,
            (_, true) => 1,
            _ => 2,
        };
        record(
            used.execute_result,
            stall(used.base_free),
            stall(used.index_free),
        );
    }

    /// Clear any open pairing window. Execution-boundary callers use
    /// `clear_execution_pipeline_state` so every CPU model is reset together.
    #[inline]
    pub(crate) fn break_060_pipeline(&mut self) {
        self.oep060.pending_head = None;
    }

    /// Tables 10-17 and 10-18: the columns are the prediction of the branch
    /// cache, or without an entry (or with the cache off) the direction.
    fn branch_clocks_060(&mut self, op: u16, info: Info060x, fetch_cached: bool) -> i32 {
        self.oep060.pending_head = None;
        let enabled = self.cacr & super::cpu::CACR_060_EBC != 0 && fetch_cached;
        let predicted = enabled
            .then(|| self.oep060.branch_cache.predict(self.ppc))
            .flatten();
        let dbcc = info.has(X_DBCC);
        // A taken DBcc with displacement +2 lands at the fall-through PC.
        // DBcc preserves the flags and decrements only on a false condition.
        let taken = if dbcc {
            !self.test_condition(((op >> 8) & 15) as u8)
                && self.d(usize::from(op & 7)) as u16 != 0xFFFF
        } else {
            self.change_of_flow
        };
        if enabled {
            let user = !self.is_supervisor();
            // Without an entry a DBcc and a backward Bcc are expected to be
            // taken (table 10-17).
            let backward = dbcc || op >> 12 == 6 && self.timing_ext.oep060.words.operand != 0;
            let mispredicted = predicted.unwrap_or(backward) != taken;
            self.oep060
                .branch_cache
                .update(self.ppc, taken, mispredicted, user);
        }
        let condition = (op >> 8) & 15;
        if info.has(X_JUMP) {
            let calls = info.has(X_MEMORY);
            return if predicted == Some(true) {
                i32::from(calls)
            } else {
                info.cycles()
            };
        }
        if info.has(X_FBCC) {
            return match (predicted, taken) {
                (Some(p), t) if p == t => 2,
                (None, false) => 2,
                _ => 8,
            };
        }
        if dbcc {
            let dbra = i32::from(condition == 1);
            return match (predicted, taken) {
                (Some(p), t) if p == t => 2 - dbra,
                (None, true) => 3,
                _ => 8 - dbra,
            };
        }
        // BRA and BSR.
        if condition <= 1 {
            return if predicted == Some(true) {
                i32::from(condition)
            } else {
                3
            };
        }
        let backward = self.timing_ext.oep060.words.operand != 0;
        // Note 1 of table 10-2: a Bcc that is expected to fall through
        // leaves the sOEP to the next instruction.
        let expects_taken = predicted.unwrap_or(backward);
        if !expects_taken && !taken {
            self.set_head_060(
                op,
                Head060 {
                    cached: fetch_cached,
                    ..Head060::default()
                },
            );
        }
        match (predicted, taken) {
            (Some(true), true) => 0,
            (Some(false), false) => 1,
            (Some(_), _) => 7,
            (None, true) if backward => 3,
            (None, false) if !backward => 1,
            (None, _) => 7,
        }
    }

    /// Model-dispatching wrapper for the three step paths. The 68030 runs
    /// the MC68020UM section-8 tables: its integer core is the 020's, and
    /// the real-hardware columns in Copperline's timing-test (a 25 MHz
    /// 68030 CPU-slot board next to the real A1200's 020) measure the same
    /// figures on the anchor rows -- taken `dbra` 6 clocks, `mulu.w` in
    /// the mid-30s per loop -- where the legacy scaler billed the calls
    /// ~1.7x high. The 68040 has its own single-issue pipeline model
    /// (`timing_040.rs`).
    ///
    /// `fetch_stall` is the host-reported instruction-fetch stall
    /// ([`AddressBus::instruction_fetch_stall_cycles`](crate::AddressBus::instruction_fetch_stall_cycles));
    /// the 68040 model adds it, and the 68060's fetch pipeline waits for it.
    #[inline]
    pub(crate) fn finalize_cycles(
        &mut self,
        raw: i32,
        fetch_cached: bool,
        fetch_stall: u32,
    ) -> i32 {
        match self.cpu_type {
            super::types::CpuType::M68EC020
            | super::types::CpuType::M68020
            | super::types::CpuType::M68EC030
            | super::types::CpuType::M68030 => {
                let clocks = self.cycles_020(raw, fetch_cached);
                self.add_wait_states_020(clocks, fetch_stall)
            }
            super::types::CpuType::M68EC040
            | super::types::CpuType::M68LC040
            | super::types::CpuType::M68040 => self
                .cycles_040(raw)
                .saturating_add(i32::try_from(fetch_stall).unwrap_or(i32::MAX)),
            super::types::CpuType::M68060 => {
                self.timing_ext.oep060.fetch_stall = fetch_stall;
                self.cycles_060(raw, fetch_cached)
            }
            super::types::CpuType::M68010 => self.cycles_010(raw),
            _ => self.scale_cycles_for_cpu_type(raw),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// MOVEM in the 68060 model: pOEP-only, one clock for each register.
    /// The public classifier keeps the class of the earlier model.
    #[test]
    fn movem_classes() {
        assert_eq!(info_060x(0x48E7).class(), OepClass::PoepOnly);
        assert!(info_060x(0x48E7).has(X_MOVEM));
        assert_eq!(info_060(0x48E7).class(), OepClass::PoepUntilLast);
    }
}
