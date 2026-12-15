//! The opcode classes of the first 68060 model, kept as public API.
//!
//! This is the classifier of `m68k` up to 0.17 without change: [`Info060`]
//! with its flag bits at the same positions, [`classify_060_opcode`],
//! [`info_060`], [`reg_masks_060`] and the `CYC_060_*` estimates give the
//! same values as before. The 68040 model uses them for its own costs.
//!
//! The 68060 model does not use them. Its timing comes from the tables of
//! the MC68060 User's Manual, with an encoding of its own that is internal
//! to the crate. That encoding does not hold the flags of this one (the
//! CCR use, the read and the write, the indexed modes), so these values
//! cannot come from it, and this module keeps the original code.

use super::OepClass;
use std::sync::OnceLock;

/// Packed per-opcode timing entry: class(2) | cycles(5) | flags(9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Info060(pub u16);

const CLASS_SHIFT: u16 = 0;
const CYCLES_SHIFT: u16 = 2;
const CYCLES_MASK: u16 = 0x1F;

/// Bcc/BRA/BSR: costed via the branch path (branch cache once it lands).
pub const F_BRANCH: u16 = 1 << 7;
/// DBcc: a branch with its own loop-mode cost.
pub const F_DBCC: u16 = 1 << 8;
/// Cost varies with data (divides, MOVEM, ...): derive from the handler's
/// raw 68000 count instead of the packed cycles field.
pub const F_VARIABLE: u16 = 1 << 9;
/// Instruction defines the CCR (partner CCR-consumers cannot pair behind it).
pub const F_DEFINES_CCR: u16 = 1 << 10;
/// Instruction consumes the CCR/X late (Scc, ADDX-style, DBcc).
pub const F_USES_CCR_LATE: u16 = 1 << 11;
/// Memory-indirect or indexed EA: +1 pOEP cycle, and never an sOEP candidate.
pub const F_EA_INDEXED: u16 = 1 << 12;
/// Not yet classified from the UM tables: pessimistic pOEP-only + raw fallback.
pub const F_UNCLASSIFIED: u16 = 1 << 13;
/// Instruction reads a memory operand.
pub const F_READS_MEM: u16 = 1 << 14;
/// Instruction writes a memory operand.
pub const F_WRITES_MEM: u16 = 1 << 15;

impl Info060 {
    const fn new(class: OepClass, cycles: u16, flags: u16) -> Self {
        Self((class as u16) << CLASS_SHIFT | (cycles & CYCLES_MASK) << CYCLES_SHIFT | flags)
    }

    /// Return the instruction's operand-execution-pipeline dispatch class.
    pub fn class(self) -> OepClass {
        match (self.0 >> CLASS_SHIFT) & 3 {
            0 => OepClass::PoepSoep,
            1 => OepClass::PoepOnly,
            2 => OepClass::PoepUntilLast,
            _ => OepClass::PoepButAllowsSoep,
        }
    }

    /// Return the packed primary-pipeline occupancy in clocks.
    pub fn cycles(self) -> i32 {
        i32::from((self.0 >> CYCLES_SHIFT) & CYCLES_MASK)
    }

    /// Return whether the packed entry contains `flag`.
    pub fn has(self, flag: u16) -> bool {
        self.0 & flag != 0
    }
}

// Pipeline-effect estimates kept separate from the opcode classification.
/// Taken Bcc/BRA/BSR without branch-cache help: pipeline refill.
pub const CYC_060_BRANCH_TAKEN: i32 = 7;
/// Not-taken conditional branch.
pub const CYC_060_BRANCH_NOT_TAKEN: i32 = 1;
/// DBcc that loops (counter not expired, condition false).
pub const CYC_060_DBCC_TAKEN: i32 = 2;
/// DBcc that falls through.
pub const CYC_060_DBCC_EXPIRED: i32 = 3;
/// Floor for non-branch flow changes (JMP/JSR/RTS/RTE...): refill cost.
pub const CYC_060_FLOW_MIN: i32 = 5;

/// Mispredicted (or unpredicted-taken) branch with the branch cache on.
pub const CYC_060_MISPREDICT: i32 = 7;

/// Standard-EA helper: flags contributed by an effective-address field.
/// `read`/`write` say whether the instruction reads/writes that operand.
const fn ea_flags(mode: u16, reg: u16, read: bool, write: bool) -> u16 {
    let mut flags = 0;
    let is_mem = mode >= 2 && !(mode == 7 && reg == 4); // not Rn, not #imm
    if is_mem {
        if read {
            flags |= F_READS_MEM;
        }
        if write {
            flags |= F_WRITES_MEM;
        }
    }
    // Brief/full-format indexed and memory-indirect modes: (d8,An,Xn) and
    // (d8,PC,Xn) families. The opcode word cannot distinguish brief from
    // full extension words, so both are treated as indexed (pessimistic).
    if mode == 6 || (mode == 7 && reg == 3) {
        flags |= F_EA_INDEXED;
    }
    flags
}

/// One-cycle pOEP|sOEP ALU entry with standard EA flags.
const fn alu(mode: u16, reg: u16, read: bool, write: bool) -> Info060 {
    Info060::new(
        OepClass::PoepSoep,
        1,
        F_DEFINES_CCR | ea_flags(mode, reg, read, write),
    )
}

/// Classify one opcode word. Arranged in the same group order as
/// `decode::dispatch_instruction` so the two files can be reviewed side by
/// side. Unknown encodings return a pessimistic unclassified entry; illegal
/// encodings never reach the cost path (they trap).
pub fn classify_060_opcode(op: u16) -> Info060 {
    let group = op >> 12;
    let mode = (op >> 3) & 7;
    let reg = op & 7;
    let unclassified = Info060::new(OepClass::PoepOnly, 1, F_UNCLASSIFIED | F_VARIABLE);

    match group {
        0x0 => {
            if op & 0x0100 != 0 || (op & 0x0F00) == 0x0800 {
                // Bit ops BTST/BCHG/BCLR/BSET (dynamic and static #), MOVEP.
                // UM Table 10-2: bit operations are pOEP-only.
                Info060::new(
                    OepClass::PoepOnly,
                    1,
                    F_DEFINES_CCR | ea_flags(mode, reg, true, op & 0x00C0 != 0),
                )
            } else if (op & 0x0FC0) == 0x00C0 || (op & 0x09C0) == 0x08C0 {
                // CMP2/CHK2/CAS/CAS2/MOVES: pOEP-only, data-dependent.
                unclassified
            } else {
                // ORI/ANDI/SUBI/ADDI/EORI/CMPI #imm,<ea> (1 cycle, pOEP|sOEP);
                // the to-CCR/to-SR forms are privileged/serializing.
                if mode == 7 && reg == 4 {
                    Info060::new(OepClass::PoepOnly, 1, F_VARIABLE) // to CCR/SR
                } else {
                    alu(mode, reg, true, (op & 0x0F00) != 0x0C00) // CMPI never writes
                }
            }
        }
        // MOVE.B/L/W and MOVEA: 1 cycle, pOEP|sOEP. Source EA read plus
        // destination EA write; indexed penalty from either side.
        0x1..=0x3 => {
            let dst_mode = (op >> 6) & 7;
            let dst_reg = (op >> 9) & 7;
            Info060::new(
                OepClass::PoepSoep,
                1,
                F_DEFINES_CCR
                    | ea_flags(mode, reg, true, false)
                    | ea_flags(dst_mode, dst_reg, false, true),
            )
        }
        0x4 => {
            match op & 0x0FC0 {
                // MOVE from SR / from CCR: serializing.
                0x00C0 | 0x02C0 => Info060::new(OepClass::PoepOnly, 1, F_VARIABLE),
                // MOVE to CCR / to SR.
                0x04C0 | 0x06C0 => Info060::new(OepClass::PoepOnly, 1, F_VARIABLE),
                _ => {
                    if (op & 0x0B80) == 0x0880 && mode != 0 {
                        // MOVEM: pOEP-until-last, one cycle per register plus
                        // setup - data-dependent, so raw fallback.
                        Info060::new(
                            OepClass::PoepUntilLast,
                            2,
                            F_VARIABLE | F_READS_MEM | F_WRITES_MEM,
                        )
                    } else if (op & 0x0FC0) == 0x0AC0 {
                        // TAS: locked RMW, pOEP-only.
                        Info060::new(
                            OepClass::PoepOnly,
                            2,
                            F_DEFINES_CCR | F_READS_MEM | F_WRITES_MEM,
                        )
                    } else if (op & 0x0F80) == 0x0C00 {
                        // MULL/DIVL (4C00/4C40): pOEP-only, data-dependent.
                        Info060::new(OepClass::PoepOnly, 2, F_DEFINES_CCR | F_VARIABLE)
                    } else if (op & 0x0FF8) == 0x0840 {
                        // SWAP
                        alu(0, 0, false, false)
                    } else if (op & 0x0E00) == 0x0800 && (op & 0x00C0) != 0x0040 {
                        // NBCD/EXT/EXTB (CLR handled below); EXT is pOEP|sOEP.
                        alu(mode, reg, true, true)
                    } else if (op & 0x0F00) == 0x0200
                        || (op & 0x0F00) == 0x0000
                        || (op & 0x0F00) == 0x0400
                        || (op & 0x0F00) == 0x0600
                    {
                        // NEGX/CLR/NEG/NOT <ea>: 1 cycle pOEP|sOEP.
                        alu(mode, reg, true, true)
                    } else if (op & 0x01C0) == 0x01C0 {
                        // LEA: 1 cycle, pOEP|sOEP (indexed forms pay +1).
                        Info060::new(OepClass::PoepSoep, 1, ea_flags(mode, reg, false, false))
                    } else if (op & 0x01C0) == 0x0180 {
                        // CHK: pOEP-only.
                        Info060::new(OepClass::PoepOnly, 2, F_VARIABLE)
                    } else {
                        // JSR/JMP/RTS/RTE/RTR/LINK/UNLK/PEA/TRAP/STOP/MOVEC/
                        // MOVE USP/TST... TST is common enough to special-case.
                        if (op & 0x0F00) == 0x0A00 {
                            // TST <ea>
                            alu(mode, reg, true, false)
                        } else {
                            // Control-flow and supervisor ops: pOEP-only; the
                            // flow-change floor in cycles_060 covers refills.
                            Info060::new(OepClass::PoepOnly, 1, F_VARIABLE)
                        }
                    }
                }
            }
        }
        0x5 => {
            if (op & 0x00F8) == 0x00C8 {
                // DBcc
                Info060::new(
                    OepClass::PoepOnly,
                    CYC_060_DBCC_EXPIRED as u16,
                    F_BRANCH | F_DBCC | F_USES_CCR_LATE,
                )
            } else if (op & 0x00C0) == 0x00C0 {
                // Scc <ea>: 1 cycle but consumes the CCR late.
                Info060::new(
                    OepClass::PoepSoep,
                    1,
                    F_USES_CCR_LATE | ea_flags(mode, reg, false, true),
                )
            } else {
                // ADDQ/SUBQ: 1 cycle, pOEP|sOEP.
                alu(mode, reg, true, true)
            }
        }
        0x6 => {
            // Bcc/BRA/BSR: branch path.
            Info060::new(
                OepClass::PoepOnly,
                CYC_060_BRANCH_TAKEN as u16,
                F_BRANCH
                    | if (op & 0x0F00) != 0 {
                        F_USES_CCR_LATE
                    } else {
                        0
                    },
            )
        }
        0x7 => {
            // MOVEQ: the canonical 1-cycle pOEP|sOEP instruction.
            Info060::new(OepClass::PoepSoep, 1, F_DEFINES_CCR)
        }
        0x8 => {
            if (op & 0x00C0) == 0x00C0 {
                // DIVU.W/DIVS.W: pOEP-only, data-dependent.
                Info060::new(OepClass::PoepOnly, 2, F_DEFINES_CCR | F_VARIABLE)
            } else if (op & 0x01F0) == 0x0100 || (op & 0x01F0) == 0x0140 {
                // SBCD, PACK/UNPK: pOEP-only.
                Info060::new(OepClass::PoepOnly, 2, F_DEFINES_CCR | F_VARIABLE)
            } else {
                // OR
                alu(mode, reg, true, (op & 0x0100) != 0)
            }
        }
        0x9 | 0xD => {
            if (op & 0x0130) == 0x0100 && mode <= 1 {
                // ADDX/SUBX: consume X late, pOEP-only per UM.
                Info060::new(
                    OepClass::PoepOnly,
                    1,
                    F_DEFINES_CCR | F_USES_CCR_LATE | ea_flags(mode, reg, true, true),
                )
            } else {
                // ADD/SUB/ADDA/SUBA
                alu(
                    mode,
                    reg,
                    true,
                    (op & 0x0100) != 0 && (op & 0x00C0) != 0x00C0,
                )
            }
        }
        0xB => {
            // CMP/CMPA/CMPM/EOR
            alu(
                mode,
                reg,
                true,
                (op & 0x0100) != 0 && (op & 0x00C0) != 0x00C0,
            )
        }
        0xC => {
            if (op & 0x00C0) == 0x00C0 {
                // MULU.W/MULS.W: 2 cycles, pOEP-only.
                Info060::new(OepClass::PoepOnly, 2, F_DEFINES_CCR)
            } else if (op & 0x01F0) == 0x0100 {
                // ABCD
                Info060::new(OepClass::PoepOnly, 2, F_DEFINES_CCR | F_VARIABLE)
            } else if (op & 0x01F8) == 0x0140 || (op & 0x01F8) == 0x0148 || (op & 0x01F8) == 0x0188
            {
                // EXG: pOEP-only per UM.
                Info060::new(OepClass::PoepOnly, 1, 0)
            } else {
                // AND
                alu(mode, reg, true, (op & 0x0100) != 0)
            }
        }
        0xE => {
            if (op & 0x08C0) == 0x08C0 {
                // Bitfields: pOEP-only, data-dependent.
                unclassified
            } else if (op & 0x00C0) == 0x00C0 {
                // Memory shifts (single bit): 1 cycle.
                Info060::new(
                    OepClass::PoepSoep,
                    1,
                    F_DEFINES_CCR | F_READS_MEM | F_WRITES_MEM,
                )
            } else if (op & 0x0018) == 0x0010 {
                // ROXL/ROXR: consume X, pOEP-only.
                Info060::new(OepClass::PoepOnly, 1, F_DEFINES_CCR | F_USES_CCR_LATE)
            } else {
                // Register shifts/rotates: 1 cycle, pOEP|sOEP per UM.
                Info060::new(OepClass::PoepSoep, 1, F_DEFINES_CCR)
            }
        }
        // A-line, F-line (FPU/MMU/MOVE16/LPSTOP), and anything else: pOEP-only
        // with data-dependent cost.
        _ => unclassified,
    }
}

/// Registers an instruction uses and defines (D0-D7 = bits 0-7,
/// A0-A7 = bits 8-15), decoded from the opcode word alone for the pairing
/// dependency test. Extension-word index registers are invisible here,
/// which is safe: indexed EAs classify pOEP-only and never pair. Anything
/// not decoded returns full masks - pessimistic, so pairing is blocked
/// rather than wrongly allowed.
pub fn reg_masks_060(op: u16) -> (u16, u16) {
    let mode = (op >> 3) & 7;
    let reg = op & 7;
    let full = (0xFFFFu16, 0xFFFFu16);

    // (use, def) contributed by a standard EA field. The operand value
    // use/def is the caller's business; this covers address registers.
    fn ea_masks(mode: u16, reg: u16) -> (u16, u16) {
        match mode {
            0 => (1 << reg, 0),           // Dn operand
            1 => (1 << (8 + reg), 0),     // An operand
            2 | 5 => (1 << (8 + reg), 0), // (An) / (d16,An)
            // (An)+ / -(An): reads and updates An.
            3 | 4 => (1 << (8 + reg), 1 << (8 + reg)),
            // Indexed: the index register is in the extension word -
            // pessimistic full use (these are pOEP-only anyway).
            6 => (0xFFFF, 0),
            _ => (0, 0), // abs / pc-rel / immediate
        }
    }

    match op >> 12 {
        // MOVE/MOVEA: src EA -> dst EA.
        0x1..=0x3 => {
            let (su, sd) = ea_masks(mode, reg);
            let dst_mode = (op >> 6) & 7;
            let dst_reg = (op >> 9) & 7;
            let (du, dd) = ea_masks(dst_mode, dst_reg);
            let extra_def = match dst_mode {
                0 => 1 << dst_reg,
                1 => 1 << (8 + dst_reg),
                _ => 0,
            };
            (su | du, sd | dd | extra_def)
        }
        // MOVEQ #imm,Dn.
        0x7 => (0, 1 << ((op >> 9) & 7)),
        // Dyadic groups: OR/SUB/CMP-EOR/AND/ADD with a Dn (or An for the
        // address forms) and an EA.
        0x8 | 0x9 | 0xB | 0xC | 0xD => {
            let opmode = (op >> 6) & 7;
            let dn = (op >> 9) & 7;
            let (eu, ed) = ea_masks(mode, reg);
            match opmode {
                // <ea>,Dn: uses EA and Dn, defines Dn.
                0..=2 => (eu | (1 << dn), ed | (1 << dn)),
                // ADDA/SUBA/CMPA <ea>,An (word/long).
                3 | 7 => (eu | (1 << (8 + dn)), ed | (1 << (8 + dn))),
                // Dn,<ea>: memory destination RMW (or the X-forms, which
                // classify pOEP-only and never reach the masks).
                _ => ((1 << dn) | eu, ed),
            }
        }
        // ADDQ/SUBQ/Scc: single EA operand.
        0x5 => {
            let (eu, ed) = ea_masks(mode, reg);
            let operand_def = match mode {
                0 => 1 << reg,
                1 => 1 << (8 + reg),
                _ => 0,
            };
            (eu, ed | operand_def)
        }
        // Register shifts/rotates define Dn; the register-count form also
        // uses the count register.
        0xE if (op & 0x00C0) != 0x00C0 => {
            let dn = op & 7;
            let count_use = if (op & 0x0020) != 0 {
                1 << ((op >> 9) & 7)
            } else {
                0
            };
            ((1 << dn) | count_use, 1 << dn)
        }
        0x4 => {
            if (op & 0x01C0) == 0x01C0 {
                // LEA <ea>,An.
                let an = (op >> 9) & 7;
                let (eu, _) = ea_masks(mode, reg);
                (eu, 1 << (8 + an))
            } else if (op & 0x0F00) < 0x0700 || (op & 0x0F00) == 0x0A00 {
                // CLR/NEG/NEGX/NOT/TST/EXT/SWAP-shaped single-EA forms.
                let (eu, ed) = ea_masks(mode, reg);
                let operand_def = if mode == 0 { 1 << reg } else { 0 };
                (eu, ed | operand_def)
            } else {
                full
            }
        }
        _ => full,
    }
}

/// The 64K classification table, built once per process. Pure function of
/// the opcode word; never serialized.
fn info_table() -> &'static [u16; 0x10000] {
    static TABLE: OnceLock<Box<[u16; 0x10000]>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = vec![0u16; 0x10000];
        for (op, slot) in table.iter_mut().enumerate() {
            *slot = classify_060_opcode(op as u16).0;
        }
        table.into_boxed_slice().try_into().unwrap()
    })
}

/// Look up the packed timing entry for an opcode.
#[inline]
pub fn info_060(op: u16) -> Info060 {
    Info060(info_table()[op as usize])
}
