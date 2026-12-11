//! Floating-point instruction times for the MC68881/MC68882 coprocessors
//! (with a 68020 or 68030), from Motorola's manuals.
//!
//! The opcode word alone does not name the operation or the operand format,
//! so the FPU dispatcher calls these with the first extension word and
//! leaves the result for the CPU model's cycle function.

/// Operand of a general floating-point instruction (`1111 001 000 <ea>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operand {
    /// FPm to FPn.
    FpReg,
    /// `<ea>` to FPn; the format field of the extension word.
    Source(u16),
    /// FMOVE FPn to `<ea>`; the format field.
    Dest(u16),
    /// FMOVECR.
    ConstRom,
}

fn operand(opcode: u16, w2: u16) -> Option<Operand> {
    if opcode & 0xFFC0 != 0xF200 {
        return None;
    }
    let fmt = (w2 >> 10) & 7;
    match w2 >> 13 {
        0 => Some(Operand::FpReg),
        2 if fmt == 7 => Some(Operand::ConstRom),
        2 => Some(Operand::Source(fmt)),
        3 => Some(Operand::Dest(fmt)),
        _ => None,
    }
}

// Formats of the extension word: 0 long, 1 single, 2 extended, 3 packed,
// 4 word, 5 double, 6 byte.
const FMT_SINGLE: u16 = 1;
const FMT_EXTENDED: u16 = 2;
const FMT_DOUBLE: u16 = 5;

fn is_integer_format(fmt: u16) -> bool {
    matches!(fmt, 0 | 4 | 6)
}

/// The operations that take both operands (the destination register is an
/// input): the "dyadic" rows of the coprocessor tables.
fn is_dyadic(opmode: u16) -> bool {
    matches!(opmode, 0x20..=0x28 | 0x38)
}

/// MC68881/MC68882 User's Manual Tables 8-2 and 8-3, column "FPn to FPm":
/// overall execution time in clocks for the 68881 and for the 68882.
fn coprocessor_register_time(opmode: u16) -> Option<(i32, i32)> {
    Some(match opmode {
        0x00 => (33, 21),          // FMOVE
        0x01 | 0x03 => (55, 58),   // FINT, FINTRZ
        0x02 => (687, 690),        // FSINH
        0x04 => (107, 110),        // FSQRT
        0x06 => (571, 574),        // FLOGNP1
        0x08 => (545, 548),        // FETOXM1
        0x09 => (661, 664),        // FTANH
        0x0A => (403, 406),        // FATAN
        0x0C => (581, 584),        // FASIN
        0x0D => (693, 696),        // FATANH
        0x0E => (391, 394),        // FSIN
        0x0F => (473, 476),        // FTAN
        0x10 => (497, 500),        // FETOX
        0x11 | 0x12 => (567, 570), // FTWOTOX, FTENTOX
        0x14 => (525, 528),        // FLOGN
        0x15 | 0x16 => (581, 584), // FLOG10, FLOG2
        0x18 | 0x1A => (35, 38),   // FABS, FNEG
        0x19 => (607, 610),        // FCOSH
        0x1C => (625, 628),        // FACOS
        0x1D => (391, 394),        // FCOS
        0x1E => (45, 48),          // FGETEXP
        0x1F => (31, 34),          // FGETMAN
        0x20 => (103, 108),        // FDIV
        0x21 => (70, 75),          // FMOD
        0x22 | 0x28 => (51, 56),   // FADD, FSUB
        0x23 => (71, 76),          // FMUL
        0x24 => (69, 74),          // FSGLDIV
        0x25 => (100, 105),        // FREM
        0x26 => (41, 46),          // FSCALE
        0x27 => (59, 64),          // FSGLMUL
        0x30..=0x37 => (451, 454), // FSINCOS
        0x38 => (33, 38),          // FCMP
        0x3A => (33, 36),          // FTST
        _ => return None,
    })
}

/// Overall execution time in clocks of a floating-point instruction on an
/// MC68881 (`mc68882` false) or MC68882 with a 68020 or 68030: Tables 8-2
/// and 8-3 of the coprocessors' manual.  The address calculation of Table
/// 8-1 is the caller's.
///
/// The tables have one row for each operation and one column for each
/// operand format.  The columns for a memory operand are the register
/// column plus a constant: on the 68881 an integer adds 27 clocks, a
/// single 19, a double 25 and an extended 23, and each 2 more for an
/// operation with two operands; on the 68882 an integer adds 30 (38 with
/// two operands), a single 13, a double 19 and an extended 25.  A source
/// in a data register of the main processor is 5 clocks less than one in
/// memory, a destination 2 less (the notes below the tables).  On the
/// 68882 the instructions overlap in part ("head" and "tail" times); this
/// function gives the total, as if each ran alone.
///
/// `None` for packed decimal and for what the two tables do not list
/// (FMOVEM, the control registers, FSAVE, FRESTORE).
pub fn fpu_cycles_6888x(mc68882: bool, opcode: u16, w2: u16) -> Option<i32> {
    let pick = |(a, b): (i32, i32)| if mc68882 { b } else { a };
    let opmode = w2 & 0x7F;
    let data_register = (opcode >> 3) & 7 == 0;
    match operand(opcode, w2)? {
        Operand::FpReg => Some(pick(coprocessor_register_time(opmode)?)),
        Operand::ConstRom => Some(pick((29, 32))),
        Operand::Source(fmt) => {
            let base = pick(coprocessor_register_time(opmode)?);
            let dyadic = is_dyadic(opmode);
            let add = match (mc68882, fmt) {
                (false, f) if is_integer_format(f) => 27,
                (false, FMT_SINGLE) => 19,
                (false, FMT_DOUBLE) => 25,
                (false, FMT_EXTENDED) => 23,
                // FMOVE of an integer to FPn: 48 clocks, 27 above the register.
                (true, f) if is_integer_format(f) && opmode == 0 => 27,
                (true, f) if is_integer_format(f) => {
                    if dyadic {
                        38
                    } else {
                        30
                    }
                }
                (true, FMT_SINGLE) => 13,
                (true, FMT_DOUBLE) => 19,
                (true, FMT_EXTENDED) => 25,
                _ => return None,
            } + if !mc68882 && dyadic { 2 } else { 0 };
            Some(base + add - if data_register { 5 } else { 0 })
        }
        Operand::Dest(fmt) => {
            let base = match (mc68882, fmt) {
                (false, f) if is_integer_format(f) => 100,
                (false, FMT_SINGLE) => 80,
                (false, FMT_DOUBLE) => 86,
                (false, FMT_EXTENDED) => 72,
                (true, f) if is_integer_format(f) => 110,
                (true, FMT_SINGLE) => 38,
                (true, FMT_DOUBLE) => 44,
                (true, FMT_EXTENDED) => 50,
                _ => return None,
            };
            Some(base - if data_register { 2 } else { 0 })
        }
    }
}

/// Table 8-6: FMOVE and FMOVEM of the control registers, and FMOVEM of the
/// data registers, without the address calculation: cache case and worst
/// case.  An MC68882 takes two clocks more.  `registers` is how many data
/// registers an FMOVEM moves.
pub fn fpu_transfer_cycles_6888x(
    mc68882: bool,
    opcode: u16,
    w2: u16,
    registers: u8,
) -> Option<(i32, i32)> {
    let mode = (opcode >> 3) & 7;
    let immediate = opcode & 0x3F == 0x3C;
    let control = ((w2 >> 10) & 7).count_ones() as i32;
    // A dynamic list is in a data register and takes 14 clocks more.
    let dynamic = if w2 & 0x0800 != 0 { 14 } else { 0 };
    let data = i32::from(registers);
    let (cache, worst) = match w2 >> 13 {
        4 if control > 1 && immediate => (25 + 6 * control, 29 + 6 * control),
        4 | 5 if control > 1 => (27 + 6 * control, 30 + 6 * control),
        4 if mode <= 1 => (28, 31),
        4 if immediate => (30, 31),
        5 if mode <= 1 => (31, 34),
        4 | 5 => (33, 36),
        6 => (35 + dynamic + 31 * data, 38 + dynamic + 31 * data),
        7 => (37 + dynamic + 25 * data, 40 + dynamic + 25 * data),
        _ => return None,
    };
    let extra = if mc68882 { 2 } else { 0 };
    Some((cache + extra, worst + extra))
}

#[cfg(test)]
mod tests {
    use super::*;

    // fmove.s (a0),fp1 = F210 4480; d1,fp1 = F201 4480; fp0,(a0) = F210 6400;
    // fp0,d2 = F202 6400; fsmul/fmul.s = opmode 23 with format single.
    #[test]
    fn mc68881_table_8_2() {
        let t = |op, w2| fpu_cycles_6888x(false, op, w2);
        assert_eq!(t(0xF200, 0x0400), Some(33)); // fmove fp1,fp0
        assert_eq!(t(0xF210, 0x4400), Some(52)); // fmove.s (a0),fp0
        assert_eq!(t(0xF201, 0x4400), Some(52 - 5)); // fmove.s d1,fp0
        assert_eq!(t(0xF210, 0x4423), Some(92)); // fmul.s (a0),fp0
        assert_eq!(t(0xF210, 0x5423), Some(98)); // fmul.d (a0),fp0
        assert_eq!(t(0xF200, 0x0423), Some(71)); // fmul fp1,fp0
        assert_eq!(t(0xF210, 0x4020), Some(132)); // fdiv.l (a0),fp0
        assert_eq!(t(0xF210, 0x6400), Some(80)); // fmove.s fp0,(a0)
        assert_eq!(t(0xF202, 0x6400), Some(80 - 2)); // fmove.s fp0,d2
        assert_eq!(t(0xF200, 0x040E), Some(391)); // fsin fp1,fp0
        assert_eq!(t(0xF210, 0x4C00), None); // packed
    }

    #[test]
    fn mc68882_table_8_3() {
        let t = |op, w2| fpu_cycles_6888x(true, op, w2);
        assert_eq!(t(0xF200, 0x0400), Some(21)); // fmove fp1,fp0
        assert_eq!(t(0xF210, 0x4400), Some(34)); // fmove.s (a0),fp0
        assert_eq!(t(0xF210, 0x4000), Some(48)); // fmove.l (a0),fp0
        assert_eq!(t(0xF210, 0x4423), Some(89)); // fmul.s (a0),fp0
        assert_eq!(t(0xF210, 0x4022), Some(94)); // fadd.l (a0),fp0
        assert_eq!(t(0xF210, 0x4004), Some(140)); // fsqrt.l (a0),fp0
        assert_eq!(t(0xF210, 0x6400), Some(38)); // fmove.s fp0,(a0)
        assert_eq!(t(0xF210, 0x7400), Some(44)); // fmove.d fp0,(a0)
        assert_eq!(t(0xF200, 0x5C00), Some(32)); // fmovecr
    }
}
