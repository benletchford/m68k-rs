//! 68040 timing from the MC68040 User's Manual, section 10.
//!
//! The manual gives two times for each instruction: the clocks in the
//! `<ea>` calculate stage, and the clocks in the execute stage as a lead
//! time and a base time (`2L + 1`).  The lead can pass while the instruction
//! before it still executes.  So the time of an instruction depends on its
//! neighbours, and the model keeps the clocks at which the stages become
//! free ([`Pipeline040`]) and charges what each instruction adds to the end
//! of the execute stage.  The examples of section 10.2 are unit tests.
//!
//! The clocks by addressing mode (10.4, 10.6, 10.7.2) are in
//! `timing_040_rules`; this file has the list of 10.5, the floating-point
//! stages of 10.7.3 and the choice of the rule.
//! The assumptions of 10.1 apply: all accesses hit the caches and are
//! aligned, and the host bus bills memory latency.  The manual names no
//! clocks for an address that uses a register which the instruction before
//! it changes, and the model has none.
//!
//! Measured on an A4000 with a 25 MHz A3640 (`tools/bench040/README.md`),
//! where the manual has less: a loop of a `DBcc` alone takes four clocks for
//! each round and not three, and `CPUSHL` ten and not six ("6 + Idle").

use super::cpu::CpuCore;
use super::timing_040_rules::{self as t, Ea, Rule};
use super::timing_ext::InsnWords;

// Legacy estimates of the flat 68040 model that the pipeline model
// replaced. The model does not use them; they stay with their old values so
// that code which imports them still compiles.

/// Legacy estimate, not used by the pipeline model: a taken Bcc, BRA or BSR.
pub const CYC_040_BRANCH_TAKEN: i32 = 3;
/// Legacy estimate, not used by the pipeline model: a conditional branch
/// that is not taken.
pub const CYC_040_BRANCH_NOT_TAKEN: i32 = 2;
/// Legacy estimate, not used by the pipeline model: a `DBcc` that loops.
pub const CYC_040_DBCC_TAKEN: i32 = 3;
/// Legacy estimate, not used by the pipeline model: a `DBcc` that falls
/// through.
pub const CYC_040_DBCC_EXPIRED: i32 = 3;
/// Legacy estimate, not used by the pipeline model: the least clocks of
/// JMP, JSR, RTS, RTE, RTR and other changes of flow.
pub const CYC_040_FLOW_MIN: i32 = 4;
/// Legacy estimate, not used by the pipeline model: CINV and CPUSH.
pub const CYC_040_CACHE_OP: i32 = 12;

/// `<ea>` calculate clocks, lead and base clocks of the execute stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Times {
    calculate: i32,
    lead: i32,
    base: i32,
    /// A wait for the execute stage holds the calculate stage as well.
    interlocked: bool,
}

const fn times(calculate: i32, lead: i32, base: i32) -> Times {
    Times {
        calculate,
        lead,
        base,
        interlocked: false,
    }
}

const fn locked(calculate: i32, lead: i32, base: i32) -> Times {
    Times {
        interlocked: true,
        ..times(calculate, lead, base)
    }
}

/// Clocks at which the stages of the integer unit and of the floating-point
/// unit become free.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Pipeline040 {
    calculate: i64,
    /// The instruction in the `<ea>` fetch stage moves on.
    fetch: i64,
    execute: i64,
    conversion: i64,
    fpu_execute: i64,
    normalization: i64,
    /// Results of FP0-FP7.
    fpu_registers: [i64; 8],
    /// The last `DBcc` that looped.
    #[cfg_attr(feature = "serde", serde(default))]
    looped: i64,
}

impl Default for Pipeline040 {
    /// Full, as behind a one-clock instruction.
    fn default() -> Self {
        Self {
            calculate: 0,
            fetch: 1,
            execute: Self::DEPTH,
            conversion: 0,
            fpu_execute: 0,
            normalization: 0,
            fpu_registers: [0; 8],
            looped: -Self::LOOP,
        }
    }
}

impl Pipeline040 {
    /// Least clocks from one `DBcc` that loops to the next (measured).
    const LOOP: i64 = 4;
    /// Clocks from the start of the calculate stage to that of the execute
    /// stage (figure 10-1).
    const DEPTH: i64 = 2;

    /// Issue an instruction that cannot finish before clock `not_before`;
    /// returns the clocks it adds.
    fn issue(&mut self, times: Times, not_before: i64) -> i32 {
        let start = self.calculate;
        let ready = start + Self::DEPTH + i64::from(times.lead);
        let base = ready.max(self.execute);
        let wait = if times.interlocked { base - ready } else { 0 };
        self.calculate = (start + i64::from(times.calculate) + wait).max(self.fetch);
        self.fetch = base;
        let end = (base + i64::from(times.base)).max(not_before);
        let added = end - self.execute;
        self.execute = end;
        added as i32
    }

    /// An instruction or exception without a row: nothing overlaps it.
    fn flush(&mut self, clocks: i32) -> i32 {
        self.execute += i64::from(clocks);
        self.calculate = self.execute - Self::DEPTH;
        self.fetch = self.execute - 1;
        clocks
    }

    /// The last result of the floating-point unit is there.
    fn fpu_idle(&self) -> i64 {
        self.conversion
            .max(self.fpu_execute)
            .max(self.normalization)
    }

    /// A general floating-point instruction, 10.7.3.  The operand reaches
    /// the conversion stage at the end of the execute stage, and each stage
    /// takes the next instruction when it is free.
    fn issue_fpu(&mut self, times: Times, fpu: FpuStages) -> i32 {
        let start = self.calculate;
        let operands = fpu
            .sources
            .into_iter()
            .flatten()
            .map(|r| self.fpu_registers[usize::from(r)])
            .max()
            .unwrap_or(0);
        if fpu.store {
            // The value is converted during the lead time and then stored.
            let first = start + Self::DEPTH;
            let first = first.max(operands).max(self.conversion);
            let end = first + i64::from(fpu.conversion.0 + fpu.execute + fpu.normalization.0);
            self.conversion = first + i64::from(fpu.conversion.1);
            return self.issue(times, end);
        }
        // The execute stage holds the operand until the conversion is free.
        let added = self.issue(times, self.conversion);
        let first = self.execute.max(operands);
        let converted = first + i64::from(fpu.conversion.0);
        self.conversion = first + i64::from(fpu.conversion.1);
        let mut result = converted;
        if fpu.execute != 0 {
            let executed = converted.max(self.fpu_execute) + i64::from(fpu.execute);
            self.fpu_execute = executed;
            let normalize = executed.max(self.normalization);
            self.normalization = normalize + i64::from(fpu.normalization.1);
            result = normalize + i64::from(fpu.normalization.0);
        }
        if let Some(r) = fpu.destination {
            self.fpu_registers[usize::from(r)] = result;
        }
        added
    }
}

/// One row of 10.7.3 for normalized operands.  A pair holds the clocks
/// until the next stage can start and the clocks the stage is busy.  Half
/// clocks are rounded up over the whole row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FpuStages {
    conversion: (i32, i32),
    execute: i32,
    normalization: (i32, i32),
    sources: [Option<u8>; 2],
    destination: Option<u8>,
    store: bool,
}

fn ea_of(op: u16) -> (u16, u16) {
    ((op >> 3) & 7, op & 7)
}

/// The addressing mode of an `<ea>` field and its index word, and whether
/// the full format has the PC as its base register, which adds a clock to
/// the calculate and to the lead time (10.1).
fn addressing_mode(mode: u16, reg: u16, index: u16) -> (Ea, bool) {
    let pc = mode == 7;
    let indexed = if index & 0x0100 == 0 {
        if pc { Ea::PcBrief } else { Ea::Brief }
    } else if index & 7 == 0 {
        if index & 0x30 > 0x10 {
            Ea::FullDisplacement
        } else {
            Ea::Full
        }
    } else {
        // Without an index, postindexed is the same as preindexed.
        let post = index & 4 != 0 && index & 0x40 == 0;
        match (post, index & 3 > 1) {
            (false, false) => Ea::Memory,
            (false, true) => Ea::MemoryOuter,
            (true, false) => Ea::PostIndexed,
            (true, true) => Ea::PostIndexedOuter,
        }
    };
    let ea = match (mode, reg) {
        (0, _) => Ea::Dn,
        (1, _) => Ea::An,
        (2, _) => Ea::Indirect,
        (3, _) => Ea::PostIncrement,
        (4, _) => Ea::PreDecrement,
        (5, _) => Ea::Displacement,
        (7, 0 | 1) => Ea::Absolute,
        (7, 2) => Ea::PcDisplacement,
        (7, 4) => Ea::Immediate,
        _ => return (indexed, pc && index & 0x0100 != 0 && index & 0x80 == 0),
    };
    (ea, false)
}

/// The clocks of `rule` with the operand of the instruction.
fn operand(rule: &Rule, op: u16, words: &InsnWords) -> Times {
    let (mode, reg) = ea_of(op);
    with_operand(rule, mode, reg, words.index[0])
}

fn with_operand(rule: &Rule, mode: u16, reg: u16, index: u16) -> Times {
    let (ea, pc) = addressing_mode(mode, reg, index);
    let (calculate, lead, base) = rule.clocks(ea);
    let extra = i32::from(pc);
    Times {
        calculate: calculate + extra,
        lead: lead + extra,
        base,
        // Every instruction with an index extension word (10.1).
        interlocked: ea.indexed(),
    }
}

impl Times {
    fn plus(self, calculate: i32, base: i32) -> Self {
        Self {
            calculate: self.calculate + calculate,
            base: self.base + base,
            ..self
        }
    }

    fn lock(self) -> Self {
        Self {
            interlocked: true,
            ..self
        }
    }
}

/// What the instruction did, where the time depends on it.
#[derive(Debug, Clone, Copy, Default)]
struct Outcome {
    /// A branch was taken, a DBcc looped.
    taken: bool,
    /// The condition of a DBcc or FDBcc was true, a CAS2 exchanged.
    condition: bool,
}

fn move_times(op: u16, words: &InsnWords) -> Times {
    let (mode, reg) = ea_of(op);
    let (dst_mode, dst_reg) = ((op >> 6) & 7, (op >> 9) & 7);
    if dst_mode == 1 {
        let word = i32::from(op >> 12 == 3 && mode != 0 && !(mode == 7 && reg == 4));
        return operand(&t::MOVEA, op, words).plus(0, word);
    }
    let source_indexed = mode == 6 || mode == 7 && reg == 3;
    let dst_index = words.index[usize::from(source_indexed)];
    let (destination, _) = addressing_mode(dst_mode, dst_reg, dst_index);
    // 10.4 lists An with Dn, and one row for a base displacement.
    let mode = if mode == 1 { 0 } else { mode };
    let mut index = words.index[0];
    if index & 0x0107 == 0x0100 {
        index |= 0x20;
    }
    let mut times = with_operand(&t::move_to(destination), mode, reg, index);
    times.interlocked |= destination.indexed();
    times
}

fn bit_field_times(op: u16, words: &InsnWords) -> Times {
    let rule = match (op >> 8) & 7 {
        0 => &t::BFTST,
        1 | 3 => &t::BFEXT,
        5 => &t::BFFFO,
        7 => &t::BFINS,
        _ => &t::BFCHG,
    };
    let times = operand(rule, op, words).lock();
    if ea_of(op).0 == 0 {
        // An offset or width in a register: a clock more in both stages.
        let in_register = i32::from(words.operand & 0x0820 != 0);
        return times.plus(in_register, in_register);
    }
    let (calculate, base) = match (words.crosses_long, (op >> 8) & 7) {
        (false, _) | (_, 0) => (0, 0),
        (_, 1 | 3 | 5) => (0, 2),
        (_, 7) => (7, 7),
        _ => (10, 9),
    };
    times.plus(calculate, base)
}

/// MULU.L and MULS.L from the rule for a word.
fn long_multiply(rule: &Rule, clocks: i32, op: u16, words: &InsnWords) -> Times {
    let (mode, reg) = ea_of(op);
    let extension = mode == 5 || mode == 7 && reg < 2;
    operand(rule, op, words).plus(i32::from(extension), clocks)
}

/// A bit number in a register: a clock more than an immediate one in the
/// execute stage, and one less to calculate the address, for BTST also in
/// the full format.
fn bit_in_register(rule: &Rule, op: u16, words: &InsnWords) -> Times {
    let (mode, reg) = ea_of(op);
    let test = op & 0xC0 == 0;
    let full = words.index[0] & 0x0100 != 0 && (mode == 6 || mode == 7 && reg == 3);
    let extension = mode == 5 || mode == 7 && reg < 2 || test && full;
    operand(rule, op, words).plus(-i32::from(extension), 1)
}

fn group_4(op: u16, words: &InsnWords) -> Option<Times> {
    let (mode, _) = ea_of(op);
    Some(match op & 0x0FC0 {
        0x00C0 => operand(&t::FROM_SR, op, words).lock(),
        0x02C0 => operand(&t::FROM_CCR, op, words),
        0x04C0 => operand(&t::TO_CCR, op, words),
        0x06C0 => operand(&t::TO_SR, op, words).lock(),
        0x0800 if mode == 1 => times(3, 2, 1), // LINK.L
        0x0800 => operand(&t::NBCD, op, words),
        0x0840 if mode == 0 => times(1, 0, 2), // SWAP
        0x0840 => operand(&t::PEA, op, words),
        0x0880 if mode == 0 => times(1, 0, 2), // EXT.W
        0x08C0 | 0x09C0 if mode == 0 => times(1, 0, 1), // EXT.L, EXTB.L
        0x0880 | 0x08C0 | 0x0C80 | 0x0CC0 => {
            // D' + A': "if no data registers specified the number one".
            let list = words.operand;
            let reversed = mode == 4;
            let (data, address) = if reversed {
                (list >> 8, list & 0xFF)
            } else {
                (list & 0xFF, list >> 8)
            };
            let address = address.count_ones() as i32;
            let n = (data.count_ones() as i32).max(1) + address;
            let load = op & 0x0400 != 0;
            let words_to_registers = load && op & 0x40 == 0 && address != 0;
            let extra = if words_to_registers {
                (address - 2, address)
            } else {
                (0, 0)
            };
            let table = if load {
                &t::MOVEM_LOAD
            } else {
                &t::MOVEM_STORE
            };
            operand(table, op, words)
                .plus(n + extra.0, n + extra.1)
                .lock()
        }
        0x0AC0 => operand(&t::TAS, op, words).lock(),
        0x0A00..=0x0A80 => operand(&t::ADD, op, words), // TST
        // Four clocks more than MULS.W, six more than MULU.W, and one to
        // calculate an address with an extension word.
        0x0C00 if words.operand & 0x0800 != 0 => long_multiply(&t::MULS, 4, op, words),
        0x0C00 => long_multiply(&t::MULU, 6, op, words),
        0x0C40 => operand(&t::DIVL, op, words).lock(),
        0x0E40 => match op & 0x3F {
            0x10..=0x17 => times(3, 2, 1),  // LINK.W
            0x18..=0x1F => times(2, 1, 1),  // UNLK
            0x20..=0x27 => locked(7, 1, 6), // MOVE An,USP
            0x28..=0x2F => times(3, 2, 1),  // MOVE USP,An
            0x30 => locked(521, 0, 521),    // RESET
            0x31 => locked(8, 1, 7),        // NOP
            0x33 => locked(2, 0, 13),       // RTE, stack format $0
            0x34 => locked(6, 1, 5),        // RTD
            0x35 => locked(5, 0, 5),        // RTS
            0x36 => locked(5, 0, 5),        // TRAPV, not taken
            0x37 => locked(7, 1, 6),        // RTR
            0x3A => locked(11, 1, 10),      // MOVEC Rc,Rn
            0x3B => locked(7, 1, 6),        // MOVEC Rn,Rc
            _ => return None,
        },
        0x0E80 => operand(&t::JSR, op, words),
        0x0EC0 => operand(&t::JMP, op, words),
        _ if op & 0x01C0 == 0x01C0 => operand(&t::LEA, op, words),
        _ if op & 0x0140 == 0x0100 => operand(&t::CHK, op, words).lock(),
        0x0200..=0x0280 => operand(&t::CMP, op, words),
        _ => operand(&t::CMP, op, words), // NEGX, NEG, NOT
    })
}

/// The times of an integer instruction, `None` where the manual has none.
fn integer_times(op: u16, words: &InsnWords, outcome: Outcome) -> Option<Times> {
    let (mode, reg) = ea_of(op);
    let size = (op >> 6) & 3;
    let register = mode == 0;
    // Register form and -(Ay),-(Ax) of the instructions with extend.
    let pair = |a: Times, b: Times| if register { a } else { b };
    Some(match op >> 12 {
        0x0 => match op & 0x0FC0 {
            // MOVEP: words and longs, from and to memory.
            _ if op & 0x0138 == 0x0108 => match size {
                0 => locked(4, 2, 5),
                1 => locked(8, 2, 8),
                2 => locked(11, 2, 9),
                _ => locked(13, 2, 11),
            },
            0x0800 => operand(&t::BTST, op, words),
            0x0840..=0x08C0 => operand(&t::BSET, op, words),
            _ if op & 0x01C0 == 0x0100 => bit_in_register(&t::BTST, op, words),
            _ if op & 0x0100 != 0 => bit_in_register(&t::BSET, op, words),
            0x00C0 | 0x02C0 | 0x04C0 => {
                let address = i32::from(words.operand & 0x8000 != 0);
                let check = words.operand & 0x0800 != 0;
                let extra = if check { address } else { 2 };
                operand(&t::CHK2, op, words).plus(extra, extra).lock()
            }
            _ if op & 0x3F == 0x3C && size == 3 && outcome.condition => locked(56, 6, 49), // CAS2
            _ if op & 0x3F == 0x3C && size == 3 => locked(51, 6, 44),
            0x0AC0 | 0x0CC0 | 0x0EC0 => operand(&t::CAS, op, words).lock(),
            0x0E00..=0x0E80 => {
                let table = match (words.operand & 0x0800 != 0, words.operand & 0x8000 != 0) {
                    (true, _) => &t::MOVES_STORE,
                    (_, true) => &t::MOVES_TO_AN,
                    _ => &t::MOVES_TO_DN,
                };
                operand(table, op, words).lock()
            }
            // ORI, ANDI, EORI to CCR and SR.
            _ if mode == 7 && reg == 4 && size == 0 => times(1, 0, 4),
            _ if mode == 7 && reg == 4 => locked(9, 1, 8),
            0x0C00..=0x0C80 => operand(&t::CMPI, op, words),
            _ => operand(&t::ADDI, op, words),
        },
        0x1..=0x3 => move_times(op, words),
        0x4 => group_4(op, words)?,
        0x5 if size != 3 => operand(&t::ADDQ, op, words),
        0x5 if mode == 1 => match (outcome.taken, outcome.condition) {
            (true, _) => locked(3, 0, 3),
            _ => locked(4, 0, 4),
        },
        0x5 if mode == 7 && reg >= 2 => {
            // TRAPF is a one-clock instruction (10.2); the others check.
            if op & 0x0F00 == 0x0100 {
                times(1, 0, 1)
            } else {
                locked(5, 0, 5)
            }
        }
        0x5 => operand(&t::SCC, op, words),
        0x6 if op & 0x0F00 == 0x0100 => times(2, 1, 1), // BSR
        0x6 if outcome.taken => times(2, 0, 2),
        0x6 => times(3, 0, 3),
        0x7 => times(1, 0, 1),
        0x8 if size == 3 => operand(&t::DIVW, op, words).lock(),
        // SBCD and ABCD
        0x8 | 0xC if op & 0x01F0 == 0x0100 => pair(times(1, 0, 3), times(3, 1, 3)),
        0x8 if op & 0x01F0 == 0x0140 => pair(times(1, 0, 3), times(3, 2, 3)), // PACK
        0x8 if op & 0x01F0 == 0x0180 => pair(times(1, 0, 4), times(3, 2, 4)), // UNPK
        0x9 if size == 3 => operand(&t::SUBA, op, words),
        0xD if size == 3 => operand(&t::ADDA, op, words),
        0x9 | 0xD if op & 0x0130 == 0x0100 => pair(times(1, 0, 1), times(3, 1, 2)), // ADDX, SUBX
        0xB if size == 3 => operand(&t::CMPA, op, words),
        0xB if op & 0x0138 == 0x0108 => times(3, 1, 2), // CMPM
        0xB if op & 0x0100 == 0 => operand(&t::CMP, op, words),
        0xC if size == 3 && op & 0x0100 != 0 => operand(&t::MULS, op, words),
        0xC if size == 3 => operand(&t::MULU, op, words),
        0xC if op & 0x01F8 == 0x0148 => times(2, 1, 1), // EXG Ay,Ax
        0xC if matches!(op & 0x01F8, 0x0140 | 0x0188) => times(1, 0, 1),
        0x8 | 0x9 | 0xB..=0xD => operand(&t::ADD, op, words),
        0xE if op & 0x08C0 == 0x08C0 => bit_field_times(op, words),
        0xE => {
            let memory = size == 3;
            let kind = if memory { op >> 9 } else { op >> 3 } & 3;
            let rule = match kind {
                0 if op & 0x0100 != 0 => &t::ASL,
                0 | 1 => &t::LSL,
                2 => &t::ROXL,
                _ => &t::ROL,
            };
            if memory {
                operand(rule, op, words)
            } else {
                // A count in a register: a clock more.
                with_operand(rule, 0, 0, 0).plus(0, i32::from(op & 0x20 != 0))
            }
        }
        0xF => match op & 0x0FC0 {
            // FScc, FDBcc, FTRAPcc, FBcc and FNOP.
            0x0240 if mode == 1 && outcome.condition => times(9, 1, 7),
            0x0240 if mode == 1 => times(11, 1, 9),
            0x0240 if mode == 7 && reg >= 2 => times(6, 1, 5),
            0x0240 => operand(&t::FSCC, op, words),
            0x0280 | 0x02C0 if outcome.taken => times(7, 0, 7),
            0x0280 | 0x02C0 => times(6, 0, 6),
            0x0300 => operand(&t::FSAVE, op, words), // idle or null frame
            0x0340 => operand(&t::FRESTORE, op, words),
            // CINV and CPUSH: line, page, all; nothing modified or pending.
            0x0400..=0x04C0 => {
                let clocks = match (op & 0x20 != 0, (op >> 3) & 3) {
                    (false, 2) => 266,
                    (false, _) => 9,
                    (true, 1) => 10, // measured
                    (true, _) => 267,
                };
                locked(clocks, 0, clocks)
            }
            0x0500 if mode == 2 => locked(27, 1, 26), // PFLUSHAN
            0x0500 => locked(11, 1, 10),
            0x0540 => locked(25, 11, 14), // PTESTR, PTESTW
            0x0600 => match (op >> 3) & 7 {
                4 => locked(6, 1, 7), // (Ax)+,(Ay)+
                1 => locked(5, 0, 8), // xxx.L,(An)+
                _ => locked(4, 0, 7),
            },
            _ => return None,
        },
        _ => return None,
    })
}

/// The times of a general floating-point instruction in the integer unit
/// (10.7.2) and in the floating-point unit (10.7.3). The second is `None`
/// for the moves that wait until the floating-point unit is idle.
fn fpu_times(op: u16, words: &InsnWords) -> Option<(Times, Option<FpuStages>)> {
    const PLAIN: FpuStages = FpuStages {
        conversion: (2, 2),
        execute: 0,
        normalization: (0, 0),
        sources: [None; 2],
        destination: None,
        store: false,
    };
    let w = words.operand;
    let format = (w >> 10) & 7;
    let opmode = w & 0x7F;
    let destination = ((w >> 7) & 7) as u8;
    let (integer, double, extended) = (matches!(format, 0 | 4 | 6), format == 5, format == 2);
    match w >> 13 {
        kind @ (0 | 2) => {
            let memory = kind == 2;
            let times = if memory {
                match format {
                    4 | 6 if ea_of(op) == (7, 4) => {
                        let (calculate, lead, base) = t::FP_LOAD_WORD_IMMEDIATE;
                        times(calculate, lead, base)
                    }
                    0 | 1 | 4 | 6 => operand(&t::FP_LOAD, op, words),
                    5 => operand(&t::FP_LOAD_DOUBLE, op, words),
                    2 => operand(&t::FP_LOAD_DOUBLE, op, words).plus(1, 1),
                    _ => return None,
                }
            } else {
                times(2, 1, 2)
            };
            let x = i32::from(memory && extended);
            let arithmetic = |execute, normalization| {
                // A byte, word or long is converted like for an FMOVE; its
                // own execution and normalization come first.
                let conversion = if memory && integer { 8 } else { 2 + x };
                FpuStages {
                    conversion: (conversion, conversion + 1),
                    execute,
                    normalization,
                    ..PLAIN
                }
            };
            // The result of the last three rounds to single or double.
            let rounds = matches!(opmode, 0x40 | 0x44 | 0x58 | 0x5C | 0x5A | 0x5E);
            let mut fpu = match opmode {
                0x22 | 0x62 | 0x66 | 0x28 | 0x68 | 0x6C => arithmetic(3, (2, 3)),
                // 10.7.3 doesn't list FSGLMUL (0x27) and FSGLDIV (0x24). On the
                // 68060, they take the clocks of FMUL and FDIV.
                0x23 | 0x63 | 0x67 | 0x27 => arithmetic(5, (2, 3)),
                // 37.5 clocks, rounded up.
                0x20 | 0x60 | 0x64 | 0x24 => arithmetic(38, (2, 3)),
                0x04 | 0x41 | 0x45 => arithmetic(103, (2, 3)),
                0x38 => arithmetic(3, (1, 1)),
                0x00 | 0x40 | 0x44 | 0x18 | 0x58 | 0x5C | 0x1A | 0x5A | 0x5E | 0x3A => {
                    let single = matches!(opmode, 0x40 | 0x58 | 0x5A);
                    if memory && integer {
                        // 1.5(11) + 4.5 + 2
                        FpuStages {
                            conversion: (2, 11),
                            execute: 4,
                            normalization: (2, 2),
                            ..PLAIN
                        }
                    } else {
                        let clocks = match (memory, rounds) {
                            (false, false) => 2,
                            (false, true) => 5,
                            (true, true) if extended => 6,
                            (true, _) if extended => 4,
                            (true, true) if double && single => 5,
                            _ => 3,
                        };
                        FpuStages {
                            conversion: (clocks, clocks),
                            ..PLAIN
                        }
                    }
                }
                _ => return None,
            };
            let compares = matches!(opmode, 0x38 | 0x3A);
            fpu.sources = [
                (!memory).then_some(format as u8),
                matches!(opmode & 0x3F, 0x20..=0x28 | 0x38).then_some(destination),
            ];
            fpu.destination = (!compares).then_some(destination);
            Some((times, Some(fpu)))
        }
        3 => {
            let (table, stages) = match format {
                0 | 4 | 6 => (&t::FP_STORE_INTEGER, ((3, 9), 2, (3, 3))),
                1 | 5 => (&t::FP_STORE, ((3, 3), 0, (0, 0))),
                2 => (&t::FP_STORE_EXTENDED, ((4, 4), 0, (0, 0))),
                _ => return None,
            };
            Some((
                operand(table, op, words),
                Some(FpuStages {
                    conversion: stages.0,
                    execute: stages.1,
                    normalization: stages.2,
                    sources: [Some(destination), None],
                    destination: None,
                    store: true,
                }),
            ))
        }
        4 | 5 => Some((operand(&t::FP_CONTROL, op, words), None)),
        6 | 7 => {
            // Three clocks for each register after the first, one for a
            // list in a data register.
            let dynamic = w & 0x0800 != 0;
            let n = if dynamic {
                1
            } else {
                (w & 0xFF).count_ones() as i32
            };
            let extra = 3 * (n - 1).max(0) + i32::from(dynamic);
            Some((
                operand(&t::FMOVEM, op, words).plus(extra, extra).lock(),
                None,
            ))
        }
        _ => None,
    }
}

impl CpuCore {
    /// 68040 cycle cost for the instruction that just retired normally.
    /// `raw` is the handler's 68000-reference count, for what the manual
    /// does not list; exception entries keep the legacy scaled costs.
    pub(crate) fn cycles_040(&mut self, raw: i32) -> i32 {
        let op = self.ir as u16;
        let words = self.timing_ext.words;
        if self.instruction_exception_vector.is_some() {
            let clocks = self.scale_cycles_for_cpu_type(raw);
            return self.timing_ext.pipeline_040.flush(clocks);
        }
        if op & 0xFFC0 == 0xF200 {
            let pipeline = &mut self.timing_ext.pipeline_040;
            return match fpu_times(op, &words) {
                Some((times, Some(fpu))) => pipeline.issue_fpu(times, fpu),
                Some((times, None)) => {
                    let before = pipeline.execute;
                    pipeline.execute = pipeline.execute.max(pipeline.fpu_idle());
                    pipeline.issue(times, 0);
                    (pipeline.execute - before) as i32
                }
                None => pipeline.flush((raw / 4).max(1)),
            };
        }
        // A taken DBcc with displacement +2 lands at the fall-through PC.
        // DBcc preserves the flags and decrements only on a false condition.
        let dbcc = op & 0xF0F8 == 0x50C8;
        let fdbcc = op & 0xFFF8 == 0xF248;
        let outcome = Outcome {
            taken: if dbcc {
                !self.test_condition(((op >> 8) & 15) as u8)
                    && self.d(usize::from(op & 7)) as u16 != 0xFFFF
            } else {
                self.change_of_flow
            },
            condition: if fdbcc {
                // The counter of a true condition is untouched.
                let counter = usize::from(op & 7);
                self.dar[counter] == self.dar_save[counter]
            } else {
                self.not_z_flag == 0
            },
        };
        let pipeline = &mut self.timing_ext.pipeline_040;
        match integer_times(op, &words, outcome) {
            Some(times) => {
                let before = pipeline.execute;
                // FBcc, FScc, FDBcc, FTRAPcc, FSAVE and FRESTORE wait for
                // the floating-point unit.
                if op & 0xFE00 == 0xF200 {
                    pipeline.execute = pipeline.execute.max(pipeline.fpu_idle());
                }
                if dbcc && outcome.taken {
                    pipeline.issue(times, pipeline.looped + Pipeline040::LOOP);
                    pipeline.looped = pipeline.execute;
                } else {
                    pipeline.issue(times, 0);
                }
                (pipeline.execute - before) as i32
            }
            None => pipeline.flush((raw / 4).max(1)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: Times = times(1, 0, 1);

    /// Clocks that `sequence` adds between one-clock instructions.
    fn clocks(sequence: &[Times]) -> Vec<i32> {
        let mut pipeline = Pipeline040::default();
        for _ in 0..4 {
            pipeline.issue(ONE, 0);
        }
        sequence.iter().map(|t| pipeline.issue(*t, 0)).collect()
    }

    #[test]
    fn figure_10_1_simple_instructions() {
        assert_eq!(clocks(&[ONE, ONE, ONE, ONE]), [1, 1, 1, 1]);
    }

    #[test]
    fn figure_10_2_overlap() {
        // LEA $24(PC),A1 / ABCD D0,D1 / LEA $24(PC),A1 / TRAPF: the second
        // LEA has its lead time during the ABCD.
        let (lea, abcd) = (times(4, 3, 1), times(1, 0, 3));
        assert_eq!(clocks(&[lea, abcd, lea, ONE, ONE]), [4, 3, 2, 1, 1]);
    }

    #[test]
    fn figure_10_3_interlocked_stages() {
        // ABCD D0,D1 / ADD.L 4(A0,D3),D2: the ADD waits two clocks, one
        // more than its lead time, and executes for four.
        let (abcd, add) = (times(1, 0, 3), locked(5, 1, 4));
        assert_eq!(clocks(&[abcd, add, ONE, ONE]), [3, 4, 1, 1]);
    }

    fn fpu(op: u16, operand: u16) -> (Times, Option<FpuStages>) {
        let words = InsnWords {
            operand,
            ..InsnWords::default()
        };
        fpu_times(op, &words).unwrap()
    }

    /// Clocks of a floating-point sequence on an idle pipeline.
    fn fpu_clocks(sequence: &[(u16, u16)]) -> Vec<i32> {
        let mut pipeline = Pipeline040::default();
        for _ in 0..4 {
            pipeline.issue(ONE, 0);
        }
        let run = |(op, w): &(u16, u16)| {
            let (times, stages) = fpu(*op, *w);
            pipeline.issue_fpu(times, stages.unwrap())
        };
        sequence.iter().map(run).collect()
    }

    #[test]
    fn the_floating_point_unit_is_a_pipeline() {
        // fadd.s (a0),fp0 / (a0),fp1 / (a0),fp2 / (a0),fp3: the conversion
        // stage takes one operand in three clocks.
        let adds = [0x4422, 0x44A2, 0x4522, 0x45A2].map(|w| (0xF210, w));
        assert_eq!(fpu_clocks(&adds), [2, 3, 3, 3]);
        // fadd.s (a0),fp0 / fmove.s fp0,(a0): 2 + 3 + 2 clocks until the
        // sum is there and three for the store.
        assert_eq!(fpu_clocks(&[(0xF210, 0x4422), (0xF210, 0x6400)]), [2, 10]);
        // The same store of another register does not wait for the sum.
        assert_eq!(fpu_clocks(&[(0xF210, 0x4422), (0xF210, 0x6480)]), [2, 6]);
    }

    #[test]
    fn single_precision_multiply_and_divide_take_the_clocks_of_fmul_and_fdiv() {
        // An operation on fp1 and fp0, on (a0) and fp0, and a store of fp0,
        // which waits for the result.
        let sequence = |opmode: u16| {
            fpu_clocks(&[
                (0xF200, 0x0400 | opmode),
                (0xF210, 0x4400 | opmode),
                (0xF210, 0x6400),
            ])
        };
        assert_eq!(sequence(0x27), sequence(0x23)); // FSGLMUL, FMUL
        assert_eq!(sequence(0x24), sequence(0x20)); // FSGLDIV, FDIV
        assert!(sequence(0x24).iter().sum::<i32>() > 2 * 38);
    }

    #[test]
    fn every_floating_point_operation_of_the_68040_has_a_time() {
        const OPMODES: [u16; 28] = [
            0x00, 0x04, 0x18, 0x1A, 0x20, 0x22, 0x23, 0x24, 0x27, 0x28, 0x38, 0x3A, 0x40, 0x41,
            0x44, 0x45, 0x58, 0x5A, 0x5C, 0x5E, 0x60, 0x62, 0x63, 0x64, 0x66, 0x67, 0x68, 0x6C,
        ];
        let has_time = |op, operand| {
            let words = InsnWords {
                operand,
                ..InsnWords::default()
            };
            fpu_times(op, &words).is_some()
        };
        for opmode in OPMODES {
            assert!(has_time(0xF200, opmode), "opmode {opmode:#04x}");
            // All formats of a memory operand but packed decimal.
            for format in [0, 1, 2, 4, 5, 6] {
                let operand = 0x4000 | format << 10 | opmode;
                assert!(has_time(0xF210, operand), "operand {operand:#06x}");
            }
        }
    }

    fn pending_sum() -> CpuCore {
        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(crate::CpuType::M68040);
        cpu.ir = 0xF210;
        cpu.timing_ext.words.operand = 0x4422; // FADD.S (A0),FP0
        cpu.cycles_040(4);
        assert!(cpu.timing_ext.pipeline_040.fpu_idle() > cpu.timing_ext.pipeline_040.execute);
        cpu
    }

    #[test]
    fn control_transfer_charges_the_pending_fpu_wait() {
        for operand in [0x9000, 0xD001] {
            let mut cpu = pending_sum();
            let before = cpu.timing_ext.pipeline_040.execute;
            cpu.timing_ext.words.operand = operand;
            let cost = cpu.cycles_040(4);
            assert_eq!(
                i64::from(cost),
                cpu.timing_ext.pipeline_040.execute - before
            );
        }
    }

    #[test]
    fn reset_discards_pending_fpu_work() {
        let mut cpu = pending_sum();
        cpu.reset_soft();
        assert_eq!(cpu.timing_ext.pipeline_040, Pipeline040::default());
    }
}
