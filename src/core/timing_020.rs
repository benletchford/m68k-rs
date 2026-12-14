//! MC68020 and MC68030 instruction timing from the user's manuals: section
//! 8.2 of the MC68020 User's Manual and section 11.6 of the MC68030 User's
//! Manual, with the MC68881/MC68882 User's Manual for the coprocessor.
//!
//! Both manuals give an instruction as the time of its effective address
//! plus the time of the operation, with the same tables on both sides, so
//! one decoder names the address table and the operation's entry for each
//! CPU.
//!
//! **68020.** The manual has three columns.  This model charges the *cache
//! case* when every word of the instruction was in the instruction cache
//! and the *worst case* when one was not.  Neither overlaps with the
//! instructions around it.  The best case needs the overlap, for which the
//! manual gives bounds and no rule ("calculating exact timing from the
//! timing tables is impossible", 8.2).
//!
//! **68030.** The manual has a rule for the overlap: the head of each part
//! overlaps the tail of the part before it, equation (11-2) in 11.3.4.  This
//! model applies it to the *instruction cache case*, between the address
//! and the operation and from one instruction to the next.  An instruction
//! that was not cached takes the average *no-cache case*, which does not
//! overlap (11.3.3).  The data cache is off in the tables; a hit would
//! make some operand reads one clock shorter (11.4).
//!
//! The tables include operand accesses on a 32-bit bus without wait states,
//! three clocks each on the 68020 and two on the 68030.  A host adds only
//! what its memory takes beyond that.
//!
//! **Measured.** Copperline's `timing-test` has the times of 61 loops on an
//! Amiga 1200 (68EC020) and of 15 on an Amiga 4000 with a 25 MHz 68030.
//! Their source is in `tools/bench020030/README.md`.
//! The 68030 agrees with the manual.  The 68020 takes longer in two cases,
//! and this model follows the processor there:
//!
//! - A taken `DBcc` from the cache takes one clock more than the table when
//!   its operation word is on a longword boundary.  Only `DBcc` was measured;
//!   the model does the same for `Bcc` and `BSR`.
//! - A bit-field instruction that writes takes two clocks more than the
//!   table (`BFSET` with a register and with memory, `BFINS` with memory).
//!
//! **Coprocessor.** A 68020 has an MC68881 and a 68030 an MC68882.  An
//! instruction takes the overall time of tables 8-2, 8-3, 8-6, 8-7 and 8-8.
//! The main processor's work during a floating-point operation, and the
//! overlap of two MC68882 instructions, are not modeled.
//!
//! `tests/manual_timing_020_030_tests.rs` runs each row through the core.

use super::cpu::CpuCore;
use super::timing_ext::InsnWords;
use super::timing_fpu::{fpu_cycles_6888x, fpu_transfer_cycles_6888x};
use super::types::CpuType;

/// 68020: cache case and worst case.
#[derive(Clone, Copy)]
struct Case(i32, i32);

const fn c(cache: i32, worst: i32) -> Case {
    Case(cache, worst)
}

/// 68030: one part of an instruction.
#[derive(Clone, Copy)]
struct Phase {
    head: i32,
    tail: i32,
    cache: i32,
    no_cache: i32,
    /// "X + op head": the operation's head belongs to the address's head.
    with_op: bool,
}

const fn t(head: i32, tail: i32, cache: i32, no_cache: i32) -> Phase {
    Phase {
        head,
        tail,
        cache,
        no_cache,
        with_op: false,
    }
}

const fn with_op(head: i32, tail: i32, cache: i32, no_cache: i32) -> Phase {
    Phase {
        with_op: true,
        ..t(head, tail, cache, no_cache)
    }
}

/// The address takes no time of its own.
const NO_EA: Phase = t(0, 0, 0, 0);

// Rows of the address tables.  The full index formats are named by the
// manuals' notation: B is the base (any of An, PC, Xn and their sums), I an
// index behind a memory indirection.
const ROW_REGISTER: usize = 0;
const ROW_IMMEDIATE: usize = 1;
const ROW_IMMEDIATE_LONG: usize = 2;
const ROW_INDIRECT: usize = 3;
const ROW_D16: usize = 6;
const ROW_ABSOLUTE_WORD: usize = 7;
const ROW_ABSOLUTE_LONG: usize = 8;
const ROW_INDEX: usize = 9;
const ROW_D16_INDEX: usize = 10;
const ROW_B: usize = 11;
const ROW_B_INDIRECT: usize = 14;
// Section 11.6 has rows of its own for a word displacement and a base
// register: (d16,An), ([d16,An],Xn) with three outer displacements, and
// ([d16,An],d32).
const ROW_030_D16: usize = 23;
const ROW_030_INDIRECT: usize = 24;
const ROW_030_INDIRECT_D32: usize = 27;

/// 8.2.1, fetch effective address.
const FETCH_020: [Case; 23] = [
    c(0, 0),
    c(2, 3),
    c(4, 5),
    c(4, 4),
    c(4, 4),
    c(5, 5),
    c(5, 6),
    c(4, 6),
    c(4, 7),
    c(7, 8),
    c(7, 9),
    c(7, 9),
    c(9, 12),
    c(13, 16),
    c(12, 13),
    c(14, 16),
    c(14, 17),
    c(14, 16),
    c(16, 19),
    c(16, 20),
    c(18, 20),
    c(20, 22),
    c(20, 24),
];

/// 8.2.2, fetch immediate effective address, word immediate.
const FETCH_IMM_W_020: [Case; 23] = [
    c(2, 3),
    c(4, 6),
    c(6, 8),
    c(4, 4),
    c(6, 7),
    c(5, 6),
    c(5, 7),
    c(5, 7),
    c(6, 10),
    c(9, 11),
    c(9, 12),
    c(9, 12),
    c(11, 15),
    c(15, 19),
    c(14, 16),
    c(16, 19),
    c(16, 20),
    c(16, 19),
    c(18, 22),
    c(18, 23),
    c(20, 23),
    c(22, 25),
    c(22, 27),
];

/// 8.2.2, long immediate.
const FETCH_IMM_L_020: [Case; 23] = [
    c(4, 5),
    c(6, 8),
    c(8, 10),
    c(4, 7),
    c(8, 9),
    c(7, 8),
    c(7, 10),
    c(7, 10),
    c(8, 12),
    c(11, 13),
    c(11, 15),
    c(11, 14),
    c(13, 17),
    c(17, 21),
    c(16, 18),
    c(18, 21),
    c(18, 22),
    c(18, 21),
    c(20, 24),
    c(20, 25),
    c(22, 25),
    c(24, 27),
    c(24, 29),
];

/// 8.2.3, calculate effective address.
const CALC_020: [Case; 23] = [
    c(0, 0),
    c(0, 0),
    c(0, 0),
    c(2, 2),
    c(2, 2),
    c(2, 2),
    c(2, 3),
    c(2, 3),
    c(4, 5),
    c(4, 5),
    c(6, 7),
    c(6, 7),
    c(8, 10),
    c(12, 15),
    c(11, 12),
    c(13, 15),
    c(13, 16),
    c(13, 15),
    c(15, 18),
    c(15, 19),
    c(17, 19),
    c(19, 21),
    c(19, 24),
];

/// 8.2.4, calculate immediate effective address, word immediate.
const CALC_IMM_020: [Case; 23] = [
    c(2, 3),
    c(0, 0),
    c(0, 0),
    c(2, 3),
    c(4, 5),
    c(4, 5),
    c(4, 5),
    c(4, 5),
    c(4, 6),
    c(6, 8),
    c(8, 10),
    c(8, 10),
    c(10, 13),
    c(14, 18),
    c(13, 15),
    c(15, 18),
    c(15, 19),
    c(15, 18),
    c(17, 21),
    c(17, 22),
    c(19, 22),
    c(21, 24),
    c(21, 24),
];

/// 8.2.5, jump effective address.
const JUMP_020: [Case; 23] = [
    c(0, 0),
    c(0, 0),
    c(0, 0),
    c(2, 2),
    c(0, 0),
    c(0, 0),
    c(4, 4),
    c(2, 2),
    c(2, 2),
    c(6, 6),
    c(6, 6),
    c(6, 6),
    c(8, 8),
    c(12, 12),
    c(11, 11),
    c(13, 14),
    c(13, 14),
    c(13, 14),
    c(15, 17),
    c(15, 17),
    c(17, 19),
    c(19, 21),
    c(19, 23),
];

/// MC68881/MC68882 User's Manual table 8-1: address calculation for a coprocessor operand.
const COPROCESSOR_EA: [Case; 23] = [
    c(0, 0),
    c(0, 0),
    c(0, 0),
    c(2, 2),
    c(6, 5),
    c(6, 6),
    c(2, 3),
    c(2, 3),
    c(4, 5),
    c(4, 5),
    c(6, 7),
    c(6, 7),
    c(8, 9),
    c(14, 16),
    c(11, 12),
    c(11, 12),
    c(13, 15),
    c(13, 14),
    c(13, 15),
    c(15, 17),
    c(19, 21),
    c(19, 21),
    c(21, 24),
];

/// 8.2.6, MOVE, cache case: source rows, destination columns (no immediates).
#[rustfmt::skip]
const MOVE_CACHE: [[u8; 21]; 23] = [
    [2, 4, 4, 5, 5, 4, 6, 7, 9, 8, 10, 14, 12, 14, 15, 14, 16, 17, 18, 20, 21],
    [4, 6, 6, 7, 7, 6, 8, 7, 9, 8, 10, 14, 12, 14, 15, 14, 16, 17, 18, 20, 21],
    [6, 8, 8, 9, 9, 8, 10, 9, 11, 10, 12, 16, 14, 16, 17, 16, 18, 19, 20, 22, 23],
    [6, 7, 7, 7, 7, 7, 9, 9, 11, 10, 12, 16, 14, 16, 17, 16, 18, 19, 20, 22, 23],
    [6, 7, 7, 7, 7, 7, 9, 9, 11, 10, 12, 16, 14, 16, 17, 16, 18, 19, 20, 22, 23],
    [7, 8, 8, 8, 8, 8, 10, 10, 12, 11, 13, 17, 15, 17, 18, 17, 19, 20, 21, 23, 24],
    [7, 8, 8, 8, 8, 8, 10, 10, 12, 11, 13, 17, 15, 17, 18, 17, 19, 20, 21, 23, 24],
    [6, 7, 7, 7, 7, 7, 9, 9, 11, 10, 12, 16, 14, 16, 17, 16, 18, 19, 20, 22, 23],
    [6, 7, 7, 7, 7, 7, 9, 9, 11, 10, 12, 16, 14, 16, 17, 16, 18, 19, 20, 22, 23],
    [9, 10, 10, 10, 10, 10, 12, 12, 14, 13, 15, 19, 17, 19, 20, 19, 21, 22, 23, 25, 26],
    [9, 10, 10, 10, 10, 10, 12, 12, 14, 13, 15, 19, 17, 19, 20, 19, 21, 22, 23, 25, 26],
    [9, 10, 10, 10, 10, 10, 12, 12, 14, 13, 15, 19, 17, 19, 20, 19, 21, 22, 23, 25, 26],
    [11, 12, 12, 12, 12, 12, 14, 14, 16, 15, 17, 21, 19, 21, 22, 21, 23, 24, 25, 27, 28],
    [15, 16, 16, 16, 16, 16, 18, 18, 20, 19, 21, 25, 23, 25, 26, 25, 27, 28, 29, 31, 32],
    [14, 15, 15, 15, 15, 15, 17, 17, 19, 18, 20, 24, 22, 24, 25, 24, 26, 27, 28, 30, 31],
    [16, 17, 17, 17, 17, 17, 19, 19, 21, 20, 22, 26, 24, 26, 27, 26, 28, 29, 30, 32, 33],
    [16, 17, 17, 17, 17, 17, 19, 19, 21, 20, 22, 26, 24, 26, 27, 26, 28, 29, 30, 32, 33],
    [16, 17, 17, 17, 17, 17, 19, 19, 21, 20, 22, 26, 24, 26, 27, 26, 28, 29, 30, 32, 33],
    [18, 19, 19, 19, 19, 19, 21, 21, 23, 22, 24, 28, 26, 28, 29, 28, 30, 31, 32, 34, 35],
    [18, 19, 19, 19, 19, 19, 21, 21, 23, 22, 24, 28, 26, 28, 29, 28, 30, 31, 32, 34, 35],
    [20, 21, 21, 21, 21, 21, 23, 23, 25, 24, 26, 30, 28, 30, 31, 30, 32, 33, 34, 36, 37],
    [22, 23, 23, 23, 23, 23, 25, 25, 27, 26, 28, 32, 30, 32, 33, 32, 34, 35, 36, 38, 39],
    [22, 23, 23, 23, 23, 23, 25, 25, 27, 26, 28, 32, 30, 32, 33, 32, 34, 35, 36, 38, 39],
];

/// 8.2.6, MOVE, worst case.
#[rustfmt::skip]
const MOVE_WORST: [[u8; 21]; 23] = [
    [3, 5, 5, 6, 7, 7, 9, 9, 12, 10, 14, 19, 14, 17, 20, 17, 20, 23, 22, 25, 27],
    [3, 5, 8, 6, 7, 7, 9, 9, 12, 10, 14, 19, 14, 17, 20, 17, 20, 23, 22, 25, 27],
    [5, 7, 7, 8, 9, 9, 11, 11, 14, 12, 16, 21, 16, 19, 22, 19, 22, 25, 24, 27, 29],
    [7, 9, 9, 9, 11, 11, 13, 11, 14, 12, 16, 21, 12, 19, 22, 19, 22, 25, 24, 27, 29],
    [7, 9, 9, 9, 11, 11, 13, 11, 14, 12, 16, 21, 12, 19, 22, 19, 22, 25, 24, 27, 29],
    [8, 10, 10, 10, 12, 12, 14, 12, 15, 13, 17, 22, 13, 20, 23, 20, 23, 26, 25, 28, 30],
    [9, 11, 11, 11, 13, 13, 15, 13, 16, 14, 18, 23, 14, 21, 24, 21, 24, 27, 26, 29, 31],
    [8, 10, 10, 10, 12, 12, 14, 12, 15, 13, 17, 22, 13, 20, 23, 20, 23, 26, 27, 28, 30],
    [10, 12, 12, 12, 14, 14, 16, 14, 17, 15, 19, 24, 15, 22, 25, 22, 25, 28, 29, 30, 32],
    [11, 13, 13, 13, 15, 15, 17, 15, 18, 16, 20, 25, 16, 23, 26, 23, 26, 29, 30, 31, 33],
    [12, 14, 14, 14, 16, 16, 18, 16, 19, 17, 21, 26, 17, 24, 27, 24, 27, 30, 31, 32, 34],
    [12, 14, 14, 14, 16, 16, 18, 16, 19, 17, 21, 26, 17, 24, 27, 24, 27, 30, 31, 32, 34],
    [15, 17, 17, 17, 19, 19, 21, 19, 22, 20, 24, 29, 20, 27, 30, 27, 30, 33, 34, 35, 37],
    [19, 21, 21, 21, 23, 23, 25, 23, 26, 24, 28, 33, 24, 31, 34, 31, 34, 37, 38, 39, 41],
    [16, 18, 18, 18, 20, 20, 22, 20, 23, 21, 25, 30, 21, 28, 31, 28, 31, 34, 35, 36, 38],
    [19, 21, 21, 21, 23, 23, 25, 23, 26, 24, 28, 33, 24, 31, 34, 31, 34, 37, 38, 39, 41],
    [20, 22, 22, 22, 24, 24, 26, 24, 27, 25, 29, 34, 25, 32, 35, 32, 35, 38, 39, 40, 42],
    [19, 21, 21, 21, 23, 23, 25, 23, 26, 24, 28, 33, 24, 31, 34, 31, 34, 37, 38, 39, 41],
    [22, 24, 24, 24, 26, 26, 28, 26, 29, 27, 31, 36, 27, 34, 37, 34, 37, 40, 41, 42, 44],
    [23, 25, 25, 25, 27, 27, 29, 27, 30, 28, 32, 37, 28, 35, 38, 35, 38, 41, 42, 43, 45],
    [23, 25, 25, 25, 27, 27, 29, 27, 30, 28, 32, 37, 28, 35, 38, 35, 38, 41, 42, 43, 45],
    [25, 27, 27, 27, 29, 29, 31, 29, 32, 30, 34, 39, 30, 37, 40, 37, 40, 43, 44, 45, 47],
    [27, 29, 29, 29, 31, 31, 33, 31, 34, 32, 36, 41, 32, 39, 42, 39, 42, 45, 46, 47, 49],
];

/// 11.6.1, fetch effective address.
const FETCH_030: [Phase; 28] = [
    NO_EA,
    t(2, 0, 2, 2),
    t(4, 0, 4, 4),
    t(1, 1, 3, 3),
    t(0, 1, 3, 3),
    t(2, 2, 4, 4),
    t(2, 2, 4, 4),
    t(2, 2, 4, 4),
    t(1, 0, 4, 5),
    t(4, 2, 6, 6),
    t(4, 0, 6, 7),
    t(4, 0, 6, 7),
    t(4, 0, 8, 10),
    t(4, 0, 12, 13),
    t(4, 0, 10, 10),
    t(4, 0, 12, 13),
    t(4, 0, 12, 14),
    t(4, 0, 12, 13),
    t(4, 0, 14, 16),
    t(4, 0, 14, 17),
    t(4, 0, 16, 17),
    t(4, 0, 18, 20),
    t(4, 0, 18, 21),
    t(2, 0, 6, 7),
    t(2, 0, 10, 10),
    t(2, 0, 12, 13),
    t(2, 0, 12, 14),
    t(2, 0, 12, 14),
];

/// 11.6.2, fetch immediate effective address, word immediate.
const FETCH_IMM_W_030: [Phase; 28] = [
    with_op(2, 0, 2, 2),
    with_op(4, 0, 4, 4),
    with_op(6, 0, 6, 6),
    t(1, 1, 3, 4),
    t(2, 1, 5, 5),
    t(2, 2, 4, 4),
    t(2, 0, 4, 5),
    t(4, 2, 6, 6),
    t(3, 0, 6, 7),
    t(6, 2, 8, 8),
    t(6, 0, 8, 9),
    t(6, 0, 8, 9),
    t(6, 0, 10, 12),
    t(10, 0, 14, 16),
    t(6, 0, 12, 12),
    t(6, 0, 14, 15),
    t(6, 0, 14, 16),
    t(6, 0, 14, 15),
    t(6, 0, 16, 18),
    t(6, 0, 16, 19),
    t(6, 0, 18, 19),
    t(6, 0, 20, 22),
    t(6, 0, 20, 23),
    t(4, 0, 8, 9),
    t(4, 0, 12, 12),
    t(4, 0, 14, 15),
    t(4, 0, 14, 16),
    t(4, 0, 14, 16),
];

/// 11.6.2, long immediate.
const FETCH_IMM_L_030: [Phase; 28] = [
    with_op(4, 0, 4, 4),
    with_op(6, 0, 6, 6),
    with_op(8, 0, 8, 8),
    t(1, 0, 4, 5),
    t(4, 1, 7, 7),
    t(2, 0, 4, 5),
    t(4, 0, 6, 8),
    t(6, 2, 8, 8),
    t(5, 0, 8, 9),
    t(8, 2, 10, 10),
    t(8, 0, 10, 11),
    t(8, 0, 10, 11),
    t(8, 0, 12, 14),
    t(12, 0, 16, 18),
    t(8, 0, 14, 14),
    t(8, 0, 16, 17),
    t(8, 0, 16, 18),
    t(8, 0, 16, 17),
    t(8, 0, 18, 20),
    t(8, 0, 18, 21),
    t(8, 0, 20, 21),
    t(8, 0, 22, 24),
    t(8, 0, 22, 25),
    t(6, 0, 10, 11),
    t(6, 0, 14, 14),
    t(6, 0, 16, 17),
    t(6, 0, 16, 18),
    t(6, 0, 16, 18),
];

/// 11.6.3, calculate effective address.
const CALC_030: [Phase; 28] = [
    NO_EA,
    NO_EA,
    NO_EA,
    with_op(2, 0, 2, 2),
    t(0, 0, 2, 2),
    with_op(2, 0, 2, 2),
    with_op(2, 0, 2, 2),
    with_op(2, 0, 2, 2),
    with_op(4, 0, 4, 4),
    with_op(4, 0, 4, 4),
    with_op(6, 0, 6, 6),
    with_op(6, 0, 6, 6),
    t(4, 0, 8, 9),
    t(4, 0, 12, 12),
    t(4, 0, 10, 10),
    t(4, 0, 12, 13),
    t(4, 0, 12, 13),
    t(4, 0, 12, 13),
    t(4, 0, 14, 16),
    t(4, 0, 14, 16),
    t(4, 0, 16, 17),
    t(4, 0, 18, 20),
    t(4, 0, 18, 20),
    t(2, 0, 6, 6),
    t(2, 0, 10, 10),
    t(2, 0, 12, 13),
    t(2, 0, 12, 13),
    t(2, 0, 12, 13),
];

/// 11.6.4, calculate immediate effective address, word immediate.
const CALC_IMM_030: [Phase; 28] = [
    with_op(2, 0, 2, 2),
    NO_EA,
    NO_EA,
    with_op(2, 0, 2, 2),
    t(2, 0, 4, 4),
    with_op(2, 0, 2, 2),
    with_op(4, 0, 4, 4),
    with_op(4, 0, 4, 4),
    with_op(6, 0, 6, 6),
    with_op(6, 0, 6, 6),
    with_op(8, 0, 8, 8),
    with_op(8, 0, 8, 8),
    t(6, 0, 10, 11),
    t(6, 0, 14, 15),
    t(6, 0, 12, 12),
    t(6, 0, 14, 15),
    t(6, 0, 14, 15),
    t(6, 0, 14, 15),
    t(6, 0, 16, 18),
    t(6, 0, 16, 18),
    t(6, 0, 18, 19),
    t(6, 0, 20, 22),
    t(6, 0, 20, 22),
    t(4, 0, 8, 8),
    t(4, 0, 12, 12),
    t(4, 0, 14, 15),
    t(4, 0, 14, 15),
    t(4, 0, 14, 16),
];

/// 11.6.5, jump effective address.
const JUMP_030: [Phase; 28] = [
    NO_EA,
    NO_EA,
    NO_EA,
    with_op(2, 0, 2, 2),
    NO_EA,
    NO_EA,
    with_op(4, 0, 4, 4),
    with_op(2, 0, 2, 2),
    with_op(2, 0, 2, 2),
    with_op(6, 0, 6, 6),
    with_op(6, 0, 6, 6),
    with_op(6, 0, 6, 6),
    t(4, 0, 8, 9),
    t(4, 0, 12, 13),
    t(4, 0, 10, 10),
    t(4, 0, 12, 12),
    t(4, 0, 12, 12),
    t(4, 0, 12, 13),
    t(4, 0, 14, 15),
    t(4, 0, 14, 15),
    t(4, 0, 16, 17),
    t(4, 0, 18, 19),
    t(4, 0, 18, 19),
    t(2, 0, 6, 6),
    t(2, 0, 10, 10),
    t(2, 0, 12, 12),
    t(2, 0, 12, 12),
    t(2, 0, 12, 12),
];

/// 11.6.6, MOVE to the destination of the row, from memory or an immediate.
const MOVE_030: [Phase; 28] = [
    NO_EA,
    NO_EA,
    NO_EA,
    t(2, 0, 4, 5),
    t(2, 0, 4, 5),
    t(2, 0, 4, 5),
    t(2, 0, 4, 5),
    t(2, 0, 4, 5),
    t(0, 0, 6, 7),
    t(4, 0, 6, 7),
    t(2, 0, 8, 9),
    t(4, 0, 8, 9),
    t(4, 0, 10, 12),
    t(4, 0, 14, 16),
    t(4, 0, 10, 11),
    t(4, 0, 12, 14),
    t(4, 0, 14, 16),
    t(4, 0, 12, 14),
    t(4, 0, 14, 17),
    t(4, 0, 16, 19),
    t(4, 0, 16, 18),
    t(4, 0, 18, 21),
    t(4, 0, 20, 23),
    t(2, 0, 8, 9),
    t(2, 0, 10, 11),
    t(2, 0, 12, 14),
    t(2, 0, 14, 16),
    t(2, 0, 14, 16),
];

/// Row of a full index format for the 68020's tables.
fn full_row(word: u16) -> usize {
    // Displacement sizes: null, word, long.
    let base = (usize::from(word >> 4) & 3).saturating_sub(1);
    let outer = (usize::from(word) & 3).saturating_sub(1);
    let base_register = word & 0x80 == 0;
    let index = word & 0x40 == 0;
    if word & 7 != 0 {
        ROW_B_INDIRECT + 3 * base + outer
    } else if base == 1 && base_register && index {
        ROW_D16_INDEX
    } else {
        ROW_B + base
    }
}

/// Row of a full index format for the 68030's tables.
fn full_row_030(word: u16) -> usize {
    let own = word & 0x80 == 0 && (word >> 4) & 3 == 2;
    let index = word & 0x40 == 0;
    let outer = usize::from(word) & 3;
    match word & 7 {
        0 if own && !index => ROW_030_D16,
        3 if own && !index => ROW_030_INDIRECT_D32,
        // With the index suppressed, or behind the indirection.
        1..=7 if own && (!index || word & 4 != 0) => ROW_030_INDIRECT + outer - 1,
        _ => full_row(word),
    }
}

/// Which table gives the time of the effective address.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ea {
    None,
    Fetch,
    /// With an immediate, or the second word of the instruction, to fetch.
    FetchImmediate,
    FetchImmediateLong,
    Calculate,
    CalculateImmediate,
    Jump,
}

/// An instruction: the address table and the operation on each CPU.
#[derive(Clone, Copy)]
struct Row {
    ea: Ea,
    m68020: Case,
    m68030: Phase,
}

const fn row(ea: Ea, m68020: Case, m68030: Phase) -> Row {
    Row { ea, m68020, m68030 }
}

const REGISTER: Row = row(Ea::None, c(2, 3), t(2, 0, 2, 2));

/// Row of an address field in the tables of the 68020 and of the 68030.
/// `index` is its extension word when it has one.
fn address_row(mode: u16, reg: u16, long: bool, index: u16) -> (usize, usize) {
    let row = match (mode, reg) {
        (0 | 1, _) => ROW_REGISTER,
        (2..=4, _) => ROW_INDIRECT + usize::from(mode) - 2,
        (5, _) | (7, 2) => ROW_D16,
        (7, 0) => ROW_ABSOLUTE_WORD,
        (7, 1) => ROW_ABSOLUTE_LONG,
        (7, 4) if long => ROW_IMMEDIATE_LONG,
        (7, 4) => ROW_IMMEDIATE,
        _ if index & 0x0100 != 0 => return (full_row(index), full_row_030(index)),
        _ => ROW_INDEX,
    };
    (row, row)
}

fn has_index(mode: u16, reg: u16) -> bool {
    mode == 6 || (mode == 7 && reg == 3)
}

/// 8.2.8 and 11.6.8: `<ea>` to a data register.
const fn to_register(register: bool) -> Row {
    row(Ea::Fetch, c(2, 3), t(if register { 2 } else { 0 }, 0, 2, 2))
}

/// 8.2.8, 8.2.9 and 11.6.8, 11.6.9: an operand that is read and written.
const fn modify(ea: Ea) -> Row {
    row(ea, c(4, 6), t(0, 1, 3, 4))
}

const fn when(condition: bool, yes: i32, no: i32) -> i32 {
    if condition { yes } else { no }
}

impl CpuCore {
    /// Tables 8.2.7 to 8.2.18 and 11.6.7 to 11.6.18.  `None` for what they
    /// do not list.
    fn row_020(&self, op: u16, raw: i32) -> Option<Row> {
        let mode = (op >> 3) & 7;
        let reg = op & 7;
        let size = (op >> 6) & 3;
        let register = mode <= 1;
        let words = &self.timing_ext.words;
        Some(match op >> 12 {
            0x0 => {
                if op == 0x0CFC || op == 0x0EFC {
                    // CAS2
                    if self.flag_z() {
                        row(Ea::None, c(25, 28), t(2, 0, 24, 26))
                    } else {
                        row(Ea::None, c(22, 25), t(2, 0, 24, 24))
                    }
                } else if op & 0x0138 == 0x0108 {
                    match (op >> 6) & 3 {
                        0 => row(Ea::None, c(12, 12), t(2, 0, 10, 10)), // MOVEP.W from memory
                        1 => row(Ea::None, c(18, 18), t(2, 0, 14, 14)), // MOVEP.L from memory
                        2 => row(Ea::None, c(11, 11), t(4, 0, 10, 10)), // MOVEP.W to memory
                        _ => row(Ea::None, c(17, 17), t(4, 0, 14, 14)), // MOVEP.L to memory
                    }
                } else if op & 0x0100 != 0 || op & 0x0F00 == 0x0800 {
                    // BTST, BCHG, BCLR, BSET
                    let clocks = when(size == 0, 4, 6);
                    if mode == 0 {
                        row(Ea::None, c(4, 5), t(clocks, 0, clocks, clocks))
                    } else {
                        let ea = if op & 0x0100 != 0 {
                            Ea::Fetch
                        } else {
                            Ea::FetchImmediate
                        };
                        row(ea, c(4, 5), t(0, 0, clocks, clocks))
                    }
                } else if op & 0x09C0 == 0x08C0 {
                    // CAS
                    if self.flag_z() {
                        row(Ea::CalculateImmediate, c(15, 16), t(1, 0, 13, 13))
                    } else {
                        row(Ea::CalculateImmediate, c(12, 13), t(1, 0, 11, 11))
                    }
                } else if op & 0x0F00 == 0x0E00 {
                    // MOVES
                    if words.operand & 0x0800 != 0 {
                        row(Ea::CalculateImmediate, c(5, 7), t(2, 1, 5, 6))
                    } else {
                        row(Ea::CalculateImmediate, c(7, 8), t(3, 0, 7, 7))
                    }
                } else if op & 0xFFF0 == 0x06C0 {
                    row(Ea::None, c(32, 35), t(0, 0, 32, 35)) // RTM, type 1
                } else if op & 0xFFC0 == 0x06C0 {
                    row(Ea::FetchImmediate, c(57, 64), t(0, 0, 57, 64)) // CALLM, type 1
                } else if size == 3 {
                    // CMP2, CHK2
                    let clocks = when(words.operand & 0x0800 != 0, 18, 20);
                    row(Ea::FetchImmediate, c(18, 18), t(2, 0, clocks, clocks))
                } else if mode == 7 && reg == 4 {
                    row(Ea::None, c(12, 15), t(4, 0, 12, 14)) // to CCR, SR
                } else {
                    // ADDI, ANDI, CMPI, EORI, ORI, SUBI
                    let ea = if size == 2 {
                        Ea::FetchImmediateLong
                    } else {
                        Ea::FetchImmediate
                    };
                    if register {
                        Row { ea, ..REGISTER }
                    } else if op & 0x0F00 == 0x0C00 {
                        row(ea, c(2, 3), t(0, 0, 2, 2))
                    } else {
                        modify(ea)
                    }
                }
            }
            0x4 => match op & 0x0FC0 {
                0x00C0 | 0x02C0 if mode == 0 => row(Ea::None, c(4, 5), t(2, 0, 4, 4)),
                0x00C0 | 0x02C0 => row(Ea::Calculate, c(5, 7), t(2, 0, 4, 5)), // from SR, CCR
                0x04C0 => row(Ea::Fetch, c(4, 5), t(when(mode == 0, 4, 0), 0, 4, 4)), // to CCR
                0x06C0 => row(Ea::Fetch, c(8, 11), t(0, 0, 8, 10)),            // to SR
                0x0800 if mode == 0 => row(Ea::None, c(6, 6), t(0, 0, 6, 6)),  // NBCD
                0x0800 if mode == 1 => row(Ea::None, c(6, 10), t(2, 0, 6, 7)), // LINK.L
                0x0840 if mode == 0 => row(Ea::None, c(4, 4), t(4, 0, 4, 4)),  // SWAP
                0x0840 if mode > 1 => row(Ea::Calculate, c(5, 6), t(0, 2, 4, 4)), // PEA
                0x0880 | 0x08C0 | 0x09C0 if mode == 0 => {
                    row(Ea::None, c(4, 4), t(4, 0, 4, 4)) // EXT, EXTB
                }
                0x0880 | 0x08C0 => {
                    let n = words.operand.count_ones() as i32; // MOVEM to memory
                    let clocks = 4 + 2 * n;
                    row(
                        Ea::CalculateImmediate,
                        c(4 + 3 * n, 5 + 3 * n),
                        t(2, 0, clocks, clocks),
                    )
                }
                0x0C80 | 0x0CC0 => {
                    let n = words.operand.count_ones() as i32; // MOVEM from memory
                    let clocks = 8 + 4 * n;
                    row(
                        Ea::CalculateImmediate,
                        c(clocks, clocks + 1),
                        t(2, 0, clocks, clocks),
                    )
                }
                0x0AC0 if mode == 0 => row(Ea::None, c(4, 4), t(4, 0, 4, 4)), // TAS
                0x0AC0 => row(Ea::Calculate, c(12, 13), t(3, 0, 12, 12)),
                0x0A00..=0x0A80 => row(Ea::Fetch, c(2, 3), t(0, 0, 2, 2)), // TST
                0x0C00 => row(Ea::FetchImmediate, c(43, 44), t(2, 0, 44, 44)), // MUL.L
                0x0C40 => {
                    let signed = when(words.operand & 0x0800 != 0, 12, 0); // DIV.L
                    let clocks = 78 + signed;
                    row(
                        Ea::FetchImmediate,
                        c(clocks, clocks + 1),
                        t(when(mode == 0, 6, 0), 0, clocks, clocks),
                    )
                }
                0x0E40 => match op & 0x3F {
                    0x10..=0x17 => row(Ea::None, c(5, 7), t(0, 0, 4, 5)), // LINK.W
                    0x18..=0x1F => row(Ea::None, c(6, 7), t(0, 0, 5, 5)), // UNLK
                    0x20..=0x2F => row(Ea::None, c(2, 3), t(4, 0, 4, 4)), // MOVE USP
                    0x30 => row(Ea::None, c(518, 519), t(0, 0, 518, 518)), // RESET
                    0x31 => row(Ea::None, c(2, 3), t(0, 0, 2, 2)),        // NOP
                    0x32 => row(Ea::None, c(8, 8), t(0, 0, 8, 8)),        // STOP
                    // RTE: the handler's count names the stack frame.
                    0x33 => match raw {
                        15 => row(Ea::None, c(16, 39), t(1, 0, 12, 12)), // throwaway
                        31 => row(Ea::None, c(32, 33), t(1, 0, 26, 26)), // coprocessor
                        42 => row(Ea::None, c(43, 45), t(1, 0, 36, 26)), // short bus fault
                        91 => row(Ea::None, c(92, 94), t(1, 0, 76, 76)), // long bus fault
                        _ => row(Ea::None, c(21, 24), t(1, 0, 18, 20)),
                    },
                    0x34 => row(Ea::None, c(10, 12), t(2, 0, 10, 12)), // RTD
                    0x35 => row(Ea::None, c(10, 12), t(1, 0, 9, 11)),  // RTS
                    0x36 => row(Ea::None, c(4, 5), t(4, 0, 4, 4)),     // TRAPV
                    0x37 => row(Ea::None, c(14, 15), t(1, 0, 12, 14)), // RTR
                    0x3A => row(Ea::None, c(6, 7), t(6, 0, 6, 6)),     // MOVEC from
                    // MOVEC to SFC, DFC and CACR, and to the others.
                    0x3B if words.operand & 0x0FFF <= 2 => {
                        row(Ea::None, c(12, 13), t(4, 0, 12, 12))
                    }
                    0x3B => row(Ea::None, c(12, 13), t(6, 0, 6, 6)),
                    _ => return None,
                },
                0x0E80 => row(Ea::Jump, c(5, 11), t(0, 0, 4, 7)), // JSR
                0x0EC0 => row(Ea::Jump, c(4, 7), t(4, 0, 4, 6)),  // JMP
                _ if op & 0x01C0 == 0x01C0 => row(Ea::Calculate, c(2, 3), t(2, 0, 2, 2)), // LEA
                _ if op & 0x0140 == 0x0100 => {
                    row(Ea::Fetch, c(8, 8), t(when(mode == 0, 8, 0), 0, 8, 8)) // CHK
                }
                // CLR, NEG, NEGX, NOT
                0x0000..=0x0680 if mode == 0 => REGISTER,
                0x0200..=0x0280 => modify(Ea::Calculate),
                0x0000..=0x0680 => modify(Ea::Fetch),
                _ => return None,
            },
            0x5 if size != 3 => {
                if register {
                    REGISTER // ADDQ, SUBQ
                } else {
                    modify(Ea::Fetch)
                }
            }
            0x5 => match (mode, reg) {
                (0, _) => row(Ea::None, c(4, 4), t(4, 0, 4, 4)), // Scc
                // DBcc: condition true, count expired, loop.
                (1, _) if self.test_condition(((op >> 8) & 15) as u8) => {
                    row(Ea::None, c(6, 7), t(6, 0, 6, 8))
                }
                (1, _) if self.d(usize::from(reg)) as u16 == 0xFFFF => {
                    row(Ea::None, c(10, 10), t(10, 0, 10, 13))
                }
                (1, _) => row(Ea::None, c(6 + self.refill_020(), 9), t(6, 0, 6, 8)),
                // TRAPcc that does not trap.
                (7, 2) => row(Ea::None, c(6, 7), t(6, 0, 6, 6)),
                (7, 3) => row(Ea::None, c(8, 10), t(8, 0, 8, 8)),
                (7, 4) => row(Ea::None, c(4, 5), t(4, 0, 4, 4)),
                _ => row(Ea::Calculate, c(6, 6), t(0, 1, 5, 5)), // Scc
            },
            0x6 => match ((op >> 8) & 15, op as u8) {
                (1, _) => row(Ea::None, c(7 + self.refill_020(), 13), t(2, 0, 6, 9)), // BSR
                _ if self.change_of_flow => {
                    row(Ea::None, c(6 + self.refill_020(), 9), t(6, 0, 6, 8))
                }
                (_, 0) => row(Ea::None, c(6, 7), t(6, 0, 6, 6)),
                (_, 0xFF) => row(Ea::None, c(6, 9), t(6, 0, 6, 8)),
                _ => row(Ea::None, c(4, 5), t(4, 0, 4, 4)),
            },
            0x7 => REGISTER, // MOVEQ
            0x8 | 0x9 | 0xB..=0xD => return self.row_020_dyadic(op),
            0xE if op & 0x08C0 == 0x08C0 => {
                // Bit fields: in a register, within four bytes, five bytes.
                let span = match mode {
                    0 => 0,
                    _ if !self.bitfield_mem_wide_span => 1,
                    _ => 2,
                };
                let (m68020, m68030) = match (op >> 8) & 7 {
                    0 => ([c(6, 7), c(11, 12), c(15, 16)], [8, 10, 14]), // BFTST
                    1 | 3 => ([c(8, 8), c(13, 13), c(18, 18)], [10, 12, 18]), // BFEXTU, BFEXTS
                    5 => ([c(18, 18), c(24, 24), c(32, 32)], [20, 22, 28]), // BFFFO
                    // The 68020 has two more than the manual, see "Measured".
                    7 => ([c(12, 12), c(16, 17), c(22, 23)], [12, 12, 18]), // BFINS
                    _ => ([c(14, 14), c(18, 18), c(26, 26)], [14, 14, 22]), // BFCHG, BFCLR, BFSET
                };
                let clocks = m68030[span];
                if span == 0 {
                    row(Ea::None, m68020[0], t(clocks, 0, clocks, clocks))
                } else {
                    row(
                        Ea::CalculateImmediate,
                        m68020[span],
                        t(6, 0, clocks, clocks),
                    )
                }
            }
            0xE => return Some(self.row_020_shift(op)),
            _ => return None,
        })
    }

    fn row_020_dyadic(&self, op: u16) -> Option<Row> {
        let group = op >> 12;
        let opmode = (op >> 6) & 7;
        let mode = (op >> 3) & 7;
        let register = mode <= 1;
        Some(match (group, opmode, mode) {
            (0x8 | 0xC, 4, 0) => row(Ea::None, c(4, 5), t(0, 0, 4, 4)), // SBCD, ABCD
            (0x8 | 0xC, 4, 1) => row(Ea::None, c(16, 17), t(2, 1, 13, 14)),
            (0x8, 5, 0) => row(Ea::None, c(6, 7), t(6, 0, 6, 6)), // PACK
            (0x8, 6, 0) => row(Ea::None, c(8, 9), t(8, 0, 8, 8)), // UNPK
            (0x8, 5 | 6, 1) => row(Ea::None, c(13, 13), t(2, 1, 11, 11)),
            (0x9 | 0xD, 4..=6, 0) => REGISTER, // ADDX, SUBX
            (0x9 | 0xD, 4..=6, 1) => row(Ea::None, c(12, 13), t(2, 1, 9, 10)),
            (0xB, 4..=6, 0) => REGISTER, // EOR
            (0xB, 4..=6, 1) => row(Ea::None, c(9, 10), t(0, 0, 8, 8)), // CMPM
            (0xC, 5 | 6, 0 | 1) => row(Ea::None, c(2, 3), t(4, 0, 4, 4)), // EXG
            (0xC, 3 | 7, _) => row(Ea::Fetch, c(27, 28), t(2, 0, 28, 28)), // MUL.W
            (0x8, 3, _) => row(Ea::Fetch, c(44, 44), t(when(register, 2, 0), 0, 44, 44)),
            (0x8, 7, _) => row(Ea::Fetch, c(56, 57), t(when(register, 2, 0), 0, 56, 56)),
            // ADDA, SUBA, CMPA
            (0xB, 3 | 7, _) => row(Ea::Fetch, c(4, 4), t(when(register, 4, 0), 0, 4, 4)),
            (_, 3, _) => row(Ea::Fetch, c(2, 3), t(when(register, 4, 0), 0, 4, 4)),
            (_, 0..=2 | 7, _) => to_register(register),
            _ => modify(Ea::Fetch),
        })
    }

    fn row_020_shift(&self, op: u16) -> Row {
        let left = op & 0x0100 != 0;
        if op & 0x00C0 == 0x00C0 {
            let (m68020, clocks) = match (op >> 9) & 3 {
                0 if left => (c(6, 7), 6), // ASL
                3 => (c(7, 7), 6),         // ROL, ROR
                _ => (c(5, 6), 4),         // ASR, LSL, LSR, ROXL, ROXR
            };
            return row(Ea::Fetch, m68020, t(0, 0, clocks, clocks));
        }
        let dynamic = op & 0x0020 != 0;
        // The 68030 takes longer for a count above the operand size.
        let beyond = dynamic && {
            let bits = 8 << ((op >> 6) & 3);
            self.dar_save[usize::from(op >> 9) & 7] & 63 > bits
        };
        match (op >> 3) & 3 {
            0 if left && dynamic => row(Ea::None, c(8, 8), t(4, 0, 8, 8)), // ASL
            0 if left => row(Ea::None, c(8, 8), t(2, 0, 6, 6)),
            0 if beyond => row(Ea::None, c(6, 6), t(10, 0, 10, 10)), // ASR
            0 if dynamic => row(Ea::None, c(6, 6), t(6, 0, 6, 6)),
            0 => row(Ea::None, c(6, 6), t(4, 0, 4, 4)),
            1 if beyond => row(Ea::None, c(6, 6), t(8, 0, 8, 8)), // LSL, LSR
            1 if dynamic => row(Ea::None, c(6, 6), t(6, 0, 6, 6)),
            1 => row(Ea::None, c(4, 4), t(4, 0, 4, 4)),
            2 => row(Ea::None, c(12, 12), t(10, 0, 12, 12)), // ROXL, ROXR
            _ if dynamic => row(Ea::None, c(8, 8), t(6, 0, 8, 8)), // ROL, ROR
            _ => row(Ea::None, c(8, 8), t(4, 0, 6, 6)),
        }
    }

    /// 8.2.17 and 11.6.17: instructions that took an exception.  `None` for
    /// the vectors without a figure for the whole path (the zero divide, and
    /// CHK on the 68020).
    fn exception_row_020(&self, op: u16, vector: i32) -> Option<Row> {
        Some(match vector {
            4 | 8 | 10 | 11 => row(Ea::None, c(20, 27), t(0, 0, 18, 20)),
            6 if self.is_030_timing() => {
                let ea = if op >> 12 == 0 {
                    return Some(row(Ea::FetchImmediate, c(0, 0), t(2, 0, 40, 42))); // CHK2
                } else {
                    Ea::Fetch
                };
                row(ea, c(0, 0), t(when(op & 0x38 == 0, 4, 0), 0, 28, 30))
            }
            7 if op == 0x4E76 => row(Ea::None, c(25, 32), t(2, 0, 22, 24)), // TRAPV
            // FTRAPcc, table 8-7.
            7 if op >> 12 == 0xF => match op & 7 {
                2 => row(Ea::None, c(41, 45), t(0, 0, 41, 45)),
                3 => row(Ea::None, c(43, 52), t(0, 0, 43, 52)),
                _ => row(Ea::None, c(39, 47), t(0, 0, 39, 47)),
            },
            7 => match op & 7 {
                2 => row(Ea::None, c(25, 33), t(5, 0, 24, 26)), // TRAPcc.W
                3 => row(Ea::None, c(25, 33), t(6, 0, 26, 28)), // TRAPcc.L
                _ => row(Ea::None, c(25, 32), t(2, 0, 22, 24)),
            },
            _ => return None,
        })
    }

    /// What a taken branch from the cache takes beyond the 68020's table.
    /// See "Measured" at the top of this file.
    fn refill_020(&self) -> i32 {
        i32::from(self.ppc.is_multiple_of(4))
    }

    fn is_030_timing(&self) -> bool {
        matches!(self.cpu_type, CpuType::M68030 | CpuType::M68EC030)
    }

    /// Tables 8-2, 8-3 and 8-6 to 8-8 of the coprocessors' manual, with the
    /// address calculation of table 8-1.
    fn coprocessor_clocks(&self, op: u16, cached: bool) -> Option<i32> {
        let mc68882 = self.is_030_timing();
        let mode = (op >> 3) & 7;
        let reg = op & 7;
        let pick = |case: Case| if cached { case.0 } else { case.1 };
        let words = &self.timing_ext.words;
        let ea = || {
            let index = if has_index(mode, reg) {
                words.index[0]
            } else {
                0
            };
            let (row, _) = address_row(mode, reg, false, index);
            pick(COPROCESSOR_EA[row])
        };
        match (op >> 6) & 7 {
            0 => {
                let w2 = words.operand;
                let list = if w2 & 0x0800 != 0 {
                    self.d(usize::from(w2 >> 4) & 7) as u8
                } else {
                    w2 as u8
                };
                let between_registers = w2 >> 13 == 0 || w2 & 0xFC00 == 0x5C00;
                let clocks = match fpu_cycles_6888x(mc68882, op, w2) {
                    Some(clocks) => clocks,
                    None => pick(
                        fpu_transfer_cycles_6888x(mc68882, op, w2, list.count_ones() as u8)
                            .map(|(a, b)| c(a, b))?,
                    ),
                };
                Some(clocks + if between_registers { 0 } else { ea() })
            }
            1 => Some(match (mode, reg) {
                (0, _) => pick(c(18, 21)), // FScc
                // FDBcc: loop, count expired, condition true.
                (1, _) if self.change_of_flow => pick(c(20, 26)),
                (1, _) if words.operand == 0 => pick(c(24, 32)),
                (1, _) => pick(c(20, 24)),
                (3 | 4, _) => pick(c(22, 25)) - i32::from(words.operand == 0),
                (7, 2) => pick(c(20, 23)), // FTRAPcc that does not trap
                (7, 3) => pick(c(22, 27)),
                (7, 4) => pick(c(18, 22)),
                _ => pick(c(20, 23)) + ea(),
            }),
            // FBcc, FNOP
            2 => Some(pick(if self.change_of_flow {
                c(20, 23)
            } else {
                c(18, 19)
            })),
            3 => Some(pick(if self.change_of_flow {
                c(20, 23)
            } else {
                c(18, 21)
            })),
            // FSAVE and FRESTORE of a null or an idle frame.
            4 | 5 => {
                let save = op & 0x40 == 0;
                let base = match (save, self.fpu_just_reset, mc68882) {
                    (true, true, _) => c(16, 18),
                    (true, false, false) => c(52, 54),
                    (true, false, true) => c(100, 102),
                    (false, true, _) => c(21, 22),
                    (false, false, false) => c(57, 58),
                    (false, false, true) => c(105, 106),
                };
                Some(pick(base) + ea())
            }
            _ => None,
        }
    }

    /// Clocks of the 68020 or 68030 instruction that just retired.  `raw` is
    /// the handler's 68000 count, for what the manuals do not list;
    /// `cached` says whether all its words were in the instruction cache.
    pub(crate) fn cycles_020(&mut self, raw: i32, cached: bool) -> i32 {
        let op = self.ir as u16;
        let tail = self.timing_ext.words.tail;
        let unlisted = ((raw * 5 + 7) / 8).max(2);
        let entry = if let Some(vector) = self.instruction_exception_vector {
            self.exception_row_020(op, vector as i32)
        } else if op & 0xFE00 == 0xF200 {
            return self.coprocessor_clocks(op, cached).unwrap_or(unlisted);
        } else if matches!(op >> 12, 1..=3) {
            return self.move_clocks_020(op, cached, tail);
        } else {
            self.row_020(op, raw)
        };
        let Some(entry) = entry else {
            return unlisted;
        };
        let (mode, reg) = ((op >> 3) & 7, op & 7);
        // The size matters for an immediate operand only.
        let long = match op >> 12 {
            // MULx.L and DIVx.L, CHK.L, and the one-operand instructions.
            0x4 => op & 0x0F80 == 0x0C00 || op & 0x01C0 == 0x0100 || op & 0x01C0 == 0x0080,
            _ if op & 0x00C0 == 0x00C0 => op & 0x0100 != 0 && matches!(op >> 12, 0x9 | 0xB | 0xD),
            _ => op & 0x00C0 == 0x0080,
        };
        let index = if has_index(mode, reg) {
            self.timing_ext.words.index[0]
        } else {
            0
        };
        let (row_020, row_030) = address_row(mode, reg, long, index);
        if self.is_030_timing() {
            let address = match entry.ea {
                Ea::None => None,
                Ea::Fetch => Some(FETCH_030[row_030]),
                Ea::FetchImmediate => Some(FETCH_IMM_W_030[row_030]),
                Ea::FetchImmediateLong => Some(FETCH_IMM_L_030[row_030]),
                Ea::Calculate => Some(CALC_030[row_030]),
                Ea::CalculateImmediate => Some(CALC_IMM_030[row_030]),
                Ea::Jump => Some(JUMP_030[row_030]),
            };
            self.overlap_030(address, entry.m68030, cached, tail)
        } else {
            let address = match entry.ea {
                Ea::None => c(0, 0),
                Ea::Fetch => FETCH_020[row_020],
                Ea::FetchImmediate => FETCH_IMM_W_020[row_020],
                Ea::FetchImmediateLong => FETCH_IMM_L_020[row_020],
                Ea::Calculate => CALC_020[row_020],
                Ea::CalculateImmediate => CALC_IMM_020[row_020],
                Ea::Jump => JUMP_020[row_020],
            };
            if cached {
                address.0 + entry.m68020.0
            } else {
                address.1 + entry.m68020.1
            }
        }
    }

    /// 8.2.6 and 11.6.6.
    fn move_clocks_020(&mut self, op: u16, cached: bool, tail: i32) -> i32 {
        let (mode, reg) = ((op >> 3) & 7, op & 7);
        let (to_mode, to_reg) = ((op >> 6) & 7, (op >> 9) & 7);
        let InsnWords { index, .. } = self.timing_ext.words;
        let second = usize::from(has_index(mode, reg));
        let (from_020, from_030) = address_row(mode, reg, op >> 12 == 2, index[0]);
        let (to_020, to_030) = address_row(to_mode, to_reg, false, index[second]);
        if !self.is_030_timing() {
            let table = if cached { &MOVE_CACHE } else { &MOVE_WORST };
            return i32::from(table[from_020][to_020.saturating_sub(2)]);
        }
        let register = mode <= 1;
        let operation = match to_mode {
            0 | 1 if register => t(2, 0, 2, 2),
            0 | 1 => t(0, 0, 2, 2),
            2 | 3 if register => t(0, 1, 3, 4),
            4 if register => t(0, 2, 4, 4),
            _ => MOVE_030[to_030],
        };
        self.overlap_030(Some(FETCH_030[from_030]), operation, cached, tail)
    }

    /// Equation (11-2) of 11.3.4 for one instruction behind another one with
    /// `tail`.
    fn overlap_030(
        &mut self,
        address: Option<Phase>,
        operation: Phase,
        cached: bool,
        tail: i32,
    ) -> i32 {
        let address = address.filter(|a| a.cache != 0);
        if !cached {
            return operation.no_cache + address.map_or(0, |a| a.no_cache);
        }
        self.timing_ext.overlap_tail = operation.tail;
        let Some(address) = address else {
            return operation.cache - operation.head.min(tail);
        };
        let head = address.head + if address.with_op { operation.head } else { 0 };
        address.cache - head.min(tail) + operation.cache - operation.head.min(address.tail)
    }
}

impl CpuCore {
    /// Adds the wait states which the host reports to the `clocks` of an
    /// instruction. See [`AddressBus::take_data_stall`](crate::AddressBus::take_data_stall).
    pub(crate) fn add_wait_states_020(&mut self, clocks: i32, fetch_stall: u32) -> i32 {
        // Each input stops at i32::MAX and the sums saturate, so the result
        // never falls when an input grows.
        let cap = |clocks: u32| i32::try_from(clocks).unwrap_or(i32::MAX);
        let stall = std::mem::take(&mut self.timing_ext.data_stall);
        let (wait, write) = (cap(stall.wait), cap(stall.write));
        let clocks = clocks.saturating_add(cap(fetch_stall));
        let held = &mut self.timing_ext.write_held;
        if stall.accessed || wait != 0 || write != 0 {
            // The first access is after the first clock of the instruction
            // and waits for the rest of the write before it.
            let rest = held.saturating_sub(1).max(0);
            *held = write;
            clocks.saturating_add(rest).saturating_add(wait)
        } else {
            // No bus access: the write goes on while the instruction runs.
            *held = held.saturating_sub(clocks).max(0);
            clocks
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timed(cpu_type: CpuType, op: u16, raw: i32, cached: bool) -> i32 {
        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(cpu_type);
        cpu.ir = u32::from(op);
        cpu.cycles_020(raw, cached)
    }

    #[test]
    fn a_taken_dbcc_takes_one_clock_more_on_a_longword_boundary() {
        // Measured on an A1200; a 68030 takes 6 clocks on a boundary too.
        let mut cpu = CpuCore::new();
        cpu.ir = 0x51C8; // DBF D0
        cpu.dar[0] = 7;
        for (cpu_type, ppc, clocks) in [
            (CpuType::M68020, 0x3000, 7),
            (CpuType::M68020, 0x3002, 6),
            (CpuType::M68030, 0x3000, 6),
        ] {
            cpu.set_cpu_type(cpu_type);
            cpu.ppc = ppc;
            assert_eq!(cpu.cycles_020(12, true), clocks);
        }
    }

    #[test]
    fn rte_frames() {
        for (raw, m68020, m68030) in [
            (20, (21, 24), (18, 20)),
            (15, (16, 39), (12, 12)),
            (31, (32, 33), (26, 26)),
            (42, (43, 45), (36, 26)),
            (91, (92, 94), (76, 76)),
        ] {
            let both = |cpu| {
                (
                    timed(cpu, 0x4E73, raw, true),
                    timed(cpu, 0x4E73, raw, false),
                )
            };
            assert_eq!(both(CpuType::M68020), m68020);
            assert_eq!(both(CpuType::M68030), m68030);
        }
    }

    #[test]
    fn fsave_and_frestore_frames() {
        // Table 8-8 for (A0), which adds two clocks.
        for (cpu_type, reset, save, restore) in [
            (CpuType::M68020, true, 18, 23),
            (CpuType::M68020, false, 54, 59),
            (CpuType::M68030, true, 18, 23),
            (CpuType::M68030, false, 102, 107),
        ] {
            let mut cpu = CpuCore::new();
            cpu.set_cpu_type(cpu_type);
            cpu.fpu_just_reset = reset;
            cpu.ir = 0xF310;
            assert_eq!(cpu.cycles_020(8, true), save);
            cpu.ir = 0xF350;
            assert_eq!(cpu.cycles_020(8, true), restore);
        }
    }

    #[test]
    fn what_the_manuals_do_not_list_keeps_the_scaled_count() {
        assert_eq!(timed(CpuType::M68020, 0x4810, 12, true), 8); // NBCD (A0)
    }

    #[test]
    fn reset_discards_68030_overlap() {
        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68030);
        cpu.ir = 0x4850; // PEA (A0)
        cpu.cycles_020(12, true);
        assert_eq!(cpu.timing_ext.overlap_tail, 2);
        cpu.reset_soft();
        cpu.timing_ext.begin_instruction();
        cpu.ir = 0x7000; // MOVEQ #0,D0
        assert_eq!(
            cpu.cycles_020(4, true),
            timed(CpuType::M68030, 0x7000, 4, true)
        );
    }
}
