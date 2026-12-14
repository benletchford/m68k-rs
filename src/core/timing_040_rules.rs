//! The 68040's clocks by addressing mode: MC68040 User's Manual, sections
//! 10.4, 10.6 and 10.7.2.
//!
//! The manual prints a table of 17 addressing modes for each group of
//! instructions.  Nearly all of them follow from a few figures:
//!
//! - the time with a plain operand, (An) or a register;
//! - which modes need a clock more to calculate the address; the execute
//!   stage can wait that clock (a lead time), so it costs nothing behind a
//!   long instruction;
//! - (d16,PC), which needs two clocks more, or three;
//! - the brief index format, where both stages work together, so that the
//!   extra clocks count in both;
//! - the full format: `n` clocks more than the brief one for (An,Xn), one
//!   more for a displacement, and `m` for a memory indirect address, one
//!   more each for an outer displacement and for an index behind it.
//!
//! [`Rule`] holds these figures.  What does not follow from them is written
//! out in [`Rule::exception`].

/// `<ea>` calculate clocks, lead and base clocks of the execute stage.
pub(super) type Clocks = (i32, i32, i32);

/// An addressing mode as the tables have it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ea {
    Dn,
    An,
    Indirect,
    PostIncrement,
    PreDecrement,
    Displacement,
    PcDisplacement,
    Absolute,
    Immediate,
    /// (d8,An,Xn)
    Brief,
    /// (d8,PC,Xn)
    PcBrief,
    /// (An,Xn) in the full format
    Full,
    /// (bd,An,Xn)
    FullDisplacement,
    /// `([bd,An,Xn])`
    Memory,
    /// `([bd,An,Xn],od)`
    MemoryOuter,
    /// `([bd,An],Xn)`
    PostIndexed,
    /// `([bd,An],Xn,od)`
    PostIndexedOuter,
}

use Ea::{
    Absolute, An, Displacement, Dn, Immediate, Indirect, PcDisplacement, PostIncrement,
    PreDecrement,
};

impl Ea {
    /// Both stages are busy together with an index extension word (10.1).
    pub(super) fn indexed(self) -> bool {
        self as u8 >= Ea::Brief as u8
    }
}

/// The figures of one table.
#[derive(Debug, Clone, Copy)]
pub(super) struct Rule {
    /// (An) and every mode that nothing else is said about.
    plain: Clocks,
    /// A register operand.
    register: Clocks,
    /// The modes that take one clock more to calculate.
    address: &'static [Ea],
    /// (d16,PC): clocks more to calculate.
    pc: i32,
    /// The brief index format: clocks in both stages, and the part of the
    /// execute stage that can wait.
    brief: (i32, i32, i32),
    /// The brief format with the PC: clocks more.
    pc_brief: i32,
    /// The full format without and with memory indirection: clocks more
    /// than the brief one.
    full: (i32, i32),
    /// Clocks more in the execute stage with an outer displacement.
    outer: i32,
    /// Clocks more that the execute stage can wait in the full formats and
    /// with the PC.
    wait: i32,
    exceptions: &'static [(Ea, Clocks)],
}

impl Rule {
    /// One clock in each stage with every mode, and what most tables have
    /// for the others.
    const PLAIN: Self = Self::with(1, 0, 1);

    const fn with(calculate: i32, lead: i32, base: i32) -> Self {
        let plain = (calculate, lead, base);
        Self {
            plain,
            register: plain,
            address: &[],
            pc: 2,
            brief: (calculate + 2, 0, base + 2),
            pc_brief: 2,
            full: (3, 6),
            outer: 0,
            wait: 0,
            exceptions: &[],
        }
    }

    const fn register(mut self, calculate: i32, lead: i32, base: i32) -> Self {
        self.register = (calculate, lead, base);
        self
    }

    const fn address(mut self, modes: &'static [Ea]) -> Self {
        self.address = modes;
        self
    }

    const fn pc(mut self, clocks: i32) -> Self {
        self.pc = clocks;
        self
    }

    const fn brief(mut self, calculate: i32, lead: i32, base: i32) -> Self {
        self.brief = (calculate, lead, base);
        self
    }

    const fn pc_brief(mut self, clocks: i32) -> Self {
        self.pc_brief = clocks;
        self
    }

    const fn full(mut self, indexed: i32, memory: i32) -> Self {
        self.full = (indexed, memory);
        self
    }

    const fn outer(mut self, clocks: i32) -> Self {
        self.outer = clocks;
        self
    }

    const fn wait(mut self, clocks: i32) -> Self {
        self.wait = clocks;
        self
    }

    /// Entries of the manual which the other figures do not give.
    const fn exception(mut self, entries: &'static [(Ea, Clocks)]) -> Self {
        self.exceptions = entries;
        self
    }

    /// The same table with `clocks` more in the execute stage.
    const fn slower(mut self, clocks: i32) -> Self {
        self.plain.2 += clocks;
        self.register.2 += clocks;
        self.brief.2 += clocks;
        self
    }

    pub(super) fn clocks(&self, ea: Ea) -> Clocks {
        if let Some((_, clocks)) = self.exceptions.iter().find(|(e, _)| *e == ea) {
            return *clocks;
        }
        // A clock to calculate that the execute stage can wait.
        let later = |(calculate, lead, base): Clocks, n| (calculate + n, lead + n, base);
        // `n` clocks in both stages, of which the execute stage can wait
        // for `lead`.
        let index = |n: i32, lead: i32| {
            let (calculate, first, base) = self.brief;
            (calculate + n, first + lead + self.wait, base + n - lead)
        };
        let outer = |(calculate, lead, base): Clocks| (calculate, lead, base + self.outer);
        let (indexed, memory) = self.full;
        match ea {
            Dn | An => self.register,
            PcDisplacement => later(self.plain, self.pc),
            Ea::Brief => self.brief,
            Ea::PcBrief => index(self.pc_brief, 1),
            Ea::Full => index(indexed, 1),
            Ea::FullDisplacement => index(indexed + 1, 1),
            Ea::Memory => index(memory, 1),
            Ea::MemoryOuter => outer(index(memory + 1, 1)),
            Ea::PostIndexed => index(memory + 1, 3),
            Ea::PostIndexedOuter => outer(index(memory + 2, 3)),
            _ if self.address.contains(&ea) => later(self.plain, 1),
            _ => self.plain,
        }
    }
}

/// (An)+, -(An) and (d16,An).
const STEPS: &[Ea] = &[PostIncrement, PreDecrement, Displacement];
/// Every mode in memory.
const MEMORY: &[Ea] = &[
    Indirect,
    PostIncrement,
    PreDecrement,
    Displacement,
    Absolute,
];
const EXTENSION: &[Ea] = &[Displacement, Absolute];

// 10.6, the standard instructions.
/// ADD, AND, EOR, OR, SUB, TST
pub(super) const ADD: Rule = Rule::PLAIN.full(3, 7).outer(1);
pub(super) const ADDA: Rule = Rule::with(1, 0, 2)
    .address(STEPS)
    .brief(4, 0, 5)
    .pc_brief(1)
    .full(2, 6)
    .outer(1)
    .exception(&[(An, (1, 0, 1)), (Immediate, (1, 0, 1))]);
pub(super) const SUBA: Rule = Rule::with(1, 0, 2)
    .register(1, 0, 1)
    .address(STEPS)
    .brief(4, 0, 5)
    .pc_brief(1)
    .full(2, 5)
    .exception(&[(An, (1, 0, 2))]);
/// ADDI, ANDI, EORI, ORI, SUBI
pub(super) const ADDI: Rule = Rule::PLAIN
    .address(&[PostIncrement, PreDecrement, Displacement, Absolute])
    .full(4, 7)
    .exception(&[
        (Ea::Memory, (10, 1, 10)),
        (Ea::MemoryOuter, (11, 1, 11)),
        (Ea::PostIndexed, (11, 3, 9)),
        (Ea::PostIndexedOuter, (12, 3, 10)),
    ]);
pub(super) const ADDQ: Rule = Rule::PLAIN.address(STEPS).full(4, 7).outer(1);
/// CMP, CLR, NEG, NEGX, NOT
pub(super) const CMP: Rule = Rule::PLAIN;
pub(super) const CMPA: Rule = Rule::PLAIN.address(STEPS);
pub(super) const CMPI: Rule = Rule::PLAIN
    .address(&[PostIncrement, PreDecrement, Displacement, Absolute])
    .wait(1);
pub(super) const NBCD: Rule = Rule::with(1, 0, 2).register(1, 0, 3);
pub(super) const SCC: Rule = Rule::with(1, 0, 2).brief(4, 0, 5).full(2, 6);
pub(super) const TAS: Rule = Rule::with(26, 2, 24)
    .register(1, 0, 2)
    .brief(27, 0, 27)
    .exception(&[
        (Ea::Full, (30, 1, 28)),
        (Ea::FullDisplacement, (31, 1, 29)),
        (Ea::Memory, (33, 0, 33)),
        (Ea::MemoryOuter, (35, 0, 34)),
        (Ea::PostIndexedOuter, (36, 3, 32)),
    ]);
pub(super) const CAS: Rule = Rule::with(37, 5, 31).brief(36, 0, 36).exception(&[
    (Indirect, (36, 6, 31)),
    (Absolute, (36, 5, 31)),
    (Ea::Full, (36, 1, 35)),
    (Ea::FullDisplacement, (37, 1, 36)),
    (Ea::Memory, (42, 0, 40)),
    (Ea::MemoryOuter, (42, 1, 41)),
    (Ea::PostIndexed, (42, 3, 38)),
    (Ea::PostIndexedOuter, (42, 3, 39)),
]);

/// MULU and MULS: the product of words. A long one adds to it.
pub(super) const MULU: Rule = Rule::with(1, 0, 14).exception(&[(PcDisplacement, (3, 0, 14))]);
pub(super) const MULS: Rule = Rule::with(1, 0, 16);
pub(super) const DIVW: Rule = Rule::with(8, 0, 27)
    .pc(3)
    .brief(11, 0, 30)
    .pc_brief(1)
    .full(2, 6);
pub(super) const DIVL: Rule = Rule::with(9, 0, 44)
    .address(&[Immediate])
    .pc(3)
    .brief(12, 0, 47)
    .pc_brief(1)
    .full(2, 6)
    .exception(&[(Displacement, (11, 2, 44)), (Absolute, (11, 2, 44))]);
pub(super) const CHK: Rule = Rule::with(8, 1, 7)
    .address(MEMORY)
    .brief(10, 0, 10)
    .pc_brief(1)
    .full(2, 6);
/// CHK2; CMP2 takes two clocks more in both stages.
pub(super) const CHK2: Rule = Rule::with(11, 2, 9)
    .pc(1)
    .brief(13, 1, 12)
    .pc_brief(1)
    .full(2, 6);

/// Shifts with an immediate count, and in memory. `register` is the base
/// time with a register operand, which a count in a register makes a clock
/// longer.
const fn shift(memory: i32, register: i32) -> Rule {
    Rule::with(1, 0, memory).register(1, 0, register)
}
/// ASR, LSL, LSR
pub(super) const LSL: Rule = shift(2, 2).full(4, 7);
pub(super) const ASL: Rule = shift(3, 3).full(4, 7);
pub(super) const ROL: Rule = shift(3, 3);
pub(super) const ROXL: Rule = shift(2, 5);

/// Bit instructions with an immediate bit number.
pub(super) const BTST: Rule = Rule::PLAIN.address(EXTENSION).full(4, 7);
/// BCHG, BCLR, BSET
pub(super) const BSET: Rule = BTST.slower(2);

/// Bit fields: the time in memory and, with an immediate offset and width,
/// in a register.
const fn bit_field(memory: i32, register: (i32, i32)) -> Rule {
    Rule::with(9, 2, memory)
        .register(register.0, 0, register.1)
        .pc(1)
        .brief(10, 0, memory + 3)
        .pc_brief(1)
}
pub(super) const BFTST: Rule = bit_field(7, (1, 3));
/// BFEXTS, BFEXTU
pub(super) const BFEXT: Rule = bit_field(7, (1, 4));
pub(super) const BFINS: Rule = bit_field(7, (2, 5));
pub(super) const BFFFO: Rule = bit_field(9, (3, 6));
/// BFCHG, BFCLR, BFSET
pub(super) const BFCHG: Rule = bit_field(8, (3, 6));

/// The address instructions.
pub(super) const LEA: Rule = Rule::PLAIN
    .address(&[Displacement])
    .pc(3)
    .brief(4, 0, 4)
    .pc_brief(1)
    .full(2, 5);
pub(super) const PEA: Rule = Rule::with(2, 1, 1).brief(4, 1, 3);
pub(super) const JSR: Rule = Rule::with(3, 2, 1)
    .address(&[Displacement])
    .pc(3)
    .brief(6, 0, 6)
    .pc_brief(1)
    .full(2, 6);
pub(super) const JMP: Rule = JSR.exception(&[(Ea::MemoryOuter, (12, 1, 11))]);

pub(super) const FROM_CCR: Rule = Rule::with(1, 0, 2).full(3, 7);
pub(super) const TO_CCR: Rule = FROM_CCR.pc_brief(1);
pub(super) const FROM_SR: Rule = Rule::with(2, 1, 2).brief(4, 0, 5).full(2, 6);
pub(super) const TO_SR: Rule = Rule::with(9, 1, 8)
    .address(MEMORY)
    .brief(11, 0, 11)
    .pc_brief(1)
    .full(2, 6);

/// MOVEM without the clocks for the registers.
pub(super) const MOVEM_STORE: Rule = Rule::with(2, 1, 1).brief(9, 2, 7).full(2, 6);
pub(super) const MOVEM_LOAD: Rule = Rule::with(3, 1, 2)
    .pc(1)
    .brief(10, 2, 8)
    .pc_brief(1)
    .full(2, 6);

/// MOVES waits for the bus, and its entries do not follow from each other.
pub(super) const MOVES_TO_AN: Rule = Rule::with(28, 4, 24).brief(29, 1, 27).exception(&[
    (PreDecrement, (17, 2, 15)),
    (Displacement, (29, 4, 24)),
    (Absolute, (17, 2, 15)),
    (Ea::Full, (21, 2, 19)),
    (Ea::FullDisplacement, (22, 2, 20)),
    (Ea::MemoryOuter, (31, 2, 29)),
    (Ea::PostIndexedOuter, (32, 4, 28)),
]);
pub(super) const MOVES_TO_DN: Rule = Rule::with(20, 4, 19).brief(21, 1, 22).exception(&[
    (PreDecrement, (11, 0, 12)),
    (Displacement, (21, 4, 19)),
    (Absolute, (11, 4, 10)),
    (Ea::Full, (15, 2, 14)),
    (Ea::FullDisplacement, (16, 2, 15)),
    (Ea::Memory, (26, 2, 27)),
    (Ea::MemoryOuter, (23, 2, 24)),
    (Ea::PostIndexed, (27, 4, 26)),
    (Ea::PostIndexedOuter, (24, 4, 23)),
]);
pub(super) const MOVES_STORE: Rule = Rule::with(13, 4, 9).brief(14, 1, 12).exception(&[
    (PreDecrement, (11, 2, 9)),
    (Displacement, (14, 4, 9)),
    (Absolute, (11, 2, 9)),
    (Ea::Full, (15, 2, 13)),
    (Ea::FullDisplacement, (16, 2, 14)),
    (Ea::Memory, (21, 2, 17)),
    (Ea::MemoryOuter, (20, 2, 18)),
    (Ea::PostIndexedOuter, (21, 4, 17)),
]);

// 10.4, MOVE: by source, one rule for each kind of destination.
pub(super) const MOVEA: Rule = Rule::PLAIN.brief(4, 0, 4).pc_brief(1).full(2, 6);
const MOVE_TO_DN: Rule = Rule::PLAIN.full(3, 7);

/// The rule for the sources of a MOVE to `destination`.
pub(super) fn move_to(destination: Ea) -> Rule {
    // A source that needs its own address, and then the index formats.
    let memory = |modes| {
        Rule::PLAIN
            .address(modes)
            .brief(5, 0, 5)
            .pc_brief(1)
            .full(2, 6)
    };
    const SOURCES: &[Ea] = &[
        Indirect,
        PostIncrement,
        PreDecrement,
        Displacement,
        Absolute,
        Immediate,
    ];
    match destination {
        Dn | An => MOVE_TO_DN,
        Indirect => memory(STEPS).brief(4, 0, 4),
        Displacement => memory(SOURCES).pc(3),
        Absolute => memory(&[
            PostIncrement,
            PreDecrement,
            Displacement,
            Absolute,
            Immediate,
        ])
        .pc(3),
        Ea::Brief => Rule::with(4, 0, 4)
            .register(3, 0, 3)
            .pc(4)
            .brief(8, 0, 8)
            .pc_brief(1)
            .full(2, 6)
            .exception(&[(Immediate, (3, 0, 3))]),
        _ if destination.indexed() => {
            // The time of the destination's address is that of a MOVE from
            // there to a register, and the source's index adds to it.
            let (calculate, lead, base) = MOVE_TO_DN.clocks(destination);
            Rule::with(calculate, lead, base)
                .pc(3)
                .brief(calculate + 3, 0, calculate + 3)
                .pc_brief(1)
                .full(2, 6)
        }
        _ => memory(SOURCES),
    }
}

// 10.7.2, the integer unit's part of the floating-point instructions.
/// Byte, word, long and single operands to a floating-point register.
pub(super) const FP_LOAD: Rule = Rule::with(2, 0, 2)
    .register(2, 1, 2)
    .address(&[Absolute, Immediate])
    .brief(5, 0, 5)
    .pc_brief(1)
    .full(2, 6);
/// A byte or word as an immediate operand.
pub(super) const FP_LOAD_WORD_IMMEDIATE: Clocks = (5, 3, 2);
/// A double; an extended operand takes a clock more in both stages.
pub(super) const FP_LOAD_DOUBLE: Rule = FP_LOAD.address(&[Absolute]).exception(&[
    (PcDisplacement, (4, 1, 3)),
    (Immediate, (4, 2, 2)),
    (Ea::PcBrief, (6, 0, 6)),
]);
/// FMOVE of an integer to memory waits for its conversion.
pub(super) const FP_STORE_INTEGER: Rule = Rule::with(8, 9, 2)
    .register(9, 9, 3)
    .brief(8, 6, 5)
    .exception(&[
        (Ea::Full, (7, 4, 6)),
        (Ea::FullDisplacement, (8, 4, 7)),
        (Ea::Memory, (11, 1, 10)),
        (Ea::MemoryOuter, (12, 1, 11)),
        (Ea::PostIndexed, (12, 3, 9)),
        (Ea::PostIndexedOuter, (13, 3, 10)),
    ]);
/// Single and double
pub(super) const FP_STORE: Rule = Rule::with(2, 1, 2)
    .register(2, 1, 3)
    .brief(5, 0, 5)
    .full(2, 6)
    .exception(&[(Absolute, (3, 1, 2))]);
pub(super) const FP_STORE_EXTENDED: Rule = Rule::with(4, 1, 3).brief(6, 0, 6).full(2, 6);
/// FMOVE and FMOVEM of one control register
pub(super) const FP_CONTROL: Rule = Rule::with(4, 2, 3)
    .register(2, 1, 2)
    .address(&[PreDecrement])
    .brief(5, 0, 6)
    .pc_brief(1)
    .full(2, 6)
    .outer(1)
    .exception(&[(PcDisplacement, (5, 4, 3))]);
/// FMOVEM of one register
pub(super) const FMOVEM: Rule = Rule::with(17, 2, 15)
    .brief(19, 0, 18)
    .pc_brief(1)
    .exception(&[
        (PreDecrement, (16, 1, 15)),
        (Absolute, (19, 3, 15)),
        (Immediate, (19, 1, 17)),
        (Ea::Full, (20, 1, 19)),
        (Ea::FullDisplacement, (21, 1, 20)),
        (Ea::MemoryOuter, (25, 1, 24)),
        (Ea::PostIndexedOuter, (26, 3, 23)),
    ]);
pub(super) const FSCC: Rule = Rule::with(4, 0, 5)
    .register(5, 0, 6)
    .brief(7, 0, 8)
    .full(2, 6)
    .exception(&[(PostIncrement, (6, 2, 5)), (PreDecrement, (6, 2, 5))]);
/// FSAVE and FRESTORE of an idle or null frame
pub(super) const FSAVE: Rule = Rule::with(12, 1, 11).brief(13, 0, 13).exception(&[
    (PreDecrement, (11, 0, 11)),
    (Absolute, (13, 1, 11)),
    (Ea::Full, (16, 1, 14)),
    (Ea::FullDisplacement, (17, 1, 15)),
    (Ea::MemoryOuter, (21, 1, 19)),
    (Ea::PostIndexedOuter, (22, 3, 18)),
]);
pub(super) const FRESTORE: Rule = Rule::with(13, 1, 12).brief(14, 0, 14).exception(&[
    (Absolute, (14, 1, 12)),
    (Ea::Full, (16, 1, 14)),
    (Ea::FullDisplacement, (17, 1, 15)),
    (Ea::MemoryOuter, (21, 1, 19)),
]);
