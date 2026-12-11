//! The timing tables of the MC68020 and MC68030 User's Manuals and of the
//! MC68881/MC68882 User's Manual, each form run through the core.
//!
//! `TIMING_REPORT=1 cargo test --test manual_timing_020_030_tests -- --nocapture`
//! lists every form that differs.

mod timing_tables;

use m68k::core::memory::AddressBus;
use m68k::{CpuCore, CpuType, NoOpHleHandler, StepResult};
use timing_tables::{Report, forms};

const CODE: u32 = 0x0800;

/// 64 KB that repeat through the address space, so every address is valid.
struct Memory {
    bytes: Vec<u8>,
    cached: bool,
}

impl Memory {
    fn at(&self, address: u32) -> usize {
        address as usize & 0xFFFF
    }
}

impl AddressBus for Memory {
    fn read_byte(&mut self, a: u32) -> u8 {
        self.bytes[self.at(a)]
    }
    fn read_word(&mut self, a: u32) -> u16 {
        u16::from_be_bytes([self.read_byte(a), self.read_byte(a.wrapping_add(1))])
    }
    fn read_long(&mut self, a: u32) -> u32 {
        (u32::from(self.read_word(a)) << 16) | u32::from(self.read_word(a.wrapping_add(2)))
    }
    fn write_byte(&mut self, a: u32, v: u8) {
        let i = self.at(a);
        self.bytes[i] = v;
    }
    fn write_word(&mut self, a: u32, v: u16) {
        for (i, b) in v.to_be_bytes().into_iter().enumerate() {
            self.write_byte(a.wrapping_add(i as u32), b);
        }
    }
    fn write_long(&mut self, a: u32, v: u32) {
        for (i, b) in v.to_be_bytes().into_iter().enumerate() {
            self.write_byte(a.wrapping_add(i as u32), b);
        }
    }
    fn last_fetch_was_cached(&self) -> bool {
        self.cached
    }
}

fn machine(cpu_type: CpuType, cached: bool) -> (CpuCore, Memory) {
    // The filler is an address, a non-zero divisor and a normalized
    // extended-precision number at the same time.
    let mut bus = Memory {
        bytes: vec![0xC0; 0x10000],
        cached,
    };
    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(cpu_type);
    cpu.reset(&mut bus);
    cpu.set_sr(0x2700);
    // A taken branch on a longword boundary takes longer than in the
    // 68020's tables, see `measured_loops`.
    cpu.pc = CODE + if cpu_type == CpuType::M68020 { 2 } else { 0 };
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
    (cpu, bus)
}

fn step(cpu: &mut CpuCore, bus: &mut Memory) -> Result<i32, String> {
    match cpu.step_with_hle_handler(bus, &mut NoOpHleHandler) {
        StepResult::Ok { cycles } => Ok(cycles),
        other => Err(format!("{other:?}")),
    }
}

/// What an instruction took, and the MOVEQ behind it when it follows.
struct Measured {
    clocks: i32,
    next: Option<i32>,
}

/// `before` is a piece of code that runs first, for what it leaves in the pipeline.
fn clocks(
    cpu_type: CpuType,
    setup: &str,
    code: &[u16],
    cached: bool,
    before: &[u16],
) -> Result<Measured, String> {
    let (mut cpu, mut bus) = machine(cpu_type, cached);
    cpu.set_sr(0x2704);
    let mut at = cpu.pc;
    for w in before {
        bus.write_word(at, *w);
        at += 2;
    }
    let start = at;
    for w in code {
        bus.write_word(at, *w);
        at += 2;
    }
    let end = at;
    bus.write_word(end, 0x7E00); // MOVEQ #0,D7
    if setup == "-" || setup == "v" {
        // Bcc on NE is taken, EQ is not.
        cpu.set_sr(if setup == "v" { 0x2702 } else { 0x2700 });
    }
    match setup {
        "chk" => {
            for i in (0x1000..0x10000).chain(4..8) {
                bus.write_byte(i, 0x7E);
            }
        }
        "chk2" => {
            bus.write_long(4, 0x8000_7FFF);
            for i in (0x1000..0x10000).step_by(4) {
                bus.write_long(i, 0x8000_7FFF);
            }
        }
        "cas" => cpu.dar[0] = 0xC0C0_C0C0,
        "trap" => cpu.dar[1] = 1,
        "frame0" => bus.write_word(0x7006, 0),
        "frame2" => bus.write_word(0x7006, 0x2000),
        _ => {}
    }
    if setup == "frame0" || setup == "frame2" {
        bus.write_word(0x7000, 0x2700);
        bus.write_long(0x7002, 0x4000);
    }
    if let Some((r, v)) = setup.split_once('=') {
        cpu.dar[r[1..].parse::<usize>().unwrap()] = v.parse().unwrap();
    }
    while cpu.pc != start {
        step(&mut cpu, &mut bus)?;
    }
    let clocks = step(&mut cpu, &mut bus)?;
    let traced = cpu.get_sr() & 0xC000 != 0;
    let next = if cpu.pc == end && !traced && bus.read_word(end) == 0x7E00 {
        Some(step(&mut cpu, &mut bus)?)
    } else {
        None
    };
    Ok(Measured { clocks, next })
}

/// `case` selects the clocks: the first are for code in the cache.
fn check(cpu_type: CpuType, what: &str, table: &'static str, case: usize, rows: usize) {
    let mut report = Report::default();
    for form in forms(table) {
        let core = clocks(cpu_type, form.setup, &form.code, case == 0, &[]);
        // BFCHG, BFCLR, BFSET and BFINS: a 68020 takes two clocks more than
        // its manual, see `measured_loops`.
        let writes_field = matches!(form.code[0] & 0xFFC0, 0xEAC0 | 0xECC0 | 0xEEC0 | 0xEFC0);
        let more = if cpu_type == CpuType::M68020 && writes_field {
            2
        } else {
            0
        };
        report.add(&form, form.clocks[case] + more, core.map(|m| m.clocks));
    }
    report.finish(what, rows);
}

const MC68020: &str = include_str!("fixtures/timing/m68020.txt");
const MC68030: &str = include_str!("fixtures/timing/m68030.txt");

#[test]
fn mc68020_section_8_cache_case() {
    check(CpuType::M68020, "68020 cache", MC68020, 0, 6418);
}

#[test]
fn mc68020_section_8_worst_case() {
    check(CpuType::M68020, "68020 worst", MC68020, 1, 6418);
}

#[test]
fn mc68030_section_11_cache_case() {
    check(CpuType::M68030, "68030 cache", MC68030, 0, 8624);
}

#[test]
fn mc68030_section_11_no_cache_case() {
    check(CpuType::M68030, "68030 no cache", MC68030, 1, 8624);
}

#[test]
fn mc68030_heads_and_tails() {
    // Behind MOVE.L D2,-(A0), which has a tail of two clocks, an instruction
    // takes up to two clocks less; MOVEQ, with a head of two, takes the tail
    // of the instruction before it less.
    let (mut heads, mut tails) = (Report::default(), Report::default());
    let mut followed = 0;
    for form in forms(MC68030) {
        if form.setup == "v" {
            continue; // the MOVE clears the overflow flag
        }
        let (cache, head, tail) = (form.clocks[0], form.clocks[2], form.clocks[3]);
        let core = clocks(CpuType::M68030, form.setup, &form.code, true, &[0x2102]);
        if let Ok(Some(next)) = core.as_ref().map(|m| m.next) {
            followed += 1;
            tails.add(&form, 2 - tail.min(2), Ok(next));
        }
        heads.add(&form, cache - head.min(2), core.map(|m| m.clocks));
    }
    heads.finish("68030 heads", 8623);
    tails.finish("68030 tails", followed);
    assert!(followed > 8000, "{followed}");
}

/// Clocks of one round of `body` and a `dbra`, at `start`.
fn round(cpu_type: CpuType, start: u32, body: &[u16]) -> i32 {
    let (mut cpu, mut bus) = machine(cpu_type, true);
    cpu.dar[6] = 100;
    cpu.pc = start;
    for (i, w) in body.iter().enumerate() {
        bus.write_word(start + 2 * i as u32, *w);
    }
    let branch = start + 2 * body.len() as u32;
    bus.write_word(branch, 0x51CE); // dbra d6
    bus.write_word(branch + 2, start.wrapping_sub(branch + 2) as u16);
    bus.write_word(0x2000, 0x4E75); // rts
    let mut rounds = [0; 3];
    for clocks in &mut rounds {
        loop {
            *clocks += step(&mut cpu, &mut bus).unwrap();
            if cpu.pc == start {
                break;
            }
        }
    }
    assert_eq!(rounds[1], rounds[2]);
    rounds[1]
}

#[test]
fn measured_loops() {
    // Readings of an A1200 and of an A4000 with a 25 MHz 68030; their source
    // is in tools/bench020030/README.md.  The loops whose time depends on
    // the memory are not here.
    use CpuType::{M68020, M68030};
    let mv = [0x3002, 0x3203, 0x3802]; // move.w d2,d0 / d3,d1 / d2,d4
    for (cpu_type, start, body, measured) in [
        (M68020, 0x2800, &[][..], 7.01),
        (M68020, 0x2802, &[], 6.01),
        (M68020, 0x2802, &mv[..1], 9.01),
        (M68020, 0x2800, &mv[..1], 8.01),
        (M68020, 0x2800, &mv[..2], 11.02),
        (M68020, 0x2802, &mv[..2], 10.01),
        (M68020, 0x2802, &mv, 13.01),
        (M68020, 0x2802, &[0xE18B], 11.01),         // lsl.l #8,d3
        (M68020, 0x2802, &[0xEEC1, 0x0001], 20.02), // bfset d1{0:1}
        (M68030, 0x2800, &[], 6.01),
        (M68030, 0x2800, &mv[..1], 8.03),
        (M68030, 0x2800, &[0xCAFC, 0x5555], 36.02), // mulu.w #$5555,d5
        (M68030, 0x2800, &[0x6100, 0xF7FE], 21.08), // bsr to an rts
        // move.l d1,(a0) / lea 16(a0),a0
        (M68030, 0x2800, &[0x2081, 0x41E8, 0x0010], 12.0),
    ] {
        let clocks = round(cpu_type, start, body);
        let difference = f64::from(clocks) - measured;
        assert!(
            difference.abs() < 0.1,
            "{cpu_type:?} {start:x} {body:04x?}: {clocks}, measured {measured}"
        );
    }
}

/// Clocks of a whole sequence.
fn sequence(code: &[u16]) -> i32 {
    let (mut cpu, mut bus) = machine(CpuType::M68030, true);
    for (i, w) in code.iter().enumerate() {
        bus.write_word(CODE + 2 * i as u32, *w);
    }
    let mut clocks = 0;
    while cpu.pc < CODE + 2 * code.len() as u32 {
        clocks += step(&mut cpu, &mut bus).unwrap();
    }
    clocks
}

#[test]
fn the_examples_of_11_3_4() {
    // add.l -(a1),d1 / and.l d1,([a2]) / move.l (a6),(8,a1) / tas (a3)+ /
    // neg.l d3: 40 clocks.
    let code = [0xD2A1, 0xC3B2, 0x0151, 0x2356, 0x0008, 0x4ADB, 0x4483];
    assert_eq!(sequence(&code), 40);
    // eori.w #$400,-(a1) / addi.l #$6000ff,d1: 12 clocks.
    assert_eq!(sequence(&[0x0A61, 0x0400, 0x0681, 0x0060, 0x00FF]), 12);
    // mulu.l d7,d1:d2: 2 + 44; divs.l #$10000,d3:d4: 6 + 90.
    assert_eq!(sequence(&[0x4C07, 0x2401]), 46);
    assert_eq!(sequence(&[0x4C7C, 0x4C03, 0x0001, 0x0000]), 96);
}
