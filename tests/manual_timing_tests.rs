//! Every instruction form of the timing tables in the MC68060 User's Manual, run through the core one at a time and compared
//! with the manual's clocks.
//!
//! `TIMING_REPORT=1 cargo test --test manual_timing_tests -- --nocapture`
//! lists every form that differs.

mod timing_tables;

use m68k::core::memory::AddressBus;
use m68k::{CpuCore, CpuType, NoOpHleHandler, StepResult};
use timing_tables::{Form, Report, forms};

const CODE: u32 = 0x0800;
/// Every exception vector points here.
const HANDLER: u32 = 0xDEAC;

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

/// The clocks of one instruction.
fn clocks(form: &Form) -> Result<i32, String> {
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
    cpu.set_cpu_type(CpuType::M68060);
    cpu.reset(&mut bus);
    for vector in 2..256 {
        bus.write_long(vector * 4, HANDLER);
    }
    for (i, w) in code.iter().enumerate() {
        bus.write_word(CODE + 2 * i as u32, *w);
    }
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
    let total = match cpu.step_with_hle_handler(&mut bus, &mut NoOpHleHandler) {
        StepResult::Ok { .. } if cpu.pc == HANDLER => return Err("exception".into()),
        StepResult::Ok { cycles } => cycles,
        other => return Err(format!("{other:?}")),
    };
    // The 68060's tables count until the result is stored; the core lets
    // the next instruction start while the FPU still works.
    Ok(total + cpu.fpu_busy_060())
}

#[test]
fn mc68060_section_10() {
    let mut report = Report::default();
    for form in forms(include_str!("fixtures/timing/m68060.txt")) {
        report.add(&form, form.clocks[0], clocks(&form));
    }
    report.finish("68060", 4574);
}

#[test]
fn dbcc_taken_to_fallthrough_still_uses_taken_timing() {
    fn run(displacement: u16, counter: u32, opcode: u16) -> i32 {
        let mut bus = Memory(vec![0; 65536]);
        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68060);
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
