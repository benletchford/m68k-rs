//! Every instruction form of the timing tables in the MC68040 User's Manual,
//! run through the core one at a time and compared with the manual's clocks.
//!
//! `TIMING_REPORT=1 cargo test --test manual_timing_040_tests -- --nocapture`
//! lists every form that differs.

mod timing_tables;

use m68k::core::memory::AddressBus;
use m68k::{CpuCore, CpuType, NoOpHleHandler, StepResult};
use timing_tables::{Form, Report, forms};

const CODE: u32 = 0x0800;
/// Every exception vector points here.
const HANDLER: u32 = 0xDEAC;
/// A one-clock instruction.
const TRAPF: u32 = 0x0900;
const DIVS: u32 = 0x0910;

/// 64 KB that repeat through the address space, so every address is valid.
struct Memory(Vec<u8>);

impl Memory {
    fn at(&self, address: u32) -> usize {
        address as usize & 0xFFFF
    }
}

impl AddressBus for Memory {
    fn read_byte(&mut self, a: u32) -> u8 {
        self.0[self.at(a)]
    }
    fn read_word(&mut self, a: u32) -> u16 {
        u16::from_be_bytes([self.read_byte(a), self.read_byte(a + 1)])
    }
    fn read_long(&mut self, a: u32) -> u32 {
        (u32::from(self.read_word(a)) << 16) | u32::from(self.read_word(a + 2))
    }
    fn write_byte(&mut self, a: u32, v: u8) {
        let i = self.at(a);
        self.0[i] = v;
    }
    fn write_word(&mut self, a: u32, v: u16) {
        for (i, b) in v.to_be_bytes().into_iter().enumerate() {
            self.write_byte(a + i as u32, b);
        }
    }
    fn write_long(&mut self, a: u32, v: u32) {
        for (i, b) in v.to_be_bytes().into_iter().enumerate() {
            self.write_byte(a + i as u32, b);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Before {
    /// Instructions with one clock in each stage, and behind it as well.
    OneClock,
    /// DIVS.W D1,D4: 27 clocks in the 68040's execute stage.
    Divide,
}

/// The clocks of one instruction, behind what `before` has.
fn clocks(form: &Form, before: Before) -> Result<i32, String> {
    let (asm, code) = (form.assembly, &form.code);
    // The filler is an address, a non-zero divisor and a normalized
    // extended-precision number at the same time.
    // An instruction that checks its operand gets one that passes.
    let filler = match asm.split(['.', ' ']).next() {
        Some("chk" | "chk2" | "cmp2") => 0x40,
        Some("move") if asm.ends_with(",sr") => 0x20,
        Some("frestore") => 0,
        _ => 0xC0,
    };
    let mut bus = Memory(vec![filler; 0x10000]);
    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(CpuType::M68040);
    cpu.reset(&mut bus);
    for vector in 2..256 {
        bus.write_long(vector * 4, HANDLER);
    }
    for (i, w) in code.iter().enumerate() {
        bus.write_word(CODE + 2 * i as u32, *w);
    }
    bus.write_word(TRAPF, 0x51FC);
    bus.write_word(DIVS, 0x89C1);
    cpu.set_sr(0x2700);
    cpu.pc = CODE;
    cpu.dar = [
        0x1234,
        0x4000_0064,
        2,
        4,
        5,
        6,
        7,
        8,
        0x3000,
        0x4000,
        0x5000,
        0x6000,
        0x6100,
        0x6200,
        0x6300,
        0x7000,
    ];
    if asm.starts_with("chk2") {
        cpu.dar[4] = 0x4040_4040;
    }
    let mut step = |cpu: &mut CpuCore, pc: u32| {
        cpu.pc = pc;
        match cpu.step_with_hle_handler(&mut bus, &mut NoOpHleHandler) {
            StepResult::Ok { .. } if cpu.pc == HANDLER => Err("exception".into()),
            StepResult::Ok { cycles } => Ok(cycles),
            other => Err(format!("{other:?}")),
        }
    };
    let (lead_in, behind) = match before {
        Before::OneClock => (4, 4),
        Before::Divide => (4, 0),
    };
    for _ in 0..lead_in {
        step(&mut cpu, TRAPF)?;
    }
    if before == Before::Divide {
        let (d4, sr) = (cpu.dar[4], cpu.get_sr());
        step(&mut cpu, DIVS)?;
        cpu.dar[4] = d4;
        cpu.set_sr(sr);
    }
    let mut total = step(&mut cpu, CODE)?;
    for _ in 0..behind {
        total += step(&mut cpu, TRAPF)? - 1;
    }
    Ok(total)
}

#[test]
fn mc68040_section_10() {
    // The 68040's stages overlap. Between one-clock instructions, one adds
    // the longer of its two stages; behind a long one, its lead time has
    // passed and only the base time is left.
    let mut total = Report::default();
    let mut base = Report::default();
    for form in forms(include_str!("fixtures/timing/m68040.txt")) {
        let run = |before| clocks(&form, before);
        // Measured: CPUSHL takes ten clocks where the manual has "6 + Idle".
        let more = if form.assembly.starts_with("cpushl") {
            4
        } else {
            0
        };
        total.add(&form, form.clocks[0] + more, run(Before::OneClock));
        base.add(&form, form.clocks[1] + more, run(Before::Divide));
    }
    total.finish("68040", 3620);
    base.finish("68040 base time", 3620);
}

#[test]
fn mc68040_measured_loops() {
    // Readings of an A4000 with a 25 MHz A3640, see tools/bench040/README.md.
    for (body, measured) in [
        (&[][..], 4.06),
        (&[0x3002], 4.08),                  // move.w d2,d0
        (&[0xF468, 0x41E8, 0x0010], 15.08), // cpushl dc,(a0) / lea 16(a0),a0
    ] {
        let mut bus = Memory(vec![0; 0x10000]);
        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68040);
        cpu.set_sr(0x2700);
        cpu.pc = CODE;
        cpu.dar[6] = 100;
        cpu.dar[8] = 0x4000;
        for (i, w) in body.iter().enumerate() {
            bus.write_word(CODE + 2 * i as u32, *w);
        }
        let branch = CODE + 2 * body.len() as u32;
        bus.write_word(branch, 0x51CE); // dbra d6
        bus.write_word(branch + 2, CODE.wrapping_sub(branch + 2) as u16);
        let mut clocks = 0;
        for _ in 0..4 {
            clocks = 0;
            loop {
                match cpu.step_with_hle_handler(&mut bus, &mut NoOpHleHandler) {
                    StepResult::Ok { cycles } => clocks += cycles,
                    other => panic!("{other:?}"),
                }
                if cpu.pc == CODE {
                    break;
                }
            }
        }
        let difference = f64::from(clocks) - measured;
        assert!(difference.abs() < 0.1, "{clocks}, measured {measured}");
    }
}

#[test]
fn dbcc_taken_to_fallthrough_still_uses_taken_timing() {
    fn run(displacement: u16, counter: u32, opcode: u16) -> i32 {
        let mut bus = Memory(vec![0; 65536]);
        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68040);
        cpu.reset(&mut bus);
        cpu.pc = CODE;
        cpu.dar[0] = counter;
        // Warm the pipeline with six one-clock TRAPF instructions.
        for i in 0..6 {
            bus.write_word(CODE + 2 * i, 0x51FC);
        }
        bus.write_word(CODE + 12, opcode);
        bus.write_word(CODE + 14, displacement);
        let mut cycles = 0;
        for _ in 0..7 {
            let StepResult::Ok { cycles: cost } =
                cpu.step_with_hle_handler(&mut bus, &mut NoOpHleHandler)
            else {
                panic!("unexpected stop");
            };
            cycles = cost;
        }
        cycles
    }

    let taken = run(6, 5, 0x51C8);
    assert_eq!(run(2, 5, 0x51C8), taken);
    assert_ne!(run(2, 0, 0x51C8), taken); // expired DBRA
    assert_ne!(run(2, 5, 0x50C8), taken); // DBT
}
