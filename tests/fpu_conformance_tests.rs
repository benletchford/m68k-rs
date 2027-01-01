//! FPU architectural-behaviour tests for the 6888x coprocessor (on a
//! 68030), the 68040 and the 68060: control-register bits, IEEE special
//! operands, conversions, predicates, state frames and exceptions, each
//! checked against the MC68881/MC68882 User's Manual, the M68040 User's
//! Manual (section 9) and the M68060 User's Manual (section 6).

use m68k::NoOpHleHandler;
use m68k::core::cpu::CpuCore;
use m68k::core::memory::AddressBus;
use m68k::core::types::CpuType;
use m68k::fpu::FloatX80;

struct FlatBus {
    mem: Vec<u8>,
}

impl AddressBus for FlatBus {
    fn read_byte(&mut self, address: u32) -> u8 {
        self.mem.get(address as usize).copied().unwrap_or(0)
    }
    fn read_word(&mut self, address: u32) -> u16 {
        (u16::from(self.read_byte(address)) << 8) | u16::from(self.read_byte(address + 1))
    }
    fn read_long(&mut self, address: u32) -> u32 {
        (u32::from(self.read_word(address)) << 16) | u32::from(self.read_word(address + 2))
    }
    fn write_byte(&mut self, address: u32, value: u8) {
        if let Some(b) = self.mem.get_mut(address as usize) {
            *b = value;
        }
    }
    fn write_word(&mut self, address: u32, value: u16) {
        self.write_byte(address, (value >> 8) as u8);
        self.write_byte(address + 1, value as u8);
    }
    fn write_long(&mut self, address: u32, value: u32) {
        self.write_word(address, (value >> 16) as u16);
        self.write_word(address + 2, value as u16);
    }
}

const CODE: u32 = 0x2000;
const DATA: u32 = 0x3000;
const HANDLERS: u32 = 0x4000;
const STACK: u32 = 0x8000;
/// D7 before the program runs; every exception handler overwrites it with
/// its vector number.
const NO_EXCEPTION: u32 = 0xFFFF_FFFF;

/// FPSR condition codes.
const CC_N: u32 = 0x0800_0000;
const CC_Z: u32 = 0x0400_0000;
const CC_NAN: u32 = 0x0100_0000;
/// FPSR exception-status bits.
const EXC_BSUN: u32 = 0x8000;
const EXC_SNAN: u32 = 0x4000;
const EXC_OPERR: u32 = 0x2000;
/// FPSR accrued-exception bits.
const AEXC_IOP: u32 = 0x0080;
const AEXC_INEX: u32 = 0x0008;
const EXC_INEX2: u32 = 0x0200;
const EXC_INEX1: u32 = 0x0100;
const EXC_OVFL: u32 = 0x1000;
const EXC_UNFL: u32 = 0x0800;
const AEXC_OVFL: u32 = 0x0040;
const AEXC_UNFL: u32 = 0x0020;

struct Machine {
    cpu: CpuCore,
    bus: FlatBus,
}

impl Machine {
    /// A reset CPU of `cpu_type` (with its FPU present) in supervisor mode.
    /// Vectors 2-63 each point at a stub `MOVEQ #vector,D7 ; STOP #$2700`.
    fn new(cpu_type: CpuType) -> Self {
        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(cpu_type);
        cpu.fpu_present = true;
        let mut bus = FlatBus {
            mem: vec![0; 0x10000],
        };
        bus.write_long(0, STACK);
        bus.write_long(4, CODE);
        for v in 2..64u32 {
            let stub = HANDLERS + v * 8;
            bus.write_long(v * 4, stub);
            bus.write_word(stub, 0x7E00 | v as u16); // MOVEQ #v,D7
            bus.write_word(stub + 2, 0x4E72); // STOP #$2700
            bus.write_word(stub + 4, 0x2700);
        }
        cpu.reset(&mut bus);
        // The 68060 FPU comes out of reset disabled (PCR.DFP).
        cpu.pcr &= !0x2;
        cpu.dar[7] = NO_EXCEPTION;
        Machine { cpu, bus }
    }

    /// Run `code` at CODE, followed by STOP #$2700, until the CPU stops.
    fn run(&mut self, code: &[u16]) {
        let mut a = CODE;
        for w in code.iter().chain([0x4E72u16, 0x2700].iter()) {
            self.bus.write_word(a, *w);
            a += 2;
        }
        self.cpu.pc = CODE;
        self.cpu.stopped = 0;
        let mut hle = NoOpHleHandler;
        for _ in 0..256 {
            if self.cpu.is_stopped() {
                return;
            }
            self.cpu.step_with_hle_handler(&mut self.bus, &mut hle);
        }
        panic!("program did not reach STOP");
    }

    /// The vector of the exception the program took, if any.
    fn vector(&self) -> Option<u32> {
        (self.cpu.dar[7] != NO_EXCEPTION).then_some(self.cpu.dar[7])
    }

    /// The stacked (SR, PC, format/vector word) of the last exception,
    /// read at the stub's SSP.
    fn frame(&mut self) -> (u16, u32, u16) {
        let sp = self.cpu.dar[15];
        (
            self.bus.read_word(sp),
            self.bus.read_long(sp + 2),
            self.bus.read_word(sp + 6),
        )
    }
}

fn x80(sign_exp: u16, mantissa: u64) -> FloatX80 {
    FloatX80 { sign_exp, mantissa }
}

fn bits(v: FloatX80) -> (u16, u64) {
    (v.sign_exp, v.mantissa)
}

/// Extended signaling NaN (quiet bit 62 clear) and its quieted form.
const SNAN_X: (u16, u64) = (0x7FFF, 0xA000_0000_0000_0000);
const SNAN_X_QUIET: (u16, u64) = (0x7FFF, 0xE000_0000_0000_0000);

const ALL_FPUS: [CpuType; 3] = [CpuType::M68030, CpuType::M68040, CpuType::M68060];

#[test]
fn fp_stores_reject_pc_relative_destinations() {
    for cpu in ALL_FPUS {
        for ea in [0xf23a, 0xf23b] {
            for ext in [
                0x6000, 0x6400, 0x6800, 0x6c00, 0x7000, 0x7400, 0x7800, 0x7c00, 0xa800, 0xbc00,
                0xf080,
            ] {
                let mut m = Machine::new(cpu);
                m.bus.write_long(CODE + 0x44, 0xdead_beef);
                m.run(&[ea, ext, 0x0040]);
                assert_eq!(m.vector(), Some(11), "{cpu:?} {ea:x} {ext:x}");
                assert_eq!(m.bus.read_long(CODE + 0x44), 0xdead_beef);
            }
        }
    }
}

#[test]
fn m040_reset_restores_the_null_fpu_state() {
    let mut m = Machine::new(CpuType::M68040);
    for _ in 0..2 {
        assert!(
            m.cpu
                .fpr
                .iter()
                .all(|v| v.is_nan() && !v.sign() && !v.is_signaling_nan())
        );
        assert_eq!((m.cpu.fpcr, m.cpu.fpsr, m.cpu.fpiar), (0, 0, 0));
        assert!(m.cpu.fpu_just_reset);
        m.cpu.fpr.fill(FloatX80::infinity(true));
        m.cpu.fpcr = 0x1234;
        m.cpu.fpsr = CC_N;
        m.cpu.fpiar = CODE;
        m.cpu.fpu_just_reset = false;
        m.cpu.reset(&mut m.bus);
    }
}

#[test]
fn unused_fpcr_and_fpsr_bits_read_as_zero() {
    for cpu in ALL_FPUS {
        let mut m = Machine::new(cpu);
        m.cpu.dar[0] = 0xFFFF_FFFF;
        m.run(&[
            0xF200, 0x9000, // FMOVE.L D0,FPCR
            0xF201, 0xB000, // FMOVE.L FPCR,D1
        ]);
        assert_eq!(m.cpu.dar[1], 0x0000_FFF0, "{cpu:?} FPCR");

        let mut m = Machine::new(cpu);
        m.cpu.dar[0] = 0xFFFF_FFFF;
        m.run(&[
            0xF200, 0x8800, // FMOVE.L D0,FPSR
            0xF201, 0xA800, // FMOVE.L FPSR,D1
            0xF200, 0x8400, // FMOVE.L D0,FPIAR
            0xF202, 0xA400, // FMOVE.L FPIAR,D2
        ]);
        assert_eq!(m.cpu.dar[1], 0x0FFF_FFF8, "{cpu:?} FPSR");
        assert_eq!(m.cpu.dar[2], 0xFFFF_FFFF, "{cpu:?} FPIAR is 32 bits");
    }
}

#[test]
fn fmovem_control_list_masks_each_register() {
    // FMOVEM.L (A0),FPCR/FPSR/FPIAR from three all-ones longs.
    let mut m = Machine::new(CpuType::M68030);
    for i in 0..3 {
        m.bus.write_long(DATA + 4 * i, 0xFFFF_FFFF);
    }
    m.cpu.dar[8] = DATA;
    m.run(&[0xF210, 0x9C00]);
    assert_eq!(m.cpu.fpcr, 0x0000_FFF0);
    assert_eq!(m.cpu.fpsr, 0x0FFF_FFF8);
    assert_eq!(m.cpu.fpiar, 0xFFFF_FFFF);
}

/// Run `FOP FP1,FP0` (register form, `opmode`) with FP1 = `src`, FP0 =
/// `dst` and FPSR cleared.
fn reg_op(cpu: CpuType, opmode: u16, src: (u16, u64), dst: (u16, u64)) -> Machine {
    reg_op_fpcr(cpu, opmode, src, dst, 0)
}

/// `reg_op` with FPCR = `fpcr`.
fn reg_op_fpcr(cpu: CpuType, opmode: u16, src: (u16, u64), dst: (u16, u64), fpcr: u32) -> Machine {
    let mut m = Machine::new(cpu);
    m.cpu.fpr[1] = x80(src.0, src.1);
    m.cpu.fpr[0] = x80(dst.0, dst.1);
    m.cpu.fpsr = 0;
    m.cpu.fpcr = fpcr;
    m.run(&[0xF200, 0x0400 | opmode]);
    m
}

#[test]
fn m040_fpiar_accepts_an_address_register_in_both_directions() {
    let mut m = Machine::new(CpuType::M68040);
    m.cpu.set_a(2, 0x1234_5678);
    m.run(&[0xF20A, 0x8400, 0xF20B, 0xA400]);
    assert_eq!(m.vector(), None);
    assert_eq!(m.cpu.a(3), 0x1234_5678);
}

#[test]
fn m040_invalid_fpu_encodings_trap_before_address_side_effects() {
    for (opcode, command) in [
        (0xF223, 0xD080),
        (0xF21A, 0xF080),
        (0xF23A, 0xF080),
        (0xF23B, 0xF080),
        (0xF223, 0x407F),
        (0xF21A, 0x407F),
        (0xF20A, 0x9000),
        (0xF20A, 0xA800),
    ] {
        let mut m = Machine::new(CpuType::M68040);
        m.cpu.set_a(2, DATA);
        m.cpu.set_a(3, DATA);
        m.cpu.fpiar = 0x1234;
        m.run(&[opcode, command]);
        assert_eq!(m.vector(), Some(11), "{opcode:04X} {command:04X}");
        assert_eq!((m.cpu.a(2), m.cpu.a(3), m.cpu.fpiar), (DATA, DATA, 0x1234));
    }
}

#[test]
fn signaling_nan_operand_raises_snan_but_not_operr() {
    // An SNaN operand is an SNAN exception, not an operand error; the
    // result is the NaN made quiet (MC68881/MC68882UM 4.6.4).
    let one = (0x3FFF, 0x8000_0000_0000_0000);
    for cpu in ALL_FPUS {
        // FMOVE, FADD, FMUL, FDIV, FSQRT, FCMP.
        for opmode in [0x00, 0x22, 0x23, 0x20, 0x04, 0x38] {
            let m = reg_op(cpu, opmode, SNAN_X, one);
            assert_eq!(
                m.cpu.fpsr,
                CC_NAN | EXC_SNAN | AEXC_IOP,
                "{cpu:?} opmode {opmode:#x}"
            );
            if opmode != 0x38 {
                assert_eq!(
                    bits(m.cpu.fpr[0]),
                    SNAN_X_QUIET,
                    "{cpu:?} opmode {opmode:#x}"
                );
            }
        }
        // A signaling NaN destination is quieted and wins.
        let m = reg_op(cpu, 0x22, one, SNAN_X);
        assert_eq!(m.cpu.fpsr, CC_NAN | EXC_SNAN | AEXC_IOP, "{cpu:?}");
        assert_eq!(bits(m.cpu.fpr[0]), SNAN_X_QUIET, "{cpu:?}");
    }
}

#[test]
fn single_and_double_signaling_nan_sources_raise_snan() {
    for cpu in ALL_FPUS {
        // FMOVE.S (A0),FP0 with $7F800001.
        let mut m = Machine::new(cpu);
        m.bus.write_long(DATA, 0x7F80_0001);
        m.cpu.dar[8] = DATA;
        m.run(&[0xF210, 0x4400]);
        assert_eq!(
            bits(m.cpu.fpr[0]),
            (0x7FFF, 0xC000_0100_0000_0000),
            "{cpu:?}"
        );
        assert_eq!(m.cpu.fpsr, CC_NAN | EXC_SNAN | AEXC_IOP, "{cpu:?} .S");

        // FMOVE.D (A0),FP0 with $7FF00000_00000001.
        let mut m = Machine::new(cpu);
        m.bus.write_long(DATA, 0x7FF0_0000);
        m.bus.write_long(DATA + 4, 0x0000_0001);
        m.cpu.dar[8] = DATA;
        m.run(&[0xF210, 0x5400]);
        assert_eq!(
            bits(m.cpu.fpr[0]),
            (0x7FFF, 0xC000_0000_0000_0800),
            "{cpu:?}"
        );
        assert_eq!(m.cpu.fpsr, CC_NAN | EXC_SNAN | AEXC_IOP, "{cpu:?} .D");

        // A quiet single NaN converts without an exception.
        let mut m = Machine::new(cpu);
        m.bus.write_long(DATA, 0x7FC0_0000);
        m.cpu.dar[8] = DATA;
        m.run(&[0xF210, 0x4400]);
        assert_eq!(m.cpu.fpsr, CC_NAN, "{cpu:?} quiet .S");
    }
}

#[test]
fn fmove_x_out_quiets_a_signaling_nan_and_rebuilds_the_exception_byte() {
    for cpu in ALL_FPUS {
        // FMOVE.X FP0,(A0) of an SNaN: SNAN set, quiet NaN stored, the
        // condition codes untouched.
        let mut m = Machine::new(cpu);
        m.cpu.fpr[0] = x80(SNAN_X.0, SNAN_X.1);
        m.cpu.fpsr = 0;
        m.cpu.dar[8] = DATA;
        m.run(&[0xF210, 0x6800]);
        assert_eq!(m.bus.read_long(DATA), 0x7FFF_0000, "{cpu:?}");
        assert_eq!(m.bus.read_long(DATA + 4), 0xE000_0000, "{cpu:?}");
        assert_eq!(m.cpu.fpsr, EXC_SNAN | AEXC_IOP, "{cpu:?}");

        // A quiet NaN goes out unchanged; the previous instruction's
        // exception byte is cleared, the accrued byte and CC stay.
        let mut m = Machine::new(cpu);
        m.cpu.fpr[0] = x80(SNAN_X_QUIET.0, SNAN_X_QUIET.1);
        m.cpu.fpsr = CC_NAN | EXC_SNAN | AEXC_IOP;
        m.cpu.dar[8] = DATA;
        m.run(&[0xF210, 0x6800]);
        assert_eq!(m.bus.read_long(DATA + 4), 0xE000_0000, "{cpu:?}");
        assert_eq!(m.cpu.fpsr, CC_NAN | AEXC_IOP, "{cpu:?}");
    }
}

#[test]
fn nan_operand_keeps_its_sign_and_wins_over_other_rules() {
    let zero = (0x0000, 0);
    let qnan = (0x7FFF, 0xC000_0000_0000_0000);
    let inf = (0x7FFF, 0);
    for cpu in ALL_FPUS {
        // FSUB: dst - src with a NaN src is that NaN, not its negation.
        let m = reg_op(cpu, 0x28, qnan, zero);
        assert_eq!(bits(m.cpu.fpr[0]), qnan, "{cpu:?} FSUB");
        assert_eq!(m.cpu.fpsr, CC_NAN, "{cpu:?} FSUB");
    }
    // FSCALE (6888x; the 040/060 leave it to their software packages): a
    // NaN destination is returned ahead of the infinite-count OPERR, and a
    // NaN count is returned too.
    let m = reg_op(CpuType::M68030, 0x26, inf, SNAN_X);
    assert_eq!(bits(m.cpu.fpr[0]), SNAN_X_QUIET);
    assert_eq!(m.cpu.fpsr, CC_NAN | EXC_SNAN | AEXC_IOP);
    let m = reg_op(CpuType::M68030, 0x26, SNAN_X, qnan);
    assert_eq!(bits(m.cpu.fpr[0]), qnan);
    assert_eq!(m.cpu.fpsr, CC_NAN | EXC_SNAN | AEXC_IOP);
    let m = reg_op(CpuType::M68030, 0x26, qnan, zero);
    assert_eq!(bits(m.cpu.fpr[0]), qnan);
    assert_eq!(m.cpu.fpsr, CC_NAN);
}

#[test]
fn fabs_and_fneg_round_the_result_not_the_operand() {
    // -sqrt(2) and +sqrt(2) in extended; rounded to single toward minus
    // infinity |-sqrt(2)| is $B504F3 (truncated), not $B504F4.
    let neg_root2 = (0xBFFF, 0xB504_F333_F9DE_6484);
    let pos_root2 = (0x3FFF, 0xB504_F333_F9DE_6484);
    let trunc = 0xB504_F300_0000_0000;
    for cpu in [CpuType::M68040, CpuType::M68060] {
        // FSABS / FSNEG under RM / RP.
        let m = reg_op_fpcr(cpu, 0x58, neg_root2, (0, 0), 0x20);
        assert_eq!(bits(m.cpu.fpr[0]), (0x3FFF, trunc), "{cpu:?} FSABS RM");
        assert_eq!(m.cpu.fpsr, EXC_INEX2 | AEXC_INEX, "{cpu:?} FSABS RM");
        let m = reg_op_fpcr(cpu, 0x5A, pos_root2, (0, 0), 0x30);
        assert_eq!(bits(m.cpu.fpr[0]), (0xBFFF, trunc), "{cpu:?} FSNEG RP");
    }
    // FABS / FNEG with FPCR single precision on every FPU.
    for cpu in ALL_FPUS {
        let m = reg_op_fpcr(cpu, 0x18, neg_root2, (0, 0), 0x60);
        assert_eq!(bits(m.cpu.fpr[0]), (0x3FFF, trunc), "{cpu:?} FABS RM.S");
        let m = reg_op_fpcr(cpu, 0x1A, pos_root2, (0, 0), 0x70);
        assert_eq!(bits(m.cpu.fpr[0]), (0xBFFF, trunc), "{cpu:?} FNEG RP.S");
    }
}

#[test]
fn fcmp_of_equal_infinities_sets_the_infinity_sign() {
    let pinf = (0x7FFF, 0);
    let ninf = (0xFFFF, 0);
    for cpu in ALL_FPUS {
        let m = reg_op(cpu, 0x38, ninf, ninf);
        assert_eq!(m.cpu.fpsr, CC_N | CC_Z, "{cpu:?} -inf vs -inf");
        let m = reg_op(cpu, 0x38, pinf, pinf);
        assert_eq!(m.cpu.fpsr, CC_Z, "{cpu:?} +inf vs +inf");
        let m = reg_op(cpu, 0x38, pinf, ninf);
        assert_eq!(m.cpu.fpsr, CC_N, "{cpu:?} -inf vs +inf");
        // The destination is not written.
        assert_eq!(bits(m.cpu.fpr[0]), ninf, "{cpu:?}");
    }
}

/// FMOVECR #offset,FP0 on a 6888x under FPCR `fpcr`.
fn fmovecr(offset: u16, fpcr: u32) -> Machine {
    let mut m = Machine::new(CpuType::M68030);
    m.cpu.fpcr = fpcr;
    m.cpu.fpsr = 0;
    m.run(&[0xF200, 0x5C00 | offset]);
    m
}

#[test]
fn fmovecr_rounds_the_rom_constant_and_reports_inexact() {
    let inex = EXC_INEX2 | AEXC_INEX;
    // pi under each rounding mode, then at single and double precision.
    for (fpcr, mant) in [
        (0x00, 0xC90F_DAA2_2168_C235),
        (0x10, 0xC90F_DAA2_2168_C234),
        (0x20, 0xC90F_DAA2_2168_C234),
        (0x30, 0xC90F_DAA2_2168_C235),
        (0x40, 0xC90F_DB00_0000_0000),
        (0x80, 0xC90F_DAA2_2168_C000),
    ] {
        let m = fmovecr(0x00, fpcr);
        assert_eq!(bits(m.cpu.fpr[0]), (0x4000, mant), "pi fpcr {fpcr:#x}");
        assert_eq!(m.cpu.fpsr, inex, "pi fpcr {fpcr:#x}");
    }
    // 10^256 in RN is the correctly rounded value, inexact.
    let m = fmovecr(0x3B, 0);
    assert_eq!(bits(m.cpu.fpr[0]), (0x4351, 0xAA7E_EBFB_9DF9_DE8E));
    assert_eq!(m.cpu.fpsr, inex);
    // 10^16 is exact in extended, but not in single.
    let m = fmovecr(0x37, 0);
    assert_eq!(bits(m.cpu.fpr[0]), (0x4034, 0x8E1B_C9BF_0400_0000));
    assert_eq!(m.cpu.fpsr, 0);
    let m = fmovecr(0x37, 0x40);
    assert_eq!(m.cpu.fpsr, inex);
    // e under RP is one ulp above its RN pattern.
    let m = fmovecr(0x0C, 0x30);
    assert_eq!(bits(m.cpu.fpr[0]), (0x4000, 0xADF8_5458_A2BB_4A9B));
    // An offset with no constant is an exact +0.0.
    let m = fmovecr(0x0F, 0);
    assert_eq!(bits(m.cpu.fpr[0]), (0, 0));
    assert_eq!(m.cpu.fpsr, CC_Z);
}

#[test]
fn packed_decimal_conversions_report_inexact() {
    // The 68040 runs packed decimal natively here only with its
    // unimplemented-instruction emulation on (the default).
    for cpu in [CpuType::M68030, CpuType::M68040] {
        // FMOVE.P (A0),FP0 of 1E-1: inexact decimal input, INEX1.
        let mut m = Machine::new(cpu);
        m.bus.write_long(DATA, 0x4001_0001);
        m.cpu.dar[8] = DATA;
        m.run(&[0xF210, 0x4C00]);
        assert_eq!(
            bits(m.cpu.fpr[0]),
            (0x3FFB, 0xCCCC_CCCC_CCCC_CCCD),
            "{cpu:?}"
        );
        assert_eq!(m.cpu.fpsr, EXC_INEX1 | AEXC_INEX, "{cpu:?} in");

        // FMOVE.P FP0,(A0){#3} of 123456: 1.23E5, inexact, INEX2.
        let mut m = Machine::new(cpu);
        m.cpu.fpr[0] = x80(0x400F, 0xF120_0000_0000_0000);
        m.cpu.dar[8] = DATA;
        m.run(&[0xF210, 0x6C03]);
        assert_eq!(m.bus.read_long(DATA), 0x0005_0001, "{cpu:?}");
        assert_eq!(m.bus.read_long(DATA + 4), 0x2300_0000, "{cpu:?}");
        assert_eq!(m.cpu.fpsr, EXC_INEX2 | AEXC_INEX, "{cpu:?} out");

        // An exact conversion raises nothing: 123456 with k = 6.
        let mut m = Machine::new(cpu);
        m.cpu.fpr[0] = x80(0x400F, 0xF120_0000_0000_0000);
        m.cpu.dar[8] = DATA;
        m.run(&[0xF210, 0x6C06]);
        assert_eq!(m.bus.read_long(DATA + 4), 0x2345_6000, "{cpu:?}");
        assert_eq!(m.cpu.fpsr, 0, "{cpu:?} exact out");
    }
}

#[test]
fn a_packed_nan_keeps_its_payload() {
    // MC68881/MC68882UM table 3-4, note 1: the fraction of a packed NaN
    // is moved bit for bit into the mantissa, and its second bit clear
    // makes it a signaling one.
    let load = |cpu, longs: [u32; 3]| {
        let mut m = Machine::new(cpu);
        for (i, long) in longs.into_iter().enumerate() {
            m.bus.write_long(DATA + 4 * i as u32, long);
        }
        m.cpu.dar[8] = DATA;
        m.run(&[0xF210, 0x4C00]); // FMOVE.P (A0),FP0
        m
    };
    for cpu in [CpuType::M68030, CpuType::M68040] {
        let m = load(cpu, [0x7FFF_0000, 0xC000_0000, 0x0000_0001]);
        assert_eq!(
            bits(m.cpu.fpr[0]),
            (0x7FFF, 0xC000_0000_0000_0001),
            "{cpu:?}"
        );
        assert_eq!(m.cpu.fpsr, CC_NAN, "{cpu:?}");

        let m = load(cpu, [0xFFFF_0000, 0x8000_0000, 0x0000_0001]);
        assert_eq!(
            bits(m.cpu.fpr[0]),
            (0xFFFF, 0xC000_0000_0000_0001),
            "{cpu:?} signaling"
        );
        assert_eq!(
            m.cpu.fpsr,
            CC_N | CC_NAN | EXC_SNAN | AEXC_IOP,
            "{cpu:?} signaling"
        );
    }
}

#[test]
fn packed_decimal_move_out_follows_the_rounding_mode_and_the_operand() {
    for cpu in [CpuType::M68030, CpuType::M68040] {
        // FMOVE.P FP0,(A0){#3} of 123456 in each rounding mode: only
        // toward plus infinity is it 1.24E5.
        for (fpcr, digits) in [
            (0x00, 0x2300_0000),
            (0x10, 0x2300_0000),
            (0x20, 0x2300_0000),
            (0x30, 0x2400_0000),
        ] {
            let mut m = Machine::new(cpu);
            m.cpu.fpcr = fpcr;
            m.cpu.fpr[0] = x80(0x400F, 0xF120_0000_0000_0000);
            m.cpu.dar[8] = DATA;
            m.run(&[0xF210, 0x6C03]);
            assert_eq!(m.bus.read_long(DATA), 0x0005_0001, "{cpu:?} {fpcr:#x}");
            assert_eq!(m.bus.read_long(DATA + 4), digits, "{cpu:?} {fpcr:#x}");
            assert_eq!(m.cpu.fpsr, EXC_INEX2 | AEXC_INEX, "{cpu:?} {fpcr:#x}");
        }

        // An infinity is stored as its extended image, which is the
        // packed infinity: SE and both y bits over the exponent $FFF.
        let mut m = Machine::new(cpu);
        m.cpu.fpr[0] = x80(0xFFFF, 0);
        m.cpu.dar[8] = DATA;
        m.run(&[0xF210, 0x6C03]);
        assert_eq!(m.bus.read_long(DATA), 0xFFFF_0000, "{cpu:?}");
        assert_eq!(m.bus.read_long(DATA + 4), 0, "{cpu:?}");
        assert_eq!(m.cpu.fpsr, 0, "{cpu:?} infinity");

        // The largest number has a four-digit decimal exponent: its
        // thousands digit is in bits 15-12 and OPERR is raised.
        let mut m = Machine::new(cpu);
        m.cpu.fpr[0] = x80(0x7FFE, 0xFFFF_FFFF_FFFF_FFFF);
        m.cpu.dar[8] = DATA;
        m.run(&[0xF210, 0x6C03]);
        assert_eq!(m.bus.read_long(DATA), 0x0932_4001, "{cpu:?}");
        assert_eq!(m.bus.read_long(DATA + 4), 0x1900_0000, "{cpu:?}");
        assert_eq!(
            m.cpu.fpsr,
            EXC_OPERR | EXC_INEX2 | AEXC_IOP | AEXC_INEX,
            "{cpu:?} huge"
        );

        // A dynamic k-factor of zero in D1: 0.1 to no decimal places.
        let mut m = Machine::new(cpu);
        m.cpu.fpr[0] = x80(0x3FFB, 0xCCCC_CCCC_CCCC_CCCD);
        m.cpu.dar[8] = DATA;
        m.cpu.dar[1] = 0xFFFF_FF80;
        m.bus.write_long(DATA, 0xAAAA_AAAA);
        m.bus.write_long(DATA + 4, 0xAAAA_AAAA);
        m.bus.write_long(DATA + 8, 0xAAAA_AAAA);
        m.run(&[0xF210, 0x7C10]);
        assert_eq!(m.bus.read_long(DATA), 0, "{cpu:?}");
        assert_eq!(m.bus.read_long(DATA + 4), 0, "{cpu:?}");
        assert_eq!(m.bus.read_long(DATA + 8), 0, "{cpu:?}");
        assert_eq!(m.cpu.fpsr, EXC_INEX2 | AEXC_INEX, "{cpu:?} k = 0");
    }
}

#[test]
fn a_denormalized_result_underflows_whether_or_not_it_is_inexact() {
    // MC68881/MC68882UM 6.1.5: an underflow is a result too small to be
    // normalized. The accrued bit also needs it to be inexact (6.1.10).
    const DENORMAL: (u16, u64) = (0x0000, 0x0100_0000_0000_0000);
    for cpu in [CpuType::M68030, CpuType::M68040] {
        // FMOVE.X, FABS and FNEG of a denormalized register.
        for (name, opmode, sign) in [("FMOVE", 0x00, 0), ("FABS", 0x18, 0), ("FNEG", 0x1A, 1)] {
            let mut m = Machine::new(cpu);
            m.cpu.fpr[1] = x80(DENORMAL.0, DENORMAL.1);
            m.run(&[0xF200, 0x0400 | opmode]);
            assert_eq!(
                bits(m.cpu.fpr[0]),
                (sign << 15, DENORMAL.1),
                "{cpu:?} {name}"
            );
            assert_eq!(m.cpu.fpsr & 0xFFFF, EXC_UNFL, "{cpu:?} {name}");
        }
        // The exact product of two normalized numbers: 2^-8195 squared.
        let mut m = Machine::new(cpu);
        m.cpu.fpr[0] = x80(0x1FFC, 0x8000_0000_0000_0000);
        m.cpu.fpr[1] = x80(0x1FFC, 0x8000_0000_0000_0000);
        m.run(&[0xF200, 0x0423]);
        assert_eq!(bits(m.cpu.fpr[0]), DENORMAL, "{cpu:?}");
        assert_eq!(m.cpu.fpsr & 0xFFFF, EXC_UNFL, "{cpu:?} product");
        // An inexact one sets the accrued bits as well: a third of it.
        let mut m = Machine::new(cpu);
        m.cpu.fpr[0] = x80(DENORMAL.0, DENORMAL.1);
        m.cpu.fpr[1] = x80(0x4000, 0xC000_0000_0000_0000);
        m.run(&[0xF200, 0x0420]);
        assert_eq!(
            m.cpu.fpsr & 0xFFFF,
            EXC_UNFL | EXC_INEX2 | AEXC_UNFL | AEXC_INEX,
            "{cpu:?} quotient"
        );
        // The remainder of a denormalized number by a larger one is that
        // number: FMOD and FREM.
        for opmode in [0x21, 0x25] {
            let mut m = Machine::new(cpu);
            m.cpu.fpr[0] = x80(DENORMAL.0, DENORMAL.1);
            m.cpu.fpr[1] = x80(0x4000, 0xC000_0000_0000_0000);
            m.run(&[0xF200, 0x0400 | opmode]);
            assert_eq!(bits(m.cpu.fpr[0]), DENORMAL, "{cpu:?} {opmode:#x}");
            assert_eq!(m.cpu.fpsr & 0xFFFF, EXC_UNFL, "{cpu:?} {opmode:#x}");
        }
        // FTST and FCMP do not produce a result, so they do not underflow.
        for opmode in [0x3A, 0x38] {
            let mut m = Machine::new(cpu);
            m.cpu.fpr[0] = x80(0x3FFF, 0x8000_0000_0000_0000);
            m.cpu.fpr[1] = x80(DENORMAL.0, DENORMAL.1);
            m.run(&[0xF200, 0x0400 | opmode]);
            assert_eq!(m.cpu.fpsr & 0xFFFF, 0, "{cpu:?} {opmode:#x}");
        }
        // FMOVE.D to memory of a number below the double's normalized
        // range that the double holds exactly: 2^-1030.
        let mut m = Machine::new(cpu);
        m.cpu.fpr[0] = x80(0x3BF9, 0x8000_0000_0000_0000);
        m.cpu.dar[8] = DATA;
        m.run(&[0xF210, 0x7400]);
        assert_eq!(m.bus.read_long(DATA), 0x0000_1000, "{cpu:?}");
        assert_eq!(m.cpu.fpsr & 0xFFFF, EXC_UNFL, "{cpu:?} move out");
        // FMOVE.X to memory of a denormalized number stores it as it is.
        let mut m = Machine::new(cpu);
        m.cpu.fpr[0] = x80(DENORMAL.0, DENORMAL.1);
        m.cpu.dar[8] = DATA;
        m.run(&[0xF210, 0x6800]);
        assert_eq!(m.bus.read_long(DATA), 0, "{cpu:?}");
        assert_eq!(m.bus.read_long(DATA + 4), 0x0100_0000, "{cpu:?}");
        assert_eq!(m.cpu.fpsr & 0xFFFF, EXC_UNFL, "{cpu:?} extended move out");
        // The smallest normalized number has a zero exponent too.
        let mut m = Machine::new(cpu);
        m.cpu.fpr[0] = x80(0, 0x8000_0000_0000_0000);
        m.cpu.dar[8] = DATA;
        m.run(&[0xF210, 0x6800]);
        assert_eq!(m.cpu.fpsr & 0xFFFF, 0, "{cpu:?} smallest normal");
    }
}

#[test]
fn a_function_of_a_denormalized_operand_underflows_inexactly() {
    // The sine of a number this small is the number, less a term too
    // small to represent: an inexact result that cannot be normalized.
    // FSIN FP1,FP0, on the 68060 with its package's work done here.
    const DENORMAL: (u16, u64) = (0x0000, 0x4000_0000_0000_0000);
    for cpu in ALL_FPUS {
        let mut m = Machine::new(cpu);
        m.cpu.emulate_unimplemented_060 = true;
        m.cpu.fpr[1] = x80(DENORMAL.0, DENORMAL.1);
        m.run(&[0xF200, 0x040E]);
        assert_eq!(m.vector(), None, "{cpu:?}");
        assert_eq!(bits(m.cpu.fpr[0]), DENORMAL, "{cpu:?}");
        assert_eq!(
            m.cpu.fpsr,
            EXC_UNFL | EXC_INEX2 | AEXC_UNFL | AEXC_INEX,
            "{cpu:?}"
        );
    }
}

#[test]
fn m040_precision_limits_the_exponent_before_storing_extended_results() {
    let power = |exp: i32| ((0x3FFF + exp) as u16, 1u64 << 63);
    let cpu = CpuType::M68040;
    for (op, fpcr, limit, width) in [
        (0x63, 0x80u32, 128, 24),
        (0x23, 0x40, 128, 24),
        (0x67, 0x40, 1024, 53),
        (0x23, 0x80, 1024, 53),
    ] {
        let mul = |mode: u32, a, b| reg_op_fpcr(cpu, op, power(a), power(b), fpcr | mode);
        let overflow = mul(0, limit - 1, 1);
        assert!(overflow.cpu.fpr[0].is_inf());
        assert_ne!(overflow.cpu.fpsr & EXC_OVFL, 0);
        let finite = mul(0x20, limit - 1, 1);
        assert_eq!(
            bits(finite.cpu.fpr[0]),
            (power(limit - 1).0, u64::MAX << (64 - width))
        );
        let tiny = 2 - limit - (width - 1);
        let exact = mul(0, tiny + 1, -1);
        assert_eq!(bits(exact.cpu.fpr[0]), power(tiny));
        assert_eq!(exact.cpu.fpsr & (EXC_UNFL | EXC_INEX2), EXC_UNFL);
        let half = mul(0, tiny, -1);
        assert!(half.cpu.fpr[0].is_zero());
        assert_eq!(half.cpu.fpsr & (EXC_UNFL | EXC_INEX2), EXC_UNFL | EXC_INEX2);
        assert_eq!(bits(mul(0x30, tiny, -1).cpu.fpr[0]), power(tiny));
    }
    for (op, b) in [(0x27, 1), (0x24, -1)] {
        let wide = reg_op_fpcr(cpu, op, power(b), power(127), 0x40);
        assert_eq!(bits(wide.cpu.fpr[0]), power(128));
    }
}

#[test]
fn an_overflow_sets_inex2_only_for_a_rounded_mantissa() {
    // MC68881/MC68882UM 6.1.7: an overflow is recorded as inexact in the
    // accrued byte; INEX2 itself may stay clear.
    const MAX: (u16, u64) = (0x7FFE, 0xFFFF_FFFF_FFFF_FFFF);
    for cpu in [CpuType::M68030, CpuType::M68040] {
        // The largest number plus itself: an exact sum, out of range.
        let mut m = Machine::new(cpu);
        m.cpu.fpr[0] = x80(MAX.0, MAX.1);
        m.cpu.fpr[1] = x80(MAX.0, MAX.1);
        m.run(&[0xF200, 0x0422]);
        assert_eq!(bits(m.cpu.fpr[0]), (0x7FFF, 0), "{cpu:?}");
        assert_eq!(
            m.cpu.fpsr & 0xFFFF,
            EXC_OVFL | AEXC_OVFL | AEXC_INEX,
            "{cpu:?} exact"
        );
        // Times itself: 128 bits of product to round.
        let mut m = Machine::new(cpu);
        m.cpu.fpr[0] = x80(MAX.0, MAX.1);
        m.cpu.fpr[1] = x80(MAX.0, MAX.1);
        m.run(&[0xF200, 0x0423]);
        assert_eq!(
            m.cpu.fpsr & 0xFFFF,
            EXC_OVFL | EXC_INEX2 | AEXC_OVFL | AEXC_INEX,
            "{cpu:?} inexact"
        );
        // FMOVE.S to memory of 2^200.
        let mut m = Machine::new(cpu);
        m.cpu.fpr[0] = x80(0x40C7, 0x8000_0000_0000_0000);
        m.cpu.dar[8] = DATA;
        m.run(&[0xF210, 0x6400]);
        assert_eq!(m.bus.read_long(DATA), 0x7F80_0000, "{cpu:?}");
        assert_eq!(
            m.cpu.fpsr & 0xFFFF,
            EXC_OVFL | AEXC_OVFL | AEXC_INEX,
            "{cpu:?} move out"
        );
    }
}

#[test]
fn an_unnormalized_register_is_stored_normalized() {
    // MC68881/MC68882UM 3.5.2: a move out never produces an unnormalized
    // number. FMOVEM, which does not convert, is how one gets in.
    for cpu in [CpuType::M68030, CpuType::M68040] {
        let mut m = Machine::new(cpu);
        m.cpu.fpr[0] = x80(0xC002, 0x0123_4567_89AB_CDEF);
        m.cpu.dar[8] = DATA;
        // FMOVE.X FP0,(A0)
        m.run(&[0xF210, 0x6800]);
        assert_eq!(m.bus.read_long(DATA), 0xBFFB_0000, "{cpu:?}");
        assert_eq!(m.bus.read_long(DATA + 4), 0x91A2_B3C4, "{cpu:?}");
        assert_eq!(m.bus.read_long(DATA + 8), 0xD5E6_F780, "{cpu:?}");
        assert_eq!(m.cpu.fpsr & 0xFFFF, 0, "{cpu:?}");
        // FMOVEM.X FP0,(A0) stores the register as it is.
        m.run(&[0xF210, 0xF080]);
        assert_eq!(m.bus.read_long(DATA), 0xC002_0000, "{cpu:?}");
        assert_eq!(m.bus.read_long(DATA + 4), 0x0123_4567, "{cpu:?}");
    }
}

/// A conditional instruction's encoding for a predicate.
type PredicateForm = (&'static str, fn(u16) -> Vec<u16>);

#[test]
fn ieee_nonaware_predicates_signal_bsun_on_unordered() {
    // FBcc.W *+4, FScc D0, FDBcc D0,*+4 and FTRAPcc for every predicate,
    // with each condition code an operation can produce.
    let forms: [PredicateForm; 4] = [
        ("FBcc", |p| vec![0xF280 | p, 0x0002]),
        ("FScc", |p| vec![0xF240, p]),
        ("FDBcc", |p| vec![0xF248, p, 0x0002]),
        ("FTRAPcc", |p| vec![0xF27C, p]),
    ];
    for cpu in ALL_FPUS {
        for (name, code) in forms {
            // FScc/FDBcc/FTRAPcc are left to the 68060 software package.
            if cpu == CpuType::M68060 && name != "FBcc" {
                continue;
            }
            for p in 0..32u16 {
                for cc in [0, CC_NAN, CC_Z, CC_N, CC_N | CC_NAN] {
                    let mut m = Machine::new(cpu);
                    m.cpu.fpsr = cc;
                    m.run(&code(p));
                    let want = if p & 0x10 != 0 && cc & CC_NAN != 0 {
                        cc | EXC_BSUN | AEXC_IOP
                    } else {
                        cc
                    };
                    assert_eq!(
                        m.cpu.fpsr, want,
                        "{cpu:?} {name} predicate {p:#x} cc {cc:#x}"
                    );
                }
            }
        }
    }
}

#[test]
fn rounded_opmodes_are_f_line_on_a_6888x() {
    let one = (0x3FFF, 0x8000_0000_0000_0000);
    // FSADD, FDMUL, FSSQRT, FDMOVE (register and memory source forms).
    for opmode in [0x62u16, 0x67, 0x41, 0x44] {
        let mut m = Machine::new(CpuType::M68030);
        m.cpu.fpr[0] = x80(one.0, one.1);
        m.cpu.fpr[1] = x80(one.0, one.1);
        m.run(&[0xF200, 0x0400 | opmode]);
        assert_eq!(m.vector(), Some(11), "opmode {opmode:#x}");
        let (_, pc, fv) = m.frame();
        assert_eq!(
            pc, CODE,
            "opmode {opmode:#x}: the frame restarts the instruction"
        );
        assert_eq!(fv, 0x002C, "opmode {opmode:#x}: format $0, vector 11");
        assert_eq!(bits(m.cpu.fpr[0]), one, "opmode {opmode:#x}: FP0 unchanged");

        // FSADD.L #1,FP0 etc.: the immediate form is F-line too.
        let mut m = Machine::new(CpuType::M68030);
        m.run(&[0xF23C, 0x4000 | opmode, 0x0000, 0x0001]);
        assert_eq!(m.vector(), Some(11), "opmode {opmode:#x} #imm");
    }
    // The 68040 and 68060 execute them.
    for cpu in [CpuType::M68040, CpuType::M68060] {
        let m = reg_op(cpu, 0x62, one, one);
        assert_eq!(m.vector(), None, "{cpu:?}");
        assert_eq!(
            bits(m.cpu.fpr[0]),
            (0x4000, 0x8000_0000_0000_0000),
            "{cpu:?}"
        );
    }
}

#[test]
fn frestore_of_an_invalid_frame_is_a_format_error() {
    for cpu in ALL_FPUS {
        for (name, opcode) in [("(A0)", 0xF350u16), ("(A0)+", 0xF358)] {
            let mut m = Machine::new(cpu);
            m.cpu.fpcr = 0x0010;
            for i in 0..4 {
                m.bus
                    .write_long(DATA + 4 * i, if i == 0 { 0x5A5A_5A5A } else { 0 });
            }
            m.cpu.dar[8] = DATA;
            m.run(&[opcode]);
            assert_eq!(m.vector(), Some(14), "{cpu:?} FRESTORE {name}");
            let (_, pc, fv) = m.frame();
            assert_eq!(pc, CODE, "{cpu:?} {name}: restarts FRESTORE");
            assert_eq!(fv, 14 * 4, "{cpu:?} {name}: format $0");
            assert_eq!(m.cpu.dar[8], DATA, "{cpu:?} {name}: A0 not updated");
            assert_eq!(m.cpu.fpcr, 0x0010, "{cpu:?} {name}: FPU state kept");
        }
    }
}

#[test]
fn fsave_idle_frames_round_trip_through_frestore() {
    // (cpu, IDLE header, frame bytes)
    for (cpu, header, size) in [
        (CpuType::M68030, 0x1F18_0000u32, 0x1Cu32),
        (CpuType::M68040, 0x4100_0000, 4),
        (CpuType::M68060, 0x0000_6000, 12),
    ] {
        let mut m = Machine::new(cpu);
        m.cpu.dar[8] = DATA + 0x100;
        // FMOVE.L #1,FP0 (leave the NULL state), FSAVE -(A0),
        // FRESTORE (A0)+.
        m.run(&[0xF23C, 0x4000, 0, 1, 0xF320, 0xF358]);
        assert_eq!(m.vector(), None, "{cpu:?}");
        assert_eq!(m.bus.read_long(DATA + 0x100 - size), header, "{cpu:?}");
        assert_eq!(m.cpu.dar[8], DATA + 0x100, "{cpu:?}: (A0)+ pops the frame");
    }
}

/// Run `code` (an FPU operation, then FNOP) with FP1 = `src`, FP0 =
/// `dst`, FPSR = `fpsr` and FPCR = `fpcr`.
fn exc_run(
    cpu: CpuType,
    code: &[u16],
    src: (u16, u64),
    dst: (u16, u64),
    fpcr: u32,
    fpsr: u32,
) -> Machine {
    let mut m = Machine::new(cpu);
    m.cpu.fpr[1] = x80(src.0, src.1);
    m.cpu.fpr[0] = x80(dst.0, dst.1);
    m.cpu.fpsr = fpsr;
    m.cpu.fpcr = fpcr;
    m.cpu.fpiar = 0;
    let mut prog = code.to_vec();
    prog.extend([0xF280, 0x0000]); // FNOP
    m.run(&prog);
    m
}

#[test]
fn enabled_arithmetic_exceptions_trap_through_their_vectors() {
    let one = (0x3FFF, 0x8000_0000_0000_0000);
    let two = (0x4000, 0x8000_0000_0000_0000);
    let three = (0x4000, 0xC000_0000_0000_0000);
    let max = (0x7FFE, 0xFFFF_FFFF_FFFF_FFFF);
    let tiny = (0x0001, 0x8000_0000_0000_0000);
    let minus_one = (0xBFFF, 0x8000_0000_0000_0000);
    // (name, opmode, src, dst, FPCR enable = FPSR exception bit, vector)
    let cases = [
        ("OVFL", 0x23, two, max, 0x1000, 53),        // FMUL max * 2
        ("UNFL", 0x23, tiny, tiny, 0x0800, 51),      // FMUL tiny * tiny
        ("DZ", 0x20, (0, 0), one, 0x0400, 50),       // FDIV 1 / 0
        ("OPERR", 0x04, minus_one, one, 0x2000, 52), // FSQRT -1
        ("INEX2", 0x20, three, one, 0x0200, 49),     // FDIV 1 / 3
        ("SNAN", 0x22, SNAN_X, one, 0x4000, 54),     // FADD SNaN + 1
    ];
    let cpu = CpuType::M68030;
    for (name, opmode, src, dst, enable, vector) in cases {
        let mut m = exc_run(cpu, &[0xF200, 0x0400 | opmode], src, dst, enable, 0);
        assert_eq!(m.vector(), Some(vector), "{name}");
        let (_, pc, fv) = m.frame();
        assert_eq!(pc, CODE + 4, "{name}: PC of the FNOP reporting it");
        assert_eq!(fv, (vector * 4) as u16, "{name}: format $0");
        assert_ne!(m.cpu.fpsr & enable, 0, "{name}: FPSR bit");
        assert_eq!(m.cpu.fpiar, CODE, "{name}: FPIAR");

        // Disabled, the same operation completes.
        let m = exc_run(cpu, &[0xF200, 0x0400 | opmode], src, dst, 0, 0);
        assert_eq!(m.vector(), None, "{name} disabled");
        assert_ne!(m.cpu.fpsr & enable, 0, "{name} disabled: FPSR bit");
    }
    // Several enabled: the highest priority wins (OVFL over INEX2).
    let m = exc_run(cpu, &[0xF200, 0x0423], two, max, 0x1200, 0);
    assert_eq!(m.vector(), Some(53), "OVFL+INEX2");
    // A raised exception that is not enabled does not trap.
    let m = exc_run(cpu, &[0xF200, 0x0423], two, max, 0x0400, 0);
    assert_eq!(m.vector(), None, "only DZ enabled");
}

#[test]
fn overflow_takes_the_inexact_exception_when_only_inex2_is_enabled() {
    // An overflow with OVFL disabled and INEX2 enabled takes the inexact
    // exception, whether or not INEX2 is set (MC68881/MC68882UM 6.1.7
    // and 6.1.10). FMUL max * 2.
    let two = (0x4000, 0x8000_0000_0000_0000);
    let max = (0x7FFE, 0xFFFF_FFFF_FFFF_FFFF);
    let m = exc_run(CpuType::M68030, &[0xF200, 0x0423], two, max, 0x0200, 0);
    assert_eq!(m.vector(), Some(49));
    assert_ne!(m.cpu.fpsr & 0x1000, 0, "OVFL is the exception recorded");
    // INEX1 enabled alone does not take it.
    let m = exc_run(CpuType::M68030, &[0xF200, 0x0423], two, max, 0x0100, 0);
    assert_eq!(m.vector(), None);
}

/// A 68060 with FP1 = `src`, FP0 = `dst` and the given FPCR. `package`
/// says whether the M68060SP's work is done by the CPU model
/// (`emulate_unimplemented_060`) or left to the guest.
fn m060(package: bool, src: (u16, u64), dst: (u16, u64), fpcr: u32) -> Machine {
    let mut m = Machine::new(CpuType::M68060);
    m.cpu.emulate_unimplemented_060 = package;
    m.cpu.fpr[1] = x80(src.0, src.1);
    m.cpu.fpr[0] = x80(dst.0, dst.1);
    m.cpu.fpsr = 0;
    m.cpu.fpcr = fpcr;
    m.cpu.dar[8] = DATA + 0x100;
    m
}

/// The three longs FSAVE -(A0) wrote below DATA + $100.
fn frame060(m: &mut Machine) -> [u32; 3] {
    let at = DATA + 0x100 - 12;
    [
        m.bus.read_long(at),
        m.bus.read_long(at + 4),
        m.bus.read_long(at + 8),
    ]
}

const X_ONE: (u16, u64) = (0x3FFF, 0x8000_0000_0000_0000);
const X_TWO: (u16, u64) = (0x4000, 0x8000_0000_0000_0000);
const X_THREE: (u16, u64) = (0x4000, 0xC000_0000_0000_0000);
const X_MAX: (u16, u64) = (0x7FFE, 0xFFFF_FFFF_FFFF_FFFF);
const X_TINY: (u16, u64) = (0x0001, 0x8000_0000_0000_0000);
const FSAVE_PREDEC_A0: u16 = 0xF320;
const FRESTORE_POSTINC_A0: u16 = 0xF358;
const FNOP: [u16; 2] = [0xF280, 0x0000];

#[test]
fn the_68060_takes_overflow_and_underflow_whether_or_not_they_are_enabled() {
    // Nonmaskable on the part: the destination register is not written
    // and the EXCP frame holds the source operand, from which the
    // M68060SP redoes the instruction (M68060UM 6.6.4, 6.6.5, C.3.2.3.1).
    for (src, dst, vector, status) in [(X_TWO, X_MAX, 53, 0xE005), (X_TINY, X_TINY, 51, 0xE003)] {
        for fpcr in [0, 0x1800] {
            // FMUL FP1,FP0 ; MOVEQ #7,D0 ; FNOP
            let mut m = m060(false, src, dst, fpcr);
            m.run(&[0xF200, 0x0423, 0x7007, FNOP[0], FNOP[1]]);
            assert_eq!(m.vector(), Some(vector), "FPCR {fpcr:#x}");
            assert_eq!(m.cpu.dar[0], 7, "held for the next FP instruction");
            let (_, pc, fv) = m.frame();
            assert_eq!(pc, CODE + 6, "PC restarts the FNOP");
            assert_eq!(fv, (vector * 4) as u16, "format $0");
            assert_eq!(m.cpu.fpiar, CODE);
            assert_eq!(bits(m.cpu.fpr[0]), dst, "vector {vector}: FP0 kept");

            // FMUL FP1,FP0 ; FSAVE -(A0) ; FNOP: FSAVE collects it.
            let mut m = m060(false, src, dst, fpcr);
            m.run(&[0xF200, 0x0423, FSAVE_PREDEC_A0, FNOP[0], FNOP[1]]);
            assert_eq!(m.vector(), None, "collected by FSAVE");
            let frame = frame060(&mut m);
            assert_eq!(frame[0], (u32::from(src.0) << 16) | status);
            assert_eq!(frame[1], (src.1 >> 32) as u32, "the source operand");
            assert_eq!(frame[2], src.1 as u32);
        }

        // With the package's work done by the model the instruction
        // completes with the 6888x result and nothing is taken.
        let mut m = m060(true, src, dst, 0);
        m.run(&[0xF200, 0x0423, FSAVE_PREDEC_A0, FNOP[0], FNOP[1]]);
        assert_eq!(m.vector(), None);
        assert_ne!(bits(m.cpu.fpr[0]), dst, "vector {vector}: result stored");
        assert_eq!(frame060(&mut m), [0x0000_6000, 0, 0], "idle frame");
    }
}

#[test]
fn the_68060_writes_no_register_for_an_enabled_exception() {
    // SNAN, OPERR and DZ leave the registers alone on every FPU. On the
    // 68060 itself an enabled inexact result is not stored either: the
    // M68060SP stores it before the user's handler runs (C.3.2.3.3).
    let minus_one = (0xBFFF, 0x8000_0000_0000_0000);
    let cases = [
        ("SNAN", 0x22, SNAN_X, X_ONE, 0x4000, 54, 0xE006),
        ("OPERR", 0x04, minus_one, X_ONE, 0x2000, 52, 0xE004),
        ("DZ", 0x20, (0, 0), X_ONE, 0x0400, 50, 0xE002),
        ("INEX2", 0x20, X_THREE, X_ONE, 0x0200, 49, 0xE001),
    ];
    for (name, opmode, src, dst, enable, vector, status) in cases {
        for package in [false, true] {
            let mut m = m060(package, src, dst, enable);
            m.run(&[0xF200, 0x0400 | opmode, FNOP[0], FNOP[1]]);
            assert_eq!(m.vector(), Some(vector), "{name} {package}");
            let stored = bits(m.cpu.fpr[0]) != dst;
            assert_eq!(stored, package && name == "INEX2", "{name} {package}");
            assert_eq!(bits(m.cpu.fpr[1]), src, "{name}: FP1 kept");

            // The frame holds the source operand either way.
            let mut m = m060(package, src, dst, enable);
            m.run(&[0xF200, 0x0400 | opmode, FSAVE_PREDEC_A0]);
            let frame = frame060(&mut m);
            assert_eq!(frame[0], (u32::from(src.0) << 16) | status, "{name}");
            assert_eq!(frame[1], (src.1 >> 32) as u32, "{name}");
        }
        // Disabled, the operation completes on the part itself.
        let mut m = m060(false, src, dst, 0);
        m.run(&[0xF200, 0x0400 | opmode, FNOP[0], FNOP[1]]);
        assert_eq!(m.vector(), None, "{name} disabled");
        assert_ne!(bits(m.cpu.fpr[0]), dst, "{name} disabled: stored");
    }
}

#[test]
fn the_package_hands_the_users_handler_the_exception_operand() {
    // With the M68060SP's work done by the model: the result is stored,
    // only an enabled exception is taken, and the EXCP frame carries the
    // intermediate result rounded to extended precision with its
    // exponent moved by $6000 into range (M68060UM 6.7).
    // max * 2 = $7FFF, all ones: $7FFF - $6000.
    let mut m = m060(true, X_TWO, X_MAX, 0x1000);
    m.run(&[0xF200, 0x0423, FSAVE_PREDEC_A0, FNOP[0], FNOP[1]]);
    assert_eq!(m.vector(), None, "collected by FSAVE");
    assert_eq!(frame060(&mut m), [0x1FFF_E005, 0xFFFF_FFFF, 0xFFFF_FFFF]);
    assert_eq!(bits(m.cpu.fpr[0]), (0x7FFF, 0), "infinity stored");

    // tiny * tiny has the exponent 2 - $3FFF: plus $6000 is $2003.
    let mut m = m060(true, X_TINY, X_TINY, 0x0800);
    m.run(&[0xF200, 0x0423, FSAVE_PREDEC_A0]);
    assert_eq!(frame060(&mut m), [0x2003_E003, 0x8000_0000, 0]);

    // Rounded to extended whatever the rounding precision: at single
    // precision this product still shows its 64-bit mantissa.
    let mut m = m060(true, X_THREE, X_MAX, 0x1040);
    m.run(&[0xF200, 0x0423, FSAVE_PREDEC_A0]);
    assert_eq!(frame060(&mut m), [0x2000_E005, 0xBFFF_FFFF, 0xFFFF_FFFF]);

    // A disabled overflow with INEX2 enabled goes to the inexact handler
    // with the overflow's operand (M68060UM 6.6.7, 6.7).
    let mut m = m060(true, X_TWO, X_MAX, 0x0200);
    m.run(&[0xF200, 0x0423, FNOP[0], FNOP[1]]);
    assert_eq!(m.vector(), Some(49));
    let mut m = m060(true, X_TWO, X_MAX, 0x0200);
    m.run(&[0xF200, 0x0423, FSAVE_PREDEC_A0]);
    assert_eq!(frame060(&mut m), [0x1FFF_E001, 0xFFFF_FFFF, 0xFFFF_FFFF]);
}

#[test]
fn the_68060_frame_holds_a_single_or_double_source_as_the_part_widens_it() {
    // FADD.S (A1),FP0 with a single signaling NaN, SNAN enabled. The part
    // rebiases the exponent field as it is ($FF + $3F80) under an integer
    // bit that is always set; the M68060SP corrects that to a NaN, the
    // integer bit clear, before the user's handler sees it (M68060UM
    // C.3.2.3.2).
    for (package, exp, hi) in [(false, 0x407F, 0xA000_0000u32), (true, 0x7FFF, 0x2000_0000)] {
        let mut m = m060(package, X_ONE, X_ONE, 0x4000);
        m.cpu.dar[9] = DATA;
        m.bus.write_long(DATA, 0x7FA0_0000);
        m.run(&[0xF211, 0x4422, FSAVE_PREDEC_A0]);
        let frame = frame060(&mut m);
        assert_eq!(frame[0], (exp << 16) | 0xE006, "package {package}");
        assert_eq!(frame[1], hi, "still signaling");
        assert_eq!(bits(m.cpu.fpr[0]), X_ONE, "FP0 kept");
    }
    // FDIV.D (A1),FP0 by a double zero, DZ enabled: $000 + $3C00.
    let mut m = m060(false, X_ONE, X_ONE, 0x0400);
    m.cpu.dar[9] = DATA;
    m.run(&[0xF211, 0x5420, FSAVE_PREDEC_A0]);
    assert_eq!(frame060(&mut m), [0x3C00_E002, 0x8000_0000, 0]);
}

#[test]
fn a_restored_68060_excp_frame_is_taken_by_the_next_fpu_instruction() {
    // FRESTORE of an EXCP frame puts the FPU in the exception state: any
    // floating-point instruction but FSAVE and FRESTORE takes the
    // exception in bits 2-0, FMOVEM and a control-register move included
    // (M68060UM 6.7 and appendix D). This is how the M68060SP delivers an
    // exception to the user's handler.
    let frame = [0x1FFF_E005u32, 0x1234_5678, 0x9ABC_DEF0];
    let setup = |frame: [u32; 3]| {
        let mut m = m060(false, X_ONE, X_ONE, 0);
        m.cpu.dar[8] = DATA;
        for (i, long) in frame.into_iter().enumerate() {
            m.bus.write_long(DATA + 4 * i as u32, long);
        }
        m
    };
    for next in [
        [FNOP[0], FNOP[1]],
        [0xF200, 0x0400], // FMOVE FP1,FP0
        [0xF201, 0xA800], // FMOVE.L FPSR,D1
        [0xF211, 0xF080], // FMOVEM.X FP0,(A1)
    ] {
        let mut m = setup(frame);
        m.cpu.dar[9] = DATA + 0x200;
        m.run(&[FRESTORE_POSTINC_A0, next[0], next[1]]);
        assert_eq!(m.vector(), Some(53), "{next:04X?}");
        assert_eq!(m.frame().1, CODE + 2, "{next:04X?}: PC restarts it");
    }

    // FSAVE gets the frame back, operand included, and clears the state.
    let mut m = setup(frame);
    m.run(&[FRESTORE_POSTINC_A0, 0xF320, FNOP[0], FNOP[1]]);
    assert_eq!(m.vector(), None);
    assert_eq!(m.cpu.dar[8], DATA, "FRESTORE (A0)+ then FSAVE -(A0)");
    for (i, long) in frame.into_iter().enumerate() {
        assert_eq!(m.bus.read_long(DATA + 4 * i as u32), long);
    }

    // An IDLE or NULL frame after it leaves nothing pending.
    for clear in [0x0000_6000u32, 0] {
        let mut m = setup(frame);
        m.bus.write_long(DATA + 12, clear);
        m.run(&[FRESTORE_POSTINC_A0, FRESTORE_POSTINC_A0, FNOP[0], FNOP[1]]);
        assert_eq!(m.vector(), None, "{clear:#x}");
    }

    // An unsupported-data-type frame goes back through vector 55.
    let mut m = setup([0x0000_E007, 0, 0]);
    m.run(&[FRESTORE_POSTINC_A0, FNOP[0], FNOP[1]]);
    assert_eq!(m.vector(), Some(55));

    // Restoring an underflow EXCP frame still takes vector 51 even when FPCR
    // no longer enables UNFL (verified on real 68060 rev 1 and rev 6 with
    // rawframe 3.3, FPCR = $0200).
    let mut m = setup([0x0001_E003, 0xFFFF_FFFF, 0xFFFF_FFFF]);
    m.cpu.fpcr = 0x0200;
    m.run(&[FRESTORE_POSTINC_A0, FNOP[0], FNOP[1]]);
    assert_eq!(m.vector(), Some(51));
}

#[test]
fn the_68060_takes_underflow_at_selected_precision_with_only_inex2_enabled() {
    // Verified on four real 68060 machines (rev 1 and rev 6) with rawframe 3.3:
    // with FPCR = $0240 (single rounding precision, only INEX2 enabled), an
    // underflow of single precision in FMUL.X or FMOVE.X takes vector 51 with
    // EXCP status $E003 rather than vector 49 ($E001).
    let one_third = (0x3FFD, 0xAAAA_AAAA_AAAA_AAAB);
    let min_single = (0x3F81, 0x8000_0000_0000_0000);
    let tiny_extended = (0x0001, 0xFFFF_FFFF_FFFF_FFFF);

    for (name, opmode, src, dst) in [
        ("FMUL.X", 0x23u16, one_third, min_single),
        ("FMOVE.X", 0x00u16, tiny_extended, X_ONE),
    ] {
        let mut m = m060(false, src, dst, 0x0240);
        m.run(&[0xF200, 0x0400 | opmode, FNOP[0], FNOP[1]]);
        assert_eq!(m.vector(), Some(51), "{name} must take vector 51 (UNFL)");
        assert_eq!(bits(m.cpu.fpr[0]), dst, "{name}: FP0 kept on hardware trap");

        let mut m = m060(false, src, dst, 0x0240);
        m.run(&[0xF200, 0x0400 | opmode, FSAVE_PREDEC_A0]);
        assert_eq!(
            frame060(&mut m),
            [
                (u32::from(src.0) << 16) | 0xE003,
                (src.1 >> 32) as u32,
                src.1 as u32,
            ],
            "{name} EXCP frame must carry status $E003 and source operand"
        );
    }

    // With package work done in the model, single/double exponent limits apply
    // on 68060 just as on 68040, while FSGLMUL/FSGLDIV keep extended range.
    let power = |exp: i32| ((0x3FFF + exp) as u16, 1u64 << 63);
    for (op, fpcr, limit, width) in [
        (0x63u16, 0x80u32, 128i32, 24u32),
        (0x23, 0x40, 128, 24),
        (0x67, 0x40, 1024, 53),
        (0x23, 0x80, 1024, 53),
    ] {
        let run = |mode: u32, a: i32, b: i32| {
            let mut m = m060(true, power(a), power(b), fpcr | mode);
            m.run(&[0xF200, 0x0400 | op]);
            m
        };
        let overflow = run(0, limit - 1, 1);
        assert!(overflow.cpu.fpr[0].is_inf());
        assert_ne!(overflow.cpu.fpsr & EXC_OVFL, 0);
        let tiny = 2 - limit - (width as i32 - 1);
        let exact = run(0, tiny + 1, -1);
        assert_eq!(bits(exact.cpu.fpr[0]), power(tiny));
        assert_eq!(exact.cpu.fpsr & (EXC_UNFL | EXC_INEX2), EXC_UNFL);
        let half = run(0, tiny, -1);
        assert!(half.cpu.fpr[0].is_zero());
        assert_eq!(half.cpu.fpsr & (EXC_UNFL | EXC_INEX2), EXC_UNFL | EXC_INEX2);
    }
    for (op, b) in [(0x27u16, 1i32), (0x24, -1)] {
        let mut m = m060(true, power(b), power(127), 0x40);
        m.run(&[0xF200, 0x0400 | op]);
        assert_eq!(bits(m.cpu.fpr[0]), power(128));
    }
}

#[test]
fn a_taken_68060_exception_leaves_its_frame_for_the_handler() {
    // The handler returns without FSAVE: the exception is not taken
    // again. One that does FSAVE gets the EXCP frame; an arithmetic
    // instruction that goes ahead drops the stale state.
    let handler = |m: &mut Machine, words: &[u16]| {
        for (i, w) in words.iter().enumerate() {
            m.bus.write_word(HANDLERS + 50 * 8 + 2 * i as u32, *w);
        }
    };
    // FDIV FP1,FP0 (1 / 0, DZ enabled) ; FNOP ; FNOP, handler ADDQ.L
    // #1,D6 ; RTE.
    let mut m = m060(false, (0, 0), X_ONE, 0x0400);
    handler(&mut m, &[0x5286, 0x4E73]);
    m.cpu.dar[6] = 0;
    m.run(&[0xF200, 0x0420, FNOP[0], FNOP[1], FNOP[0], FNOP[1]]);
    assert_eq!(m.cpu.dar[6], 1, "taken once");
    assert_eq!(m.vector(), None, "ran to the final STOP");

    // Handler FSAVE -(A0) ; RTE: the frame is there after the exception.
    let mut m = m060(false, (0, 0), X_ONE, 0x0400);
    handler(&mut m, &[FSAVE_PREDEC_A0, 0x4E73]);
    m.run(&[0xF200, 0x0420, FNOP[0], FNOP[1]]);
    assert_eq!(frame060(&mut m), [0x0000_E002, 0, 0]);

    // FDIV ; FNOP (taken, handler returns) ; FMOVE FP1,FP2 ; FSAVE.
    let mut m = m060(false, (0, 0), X_ONE, 0x0400);
    handler(&mut m, &[0x4E73]);
    m.run(&[
        0xF200,
        0x0420,
        FNOP[0],
        FNOP[1],
        0xF200,
        0x0500,
        FSAVE_PREDEC_A0,
    ]);
    assert_eq!(frame060(&mut m), [0x0000_6000, 0, 0], "idle again");
}

#[test]
fn an_unimplemented_ea_on_a_68060_leaves_the_excp_frame() {
    // FDIV FP1,FP0 (1 / 0, DZ enabled) ; FNOP (taken, the handler
    // returns) ; FMOVE.X #2.0,FP0. The immediate takes vector 60 without
    // executing, so the state the earlier exception left is still there
    // for a handler that saves it.
    let mut m = m060(false, (0, 0), X_ONE, 0x0400);
    m.bus.write_word(HANDLERS + 50 * 8, 0x4E73); // RTE
    for (i, w) in [FSAVE_PREDEC_A0, 0x7E3C, 0x4E72, 0x2700]
        .into_iter()
        .enumerate()
    {
        m.bus.write_word(HANDLERS + 60 * 8 + 2 * i as u32, w);
    }
    m.run(&[
        0xF200, 0x0420, FNOP[0], FNOP[1], 0xF23C, 0x4800, 0x4000, 0, 0x8000, 0, 0, 0,
    ]);
    assert_eq!(m.vector(), Some(60));
    assert_eq!(frame060(&mut m), [0x0000_E002, 0, 0]);
}

const X_DENORMAL: (u16, u64) = (0x0000, 0x4000_0000_0000_0000);
const X_UNNORMAL: (u16, u64) = (0x4000, 0x4000_0000_0000_0000);

/// A 68060 whose vector 55 handler is `FSAVE -(A0) ; MOVEQ #55,D7 ; STOP`,
/// with A1 at DATA + $40 for a memory operand.
fn m060_unsupp(package: bool, src: (u16, u64), dst: (u16, u64)) -> Machine {
    let mut m = m060(package, src, dst, 0);
    for (i, w) in [FSAVE_PREDEC_A0, 0x7E37, 0x4E72, 0x2700]
        .into_iter()
        .enumerate()
    {
        m.bus.write_word(HANDLERS + 55 * 8 + 2 * i as u32, w);
    }
    m.cpu.dar[9] = DATA + 0x40;
    m
}

#[test]
fn a_denormalized_or_unnormalized_operand_is_left_to_the_68060_package() {
    // M68060UM 6.5.2: an unsupported data type. The instruction is not
    // executed; vector 55 is taken with the next instruction's address in
    // a format $0 frame, and the EXCP frame holds the source operand.
    for (name, code, src, dst, operand) in [
        // FADD FP1,FP0 with either operand denormalized or unnormalized.
        ("source", 0x0422, X_DENORMAL, X_ONE, X_DENORMAL),
        ("destination", 0x0422, X_ONE, X_DENORMAL, X_ONE),
        ("unnormalized", 0x0422, X_UNNORMAL, X_ONE, X_UNNORMAL),
        // FCMP reads its destination too; FTST and FMOVE have a source.
        ("FCMP", 0x0438, X_ONE, X_UNNORMAL, X_ONE),
        ("FTST", 0x043A, X_DENORMAL, X_ONE, X_DENORMAL),
        ("FMOVE", 0x0400, X_DENORMAL, X_ONE, X_DENORMAL),
    ] {
        let mut m = m060_unsupp(false, src, dst);
        m.cpu.fpsr = 0x0400_0000;
        m.run(&[0xF200, code, 0x7007]);
        assert_eq!(m.vector(), Some(55), "{name}");
        let (_, pc, fv) = m.frame();
        assert_eq!(pc, CODE + 4, "{name}: the next instruction");
        assert_eq!(fv, 55 * 4, "{name}: format $0");
        assert_eq!(m.cpu.dar[0], 0, "{name}: taken at once");
        assert_eq!(m.cpu.fpiar, CODE, "{name}");
        assert_eq!(bits(m.cpu.fpr[0]), dst, "{name}: not executed");
        assert_eq!(m.cpu.fpsr, 0x0400_0000, "{name}: FPSR untouched");
        assert_eq!(
            frame060(&mut m),
            [
                (u32::from(operand.0) << 16) | 0xE007,
                (operand.1 >> 32) as u32,
                operand.1 as u32
            ],
            "{name}"
        );
    }

    // Not unsupported: a monadic instruction does not read its
    // destination, a zero mantissa is a zero whatever the exponent, and a
    // zero exponent with the integer bit set is a normalized number.
    for (name, code, src, dst) in [
        ("FMOVE over a denormal", 0x0400, X_ONE, X_DENORMAL),
        ("FABS over an unnormal", 0x0418, X_ONE, X_UNNORMAL),
        ("unnormal zero", 0x0422, (0x4000, 0), X_ONE),
        ("smallest normal", 0x0422, (0, 1 << 63), X_ONE),
    ] {
        let mut m = m060_unsupp(false, src, dst);
        m.run(&[0xF200, code]);
        assert_eq!(m.vector(), None, "{name}");
        assert_eq!(bits(m.cpu.fpr[0]), X_ONE, "{name}");
    }

    // With the package's work done in the crate it is ordinary arithmetic.
    let mut m = m060_unsupp(true, X_DENORMAL, X_ONE);
    m.run(&[0xF200, 0x0422]);
    assert_eq!(m.vector(), None);
    assert_eq!(bits(m.cpu.fpr[0]), X_ONE);
    assert_eq!(m.cpu.fpsr & 0xFFFF, EXC_INEX2 | AEXC_INEX);
}

#[test]
fn a_68060_memory_operand_of_an_unsupported_type_is_fetched_first() {
    // The operand is read in full, (An)+ included, and is in the EXCP
    // frame as the 68060 widens it: a single or double denormal has its
    // fraction under a set integer bit and the exponent $3F80 or $3C00.
    for (name, opcode, w2, mem, size, frame) in [
        (
            "single",
            0xF219,
            0x4422,
            [0x0000_0400, 0, 0],
            4,
            [0x3F80_E007, 0x8004_0000, 0],
        ),
        (
            "double",
            0xF219,
            0x5422,
            [0x8000_0000, 0x0000_0800, 0],
            8,
            [0xBC00_E007, 0x8000_0000, 0x0040_0000],
        ),
        (
            "extended denormal",
            0xF219,
            0x4822,
            [0x0000_0000, 0x0000_0001, 0x8000_0000],
            12,
            [0x0000_E007, 0x0000_0001, 0x8000_0000],
        ),
        (
            "extended unnormal",
            0xF219,
            0x4822,
            [0xC002_0000, 0x7000_0000, 0],
            12,
            [0xC002_E007, 0x7000_0000, 0],
        ),
    ] {
        let mut m = m060_unsupp(false, X_ONE, X_ONE);
        for (i, long) in mem.into_iter().enumerate() {
            m.bus.write_long(DATA + 0x40 + 4 * i as u32, long);
        }
        m.run(&[opcode, w2]);
        assert_eq!(m.vector(), Some(55), "{name}");
        let (_, pc, fv) = m.frame();
        assert_eq!((pc, fv), (CODE + 4, 55 * 4), "{name}");
        assert_eq!(m.cpu.dar[9], DATA + 0x40 + size, "{name}: (A1)+");
        assert_eq!(bits(m.cpu.fpr[0]), X_ONE, "{name}");
        assert_eq!(frame060(&mut m), frame, "{name}");
    }

    // A normalized single added to a denormalized register: the frame
    // still holds the source.
    let mut m = m060_unsupp(false, X_ONE, X_DENORMAL);
    m.bus.write_long(DATA + 0x40, 0x4040_0000);
    m.run(&[0xF211, 0x4422]);
    assert_eq!(m.vector(), Some(55));
    assert_eq!(frame060(&mut m), [0x4000_E007, 0xC000_0000, 0]);

    // An integer cannot be of an unsupported type.
    let mut m = m060_unsupp(false, X_ONE, X_ONE);
    m.bus.write_long(DATA + 0x40, 1);
    m.run(&[0xF211, 0x4022]);
    assert_eq!(m.vector(), None);
    assert_eq!(bits(m.cpu.fpr[0]), X_TWO);
}

#[test]
fn a_68060_move_out_of_an_unsupported_type_takes_the_format_3_frame() {
    // FMOVE FP0,<ea> of a denormalized or unnormalized register: a
    // post-instruction exception whose frame has the destination's
    // address (M68060UM 6.5.2). Nothing is stored. An extended (An)+ or
    // -(An) destination leaves An to the M68060SP and, predecremented,
    // has the address eight above the destination's in the frame.
    const A1: u32 = DATA + 0x40;
    for (name, opcode, w2, a1_after, ea) in [
        ("X (A1)", 0xF211, 0x6800, A1, A1),
        ("X (A1)+", 0xF219, 0x6800, A1, A1),
        ("X -(A1)", 0xF221, 0x6800, A1, A1 - 4),
        ("S (A1)+", 0xF219, 0x6400, A1 + 4, A1),
        ("D -(A1)", 0xF221, 0x7400, A1 - 8, A1 - 8),
        ("L (A1)+", 0xF219, 0x6000, A1 + 4, A1),
        ("W -(A1)", 0xF221, 0x7000, A1 - 2, A1 - 2),
        ("B (A1)", 0xF211, 0x7800, A1, A1),
        ("L D0", 0xF200, 0x6000, A1, 0),
    ] {
        for value in [X_DENORMAL, X_UNNORMAL] {
            let mut m = m060_unsupp(false, X_ONE, value);
            for at in (A1 - 16..A1 + 16).step_by(4) {
                m.bus.write_long(at, 0xAAAA_AAAA);
            }
            m.cpu.dar[0] = 0x5555_5555;
            m.run(&[opcode, w2]);
            assert_eq!(m.vector(), Some(55), "{name}");
            let (_, pc, fv) = m.frame();
            assert_eq!(pc, CODE + 4, "{name}: the next instruction");
            assert_eq!(fv, 0x3000 | (55 * 4), "{name}: format $3");
            let sp = m.cpu.dar[15];
            assert_eq!(m.bus.read_long(sp + 8), ea, "{name}: effective address");
            assert_eq!(m.cpu.dar[9], a1_after, "{name}: A1");
            assert_eq!(m.cpu.fpiar, CODE, "{name}");
            assert_eq!(m.cpu.dar[0], 0x5555_5555, "{name}: D0");
            for at in (A1 - 16..A1 + 16).step_by(4) {
                assert_eq!(m.bus.read_long(at), 0xAAAA_AAAA, "{name}: nothing stored");
            }
            assert_eq!(
                frame060(&mut m),
                [
                    (u32::from(value.0) << 16) | 0xE007,
                    (value.1 >> 32) as u32,
                    value.1 as u32
                ],
                "{name}"
            );
        }
    }

    // A normalized register is moved by the 68060 itself, and with the
    // package's work done in the crate so is a denormalized one.
    let mut m = m060_unsupp(false, X_ONE, X_ONE);
    m.run(&[0xF211, 0x6400]);
    assert_eq!(m.vector(), None);
    assert_eq!(m.bus.read_long(A1), 0x3F80_0000);
    let mut m = m060_unsupp(true, X_ONE, X_DENORMAL);
    m.run(&[0xF211, 0x6800]);
    assert_eq!(m.vector(), None);
    assert_eq!(m.bus.read_long(A1 + 4), 0x4000_0000);
}

#[test]
fn bsun_on_a_68060_leaves_an_excp_frame() {
    // FBGT with the NAN condition code set and BSUN enabled takes vector
    // 48; the handler's FSAVE finds the exception state (M68060UM 6.6.1).
    let mut m = m060(false, X_ONE, X_ONE, 0x8000);
    m.cpu.fpsr = 0x0100_0000;
    for (i, w) in [FSAVE_PREDEC_A0, 0x4E72, 0x2700].into_iter().enumerate() {
        m.bus.write_word(HANDLERS + 48 * 8 + 2 * i as u32, w);
    }
    m.run(&[0xF292, 0x0002]);
    assert_eq!(frame060(&mut m)[0] & 0xFFFF, 0xE000);
}

#[test]
fn the_68040_holds_enabled_arithmetic_exceptions_for_the_next_fpu_instruction() {
    // As on the 6888x: integer instructions in between run, the next
    // floating-point instruction takes the exception with a format $0
    // frame that restarts it, and an operand exception leaves the
    // destination register alone (M68040UM 9.7).
    let one = (0x3FFF, 0x8000_0000_0000_0000);
    let two = (0x4000, 0x8000_0000_0000_0000);
    let max = (0x7FFE, 0xFFFF_FFFF_FFFF_FFFF);
    let cpu = CpuType::M68040;
    let mut m = exc_run(cpu, &[0xF200, 0x0422, 0x7007], SNAN_X, one, 0x4000, 0);
    assert_eq!(m.vector(), Some(54));
    assert_eq!(m.cpu.dar[0], 7, "MOVEQ between FADD and FNOP ran");
    assert_eq!(bits(m.cpu.fpr[0]), one, "FP0 kept");
    let (_, pc, fv) = m.frame();
    assert_eq!(pc, CODE + 6, "PC restarts the FNOP");
    assert_eq!(fv, 54 * 4, "format $0");
    assert_eq!(m.cpu.fpiar, CODE);

    // The maintainer-style probe: an enabled overflow, then FSAVE in the
    // handler's place, gets the busy frame and not the idle one.
    let mut m = Machine::new(cpu);
    m.cpu.fpr[1] = x80(two.0, two.1);
    m.cpu.fpr[0] = x80(max.0, max.1);
    m.cpu.fpcr = 0x1000;
    m.cpu.dar[8] = DATA + 0x100;
    m.run(&[0xF200, 0x0423, 0xF320]); // FMUL FP1,FP0 ; FSAVE -(A0)
    assert_eq!(m.vector(), None, "FSAVE does not report it");
    assert_eq!(m.bus.read_long(DATA + 0x100 - 0x64), 0x4160_0000);
}

#[test]
fn enabled_bsun_traps_before_the_conditional_executes() {
    for cpu in ALL_FPUS {
        // FBGT.W *+2 (predicate GT, IEEE-nonaware) with NAN set.
        let mut m = exc_run(cpu, &[0xF292, 0x0002], (0, 0), (0, 0), 0x8000, CC_NAN);
        assert_eq!(m.vector(), Some(48), "{cpu:?}");
        let (_, pc, fv) = m.frame();
        assert_eq!(pc, CODE, "{cpu:?}: the stacked PC restarts FBcc");
        assert_eq!(fv, 48 * 4, "{cpu:?}: format $0");
        assert_eq!(m.cpu.fpsr, CC_NAN | EXC_BSUN | AEXC_IOP, "{cpu:?}");
        // The IEEE-aware OGT does not signal.
        let m = exc_run(cpu, &[0xF282, 0x0002], (0, 0), (0, 0), 0x8000, CC_NAN);
        assert_eq!(m.vector(), None, "{cpu:?} OGT");
    }
    // FScc and FTRAPcc take it too on the 6888x and 68040.
    for cpu in [CpuType::M68030, CpuType::M68040] {
        let m = exc_run(cpu, &[0xF240, 0x0012], (0, 0), (0, 0), 0x8000, CC_NAN);
        assert_eq!(m.vector(), Some(48), "{cpu:?} FSGT");
        assert_eq!(m.cpu.dar[0] & 0xFF, 0, "{cpu:?}: FScc did not write");
        let m = exc_run(cpu, &[0xF27C, 0x0012], (0, 0), (0, 0), 0x8000, CC_NAN);
        assert_eq!(m.vector(), Some(48), "{cpu:?} FTRAPGT");
    }
}

#[test]
fn enabled_inex1_traps_on_a_6888x_packed_source() {
    // FMOVE.P (A0),FP0 of 1E-1 with INEX1 enabled.
    let mut m = Machine::new(CpuType::M68030);
    m.bus.write_long(DATA, 0x4001_0001);
    m.cpu.dar[8] = DATA;
    m.cpu.fpcr = 0x0100;
    m.run(&[0xF210, 0x4C00, 0xF280, 0x0000]);
    assert_eq!(m.vector(), Some(49));
    assert_ne!(m.cpu.fpsr & EXC_INEX1, 0);
    assert_eq!(m.cpu.fpiar, CODE);
}

#[test]
fn enabled_6888x_move_out_exception_stacks_the_mid_instruction_frame() {
    // FMOVE.L FP0,D0 of +inf with OPERR enabled.
    let mut m = exc_run(
        CpuType::M68030,
        &[0xF200, 0x6000],
        (0, 0),
        (0x7FFF, 0),
        0x2000,
        0,
    );
    assert_eq!(m.vector(), Some(52));
    let (_, pc, fv) = m.frame();
    assert_eq!(fv, 0x9000 | (52 * 4), "format $9");
    assert_eq!(pc, CODE + 4, "ScanPC: the next instruction");
    let sp = m.cpu.dar[15];
    assert_eq!(m.bus.read_long(sp + 8), CODE, "instruction address at +$08");
    assert_ne!(m.cpu.fpsr & EXC_OPERR, 0);
    assert_eq!(m.cpu.fpiar, CODE);
}

#[test]
fn fmod_and_frem_signal_a_signaling_nan_source_under_a_quiet_nan_destination() {
    // The destination NaN is the result, but the signaling NaN in the
    // source still raises SNAN (MC68881/MC68882UM 4.6.4). FMOD and FREM
    // are 6888x hardware instructions.
    let qnan = (0x7FFF, 0xC000_0000_0000_0000);
    for opmode in [0x21, 0x25] {
        let m = reg_op(CpuType::M68030, opmode, SNAN_X, qnan);
        assert_eq!(
            m.cpu.fpsr & (CC_NAN | EXC_SNAN | AEXC_IOP),
            CC_NAN | EXC_SNAN | AEXC_IOP,
            "opmode {opmode:#x}"
        );
        assert_eq!(bits(m.cpu.fpr[0]), qnan, "opmode {opmode:#x}");
    }
}

#[test]
fn fscale_truncates_its_scale_factor_without_reporting_inexact() {
    // FSCALE by 2.7 scales by 2: the truncation of the scale factor is
    // not an inexact result, and 1.0 * 2^2 is exact.
    let two_point_seven = (0x4000, 0xACCC_CCCC_CCCC_CCCD);
    let one = (0x3FFF, 0x8000_0000_0000_0000);
    let m = reg_op(CpuType::M68030, 0x26, two_point_seven, one);
    assert_eq!(bits(m.cpu.fpr[0]), (0x4001, 0x8000_0000_0000_0000));
    assert_eq!(m.cpu.fpsr, 0, "no INEX2, no accrued inexact");
}

#[test]
fn enabled_snan_preserves_destination() {
    let one = (0x3FFF, 0x8000_0000_0000_0000);
    let m = exc_run(CpuType::M68030, &[0xF200, 0x0422], SNAN_X, one, 0x4000, 0);
    assert_eq!(m.vector(), Some(54));
    assert_eq!(bits(m.cpu.fpr[0]), one, "enabled SNAN must preserve FP0");
}

#[test]
fn enabled_snan_operr_and_dz_leave_the_fp_registers_unchanged() {
    // The operation stops before it stores a result, so the handler finds
    // both operands (MC68881/MC68882UM 6.1.2, 6.1.3 and 6.1.6). Disabled,
    // the same operation stores its default result.
    let one = (0x3FFF, 0x8000_0000_0000_0000);
    let minus_one = (0xBFFF, 0x8000_0000_0000_0000);
    let cases = [
        ("SNAN", 0x22, SNAN_X, one, 0x4000, 54),     // FADD SNaN + 1
        ("OPERR", 0x04, minus_one, one, 0x2000, 52), // FSQRT -1
        ("DZ", 0x20, (0, 0), one, 0x0400, 50),       // FDIV 1 / 0
    ];
    let cpu = CpuType::M68030;
    for (name, opmode, src, dst, enable, vector) in cases {
        let m = exc_run(cpu, &[0xF200, 0x0400 | opmode], src, dst, enable, 0);
        assert_eq!(m.vector(), Some(vector), "{name}");
        assert_eq!(bits(m.cpu.fpr[0]), dst, "{name}: FP0 kept");
        assert_eq!(bits(m.cpu.fpr[1]), src, "{name}: FP1 kept");

        let m = exc_run(cpu, &[0xF200, 0x0400 | opmode], src, dst, 0, 0);
        assert_ne!(bits(m.cpu.fpr[0]), dst, "{name} disabled: stored");
    }
}

#[test]
fn enabled_ovfl_unfl_and_inex_store_the_result_before_trapping() {
    let one = (0x3FFF, 0x8000_0000_0000_0000);
    let two = (0x4000, 0x8000_0000_0000_0000);
    let three = (0x4000, 0xC000_0000_0000_0000);
    let max = (0x7FFE, 0xFFFF_FFFF_FFFF_FFFF);
    let tiny = (0x0001, 0x8000_0000_0000_0000);
    let cases = [
        ("OVFL", 0x23, two, max, 0x1000, 53),    // FMUL max * 2
        ("UNFL", 0x23, tiny, tiny, 0x0800, 51),  // FMUL tiny * tiny
        ("INEX2", 0x20, three, one, 0x0200, 49), // FDIV 1 / 3
    ];
    let cpu = CpuType::M68030;
    for (name, opmode, src, dst, enable, vector) in cases {
        let disabled = exc_run(cpu, &[0xF200, 0x0400 | opmode], src, dst, 0, 0);
        let m = exc_run(cpu, &[0xF200, 0x0400 | opmode], src, dst, enable, 0);
        assert_eq!(m.vector(), Some(vector), "{name}");
        assert_eq!(
            bits(m.cpu.fpr[0]),
            bits(disabled.cpu.fpr[0]),
            "{name}: the disabled result"
        );
    }
}

#[test]
fn enabled_exception_waits_for_next_fpu_instruction() {
    let one = (0x3FFF, 0x8000_0000_0000_0000);
    let m = exc_run(
        CpuType::M68030,
        &[0xF200, 0x0422, 0x7007],
        SNAN_X,
        one,
        0x4000,
        0,
    );
    assert_eq!(m.vector(), Some(54));
    assert_eq!(m.cpu.dar[0], 7, "MOVEQ between FADD and FNOP must execute");
}

#[test]
fn pending_exception_is_a_pre_instruction_exception_of_the_next_fpu_instruction() {
    // FADD FP1,FP0 raises the exception; MOVEQ #7,D0 runs; the next FPU
    // instruction reports it instead of executing, with a format $0 frame
    // that restarts it and FPIAR still naming the FADD (MC68881/MC68882UM
    // 6.1).
    let one = (0x3FFF, 0x8000_0000_0000_0000);
    let cpu = CpuType::M68030;
    // The next FPU instruction is FMOVE FP1,FP2, a general operation.
    let mut m = Machine::new(cpu);
    m.cpu.fpr[1] = x80(SNAN_X.0, SNAN_X.1);
    m.cpu.fpr[0] = x80(one.0, one.1);
    m.cpu.fpr[2] = x80(one.0, one.1);
    m.cpu.fpsr = 0;
    m.cpu.fpcr = 0x4000;
    m.run(&[0xF200, 0x0422, 0x7007, 0xF200, 0x0500]);
    assert_eq!(m.vector(), Some(54));
    assert_eq!(m.cpu.dar[0], 7, "MOVEQ ran");
    let (_, pc, fv) = m.frame();
    assert_eq!(pc, CODE + 6, "PC restarts the FMOVE");
    assert_eq!(fv, 54 * 4, "format $0");
    assert_eq!(m.cpu.fpiar, CODE, "FPIAR names the FADD");
    assert_eq!(bits(m.cpu.fpr[2]), one, "the FMOVE did not run");

    // Without a following FPU instruction nothing is reported.
    let mut m = Machine::new(cpu);
    m.cpu.fpr[1] = x80(SNAN_X.0, SNAN_X.1);
    m.cpu.fpcr = 0x4000;
    m.run(&[0xF200, 0x0422, 0x7007]);
    assert_eq!(m.vector(), None, "still pending at STOP");
    assert_ne!(m.cpu.fpsr & EXC_SNAN, 0, "FPSR records it");

    // A conditional reports it too, here FST D1.
    let mut m = Machine::new(cpu);
    m.cpu.fpr[1] = x80(SNAN_X.0, SNAN_X.1);
    m.cpu.fpcr = 0x4000;
    m.cpu.dar[1] = 0x55;
    m.run(&[0xF200, 0x0422, 0xF241, 0x000F]);
    assert_eq!(m.vector(), Some(54));
    assert_eq!(m.frame().1, CODE + 4, "PC restarts FScc");
    assert_eq!(m.cpu.dar[1], 0x55, "FScc did not write");
}

#[test]
fn fmovem_and_control_register_moves_do_not_report_a_pending_exception() {
    // A handler reads and repairs the registers with them, so they run
    // with an exception pending and leave it pending (MC68881/MC68882UM
    // 4.6 and 6.1.2). FADD FP1,FP0 ; FMOVEM.X
    // FP1,(A0) ; FMOVE.L FPSR,D1 ; FMOVE.L FPIAR,D2 ; FNOP.
    let mut m = Machine::new(CpuType::M68030);
    m.cpu.fpr[1] = x80(SNAN_X.0, SNAN_X.1);
    m.cpu.fpcr = 0x4000;
    m.cpu.dar[8] = DATA;
    m.run(&[
        0xF200, 0x0422, 0xF210, 0xF040, 0xF201, 0xA800, 0xF202, 0xA400, 0xF280, 0x0000,
    ]);
    assert_eq!(m.vector(), Some(54));
    assert_eq!(m.frame().1, CODE + 16, "the FNOP reports it");
    assert_eq!(
        m.bus.read_long(DATA) >> 16,
        u32::from(SNAN_X.0),
        "FMOVEM stored the signaling NaN"
    );
    assert_ne!(m.cpu.dar[1] & EXC_SNAN, 0, "FMOVE FPSR,D1 ran");
    assert_eq!(m.cpu.dar[2], CODE, "FMOVE FPIAR,D2 ran");
}

#[test]
fn reported_exception_is_not_reported_again() {
    // The handler returns to the FNOP that reported the exception; it
    // now executes. The stub handler is replaced by one that counts in
    // D6 and returns.
    let mut m = Machine::new(CpuType::M68030);
    let handler = HANDLERS + 54 * 8;
    m.bus.write_word(handler, 0x5286); // ADDQ.L #1,D6
    m.bus.write_word(handler + 2, 0x4E73); // RTE
    m.cpu.fpr[1] = x80(SNAN_X.0, SNAN_X.1);
    m.cpu.fpcr = 0x4000;
    m.cpu.dar[6] = 0;
    m.run(&[0xF200, 0x0422, 0xF280, 0x0000, 0xF280, 0x0000]);
    assert_eq!(m.cpu.dar[6], 1, "taken once");
    assert_eq!(m.vector(), None, "ran to the final STOP");
}

#[test]
fn fsave_takes_a_pending_exception_into_the_6888x_frame() {
    const BIU_NO_EXCEPTION_PENDING: u32 = 0x0800_0000;
    let frame_end = DATA + 0x100;
    let biu = frame_end - 4;
    let setup = || {
        let mut m = Machine::new(CpuType::M68030);
        m.cpu.fpr[1] = x80(SNAN_X.0, SNAN_X.1);
        m.cpu.fpcr = 0x4000;
        m.cpu.dar[8] = frame_end;
        m
    };
    // FADD FP1,FP0 ; FSAVE -(A0) ; FNOP: FSAVE does not report the
    // exception, and the FPU it leaves behind has none pending. The BIU
    // flags of the frame record it (MC68881/MC68882UM 6.4.2).
    let mut m = setup();
    m.run(&[0xF200, 0x0422, 0xF320, 0xF280, 0x0000]);
    assert_eq!(m.vector(), None, "FSAVE took it out of the FPU");
    assert_eq!(m.bus.read_long(biu) & BIU_NO_EXCEPTION_PENDING, 0);

    // With nothing pending the flag is set.
    let mut m = setup();
    m.cpu.fpcr = 0;
    m.run(&[0xF200, 0x0422, 0xF320]);
    assert_ne!(m.bus.read_long(biu) & BIU_NO_EXCEPTION_PENDING, 0);

    // FRESTORE (A0)+ of the frame brings the exception back, and the
    // next FPU instruction reports it.
    let mut m = setup();
    m.run(&[0xF200, 0x0422, 0xF320, 0xF358, 0xF280, 0x0000]);
    assert_eq!(m.vector(), Some(54));
    assert_eq!(m.frame().1, CODE + 8, "PC restarts the FNOP");

    // A handler that sets the flag in the saved frame acknowledges it:
    // BSET #3,(A0) on the first byte of the BIU flags, then FRESTORE.
    let mut m = setup();
    m.cpu.dar[9] = biu;
    m.run(&[
        0xF200, 0x0422, 0xF320, 0x08D1, 0x0003, 0xF358, 0xF280, 0x0000,
    ]);
    assert_eq!(m.vector(), None, "acknowledged in the frame");

    // FRESTORE of a null frame resets the FPU.
    let mut m = setup();
    m.cpu.dar[9] = DATA; // a zero long: the null frame
    m.run(&[0xF200, 0x0422, 0xF351, 0xF280, 0x0000]);
    assert_eq!(m.vector(), None, "reset drops the pending exception");
}

#[test]
fn move_out_exception_frame_retains_destination_address() {
    let mut m = Machine::new(CpuType::M68030);
    m.cpu.fpr[0] = x80(0x7FFF, 0);
    m.cpu.fpcr = 0x2000;
    m.cpu.dar[8] = DATA;
    m.run(&[0xF210, 0x6000]);
    assert_eq!(m.vector(), Some(52));
    let sp = m.cpu.dar[15];
    assert_eq!(
        m.bus.read_long(sp + 0x10),
        DATA,
        "format 9 destination address"
    );
}

#[test]
fn move_out_exception_is_reported_by_the_move_itself() {
    // The 6888x signals it during the FMOVE, after writing the
    // destination, so no following FPU instruction is needed and the
    // operand the handler repairs is already in memory
    // (MC68881/MC68882UM 6.1.3 and 7.4.2.6).
    let mut m = Machine::new(CpuType::M68030);
    m.cpu.fpr[0] = x80(0x7FFF, 0); // +infinity
    m.cpu.fpcr = 0x2000;
    m.cpu.dar[8] = DATA;
    m.bus.write_long(DATA, 0x1234_5678);
    m.run(&[0xF210, 0x6000, 0x7007]); // FMOVE.L FP0,(A0) ; MOVEQ #7,D0
    assert_eq!(m.vector(), Some(52));
    assert_eq!(m.cpu.dar[0], 0, "the MOVEQ after it did not run");
    let (_, pc, fv) = m.frame();
    assert_eq!(fv, 0x9000 | (52 * 4), "format $9");
    assert_eq!(pc, CODE + 4, "the next instruction");
    assert_eq!(
        m.bus.read_long(DATA),
        0x7FFF_FFFF,
        "the destination was written"
    );
}

/// A 68040 or 68060 whose software package is in the guest for
/// instructions, while its work on operands is done by the CPU model
/// (`emulate_data_traps_040` and `_060`). FP1 = `src`, FP0 = `dst`, A1 at
/// DATA + $40 for a memory operand.
fn data_traps(cpu_type: CpuType, src: (u16, u64), dst: (u16, u64), fpcr: u32) -> Machine {
    let mut m = Machine::new(cpu_type);
    m.cpu.emulate_unimplemented_040 = false;
    m.cpu.emulate_unimplemented_060 = false;
    m.cpu.emulate_data_traps_040 = true;
    m.cpu.emulate_data_traps_060 = true;
    m.cpu.fpr[1] = x80(src.0, src.1);
    m.cpu.fpr[0] = x80(dst.0, dst.1);
    m.cpu.fpsr = 0;
    m.cpu.fpcr = fpcr;
    m.cpu.dar[9] = DATA + 0x40;
    m
}

#[test]
fn data_traps_alone_are_done_by_the_model() {
    for cpu_type in [CpuType::M68040, CpuType::M68060] {
        // What depends on the operands completes as on a 6888x: a
        // denormalized operand, and an overflow or underflow that is not
        // enabled stores its result.
        for (name, code, src, dst, result) in [
            ("FMOVE", 0x0400, X_DENORMAL, X_ONE, Some(X_DENORMAL)),
            ("FADD", 0x0422, X_ONE, X_DENORMAL, Some(X_ONE)),
            ("overflow", 0x0423, X_TWO, X_MAX, None),
            ("underflow", 0x0423, X_TINY, X_TINY, None),
        ] {
            let mut m = data_traps(cpu_type, src, dst, 0);
            m.run(&[0xF200, code, FNOP[0], FNOP[1]]);
            assert_eq!(m.vector(), None, "{cpu_type:?} {name}");
            match result {
                Some(result) => assert_eq!(bits(m.cpu.fpr[0]), result, "{cpu_type:?} {name}"),
                None => assert_ne!(bits(m.cpu.fpr[0]), dst, "{cpu_type:?} {name}: stored"),
            }
        }

        // An enabled overflow is still taken.
        let mut m = data_traps(cpu_type, X_TWO, X_MAX, 0x1000);
        m.run(&[0xF200, 0x0423, FNOP[0], FNOP[1]]);
        assert_eq!(m.vector(), Some(53), "{cpu_type:?} enabled overflow");

        // What the instruction stream decides still traps: FSIN and
        // FMOVECR through the F-line vector, and packed decimal as an
        // unsupported data type.
        for (name, code, vector) in [
            ("FSIN FP1,FP0", &[0xF200, 0x040E][..], 11),
            ("FMOVECR #0,FP0", &[0xF200, 0x5C00][..], 11),
            ("FMOVE.P (A1),FP0", &[0xF211, 0x4C00][..], 55),
        ] {
            let mut m = data_traps(cpu_type, X_ONE, X_ONE, 0);
            m.run(code);
            assert_eq!(m.vector(), Some(vector), "{cpu_type:?} {name}");
        }
    }

    // So do the integer instructions the 68060 lacks: MULU.L D1,D2:D3.
    let mut m = data_traps(CpuType::M68060, X_ONE, X_ONE, 0);
    m.run(&[0x4C01, 0x3402]);
    assert_eq!(m.vector(), Some(61), "64-bit MULU.L");
}

#[test]
fn m040_nan_integer_moves_store_the_high_quiet_mantissa_bits() {
    for (mantissa, exception) in [
        (0xC123_4567_89AB_CDEF, EXC_OPERR),
        (0x8123_4567_89AB_CDEF, EXC_SNAN),
    ] {
        for (command, expected) in [(0x6000, 0xC123_4567), (0x7000, 0xC123), (0x7800, 0xC1)] {
            for opcode in [0xF200, 0xF210] {
                let mut m = Machine::new(CpuType::M68040);
                m.cpu.fpr[0] = FloatX80 {
                    sign_exp: 0x7FFF,
                    mantissa,
                };
                m.cpu.set_a(0, DATA);
                m.run(&[opcode, command]);
                assert_eq!(m.vector(), None);
                let result = match (opcode, command) {
                    (0xF200, _) => m.cpu.d(0),
                    (_, 0x6000) => m.bus.read_long(DATA),
                    (_, 0x7000) => u32::from(m.bus.read_word(DATA)),
                    _ => u32::from(m.bus.read_byte(DATA)),
                };
                assert_eq!(result, expected);
                assert_eq!(m.cpu.fpsr & (EXC_OPERR | EXC_SNAN), exception);
            }
        }
    }
}

#[test]
fn tiny_transcendentals_underflow_in_the_selected_precision() {
    for (fpcr, exponent) in [(0x40, 140), (0x80, 1055)] {
        for op in [0x0e, 0x0f, 0x0a, 0x0c, 0x02, 0x09, 0x0d, 0x08, 0x06] {
            let mut m = Machine::new(CpuType::M68040);
            m.cpu.set_a(2, DATA);
            m.bus.write_word(DATA, 0x3fff - exponent);
            m.bus.write_long(DATA + 4, 0x8000_0000);
            m.run(&[0xf23c, 0x9000, 0, fpcr, 0xf212, 0x4800 | op, 0xf200, 0xa800]);
            assert_eq!(m.vector(), None);
            assert_eq!(
                m.cpu.dar[0],
                EXC_UNFL | EXC_INEX2 | AEXC_UNFL | AEXC_INEX,
                "op={op:x}, fpcr={fpcr:x}"
            );
        }
    }
}
