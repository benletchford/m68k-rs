//! ns per instruction of `run_batch` and `step` on one load/store loop.
//!
//! cargo run --release --locked --example replay_overhead [million instructions] [row]
use m68k::core::memory::AddressBus;
use m68k::{CpuCore, CpuType, LinearMemoryBus};
use std::time::Instant;

/// Plain memory without a `fast_mem` window: every access is a bus call.
struct BusOnly(LinearMemoryBus);

impl AddressBus for BusOnly {
    fn read_byte(&mut self, address: u32) -> u8 {
        self.0.read_byte(address)
    }
    fn read_word(&mut self, address: u32) -> u16 {
        self.0.read_word(address)
    }
    fn read_long(&mut self, address: u32) -> u32 {
        self.0.read_long(address)
    }
    fn write_byte(&mut self, address: u32, value: u8) {
        self.0.write_byte(address, value)
    }
    fn write_word(&mut self, address: u32, value: u16) {
        self.0.write_word(address, value)
    }
    fn write_long(&mut self, address: u32, value: u32) {
        self.0.write_long(address, value)
    }
}

/// MOVE.L (A0),D0; MOVE.L D0,(A1); MOVEM.L D0-D3,(A1); MOVEM.L (A1),D0-D3; BRA
const MOVES: &[u16] = &[0x2010, 0x2280, 0x48D1, 0x000F, 0x4CD1, 0x000F, 0x60F2];
/// MOVE.L (A0),D1; ADD.L D1,(A1); MOVEM.L D0-D3,(A2); MOVEM.L (A2),D4-D6; ADDQ.L #1,D0; BRA
const MIXED: &[u16] = &[
    0x2210, 0xD391, 0x48D2, 0x000F, 0x4CD2, 0x0070, 0x5280, 0x60F0,
];

fn time<B: AddressBus>(
    name: &str,
    cpu_type: CpuType,
    code: &[u16],
    mut bus: B,
    batch: bool,
    n: u32,
    only: &str,
) {
    if !name.contains(only) {
        return;
    }
    for (i, word) in code.iter().enumerate() {
        bus.write_word(0x100 + 2 * i as u32, *word);
    }
    let mut runs: Vec<f64> = (0..7)
        .map(|_| {
            let mut cpu = CpuCore::new();
            cpu.set_cpu_type(cpu_type);
            cpu.set_sr(0x2700);
            cpu.set_a(7, 0xF00);
            cpu.set_a(0, 0x800);
            cpu.set_a(1, 0x900);
            cpu.set_a(2, 0xA00);
            cpu.pc = 0x100;
            let start = Instant::now();
            if batch {
                cpu.run_batch(&mut bus, n, &[]);
            } else {
                for _ in 0..n {
                    let _ = cpu.step(&mut bus);
                }
            }
            start.elapsed().as_secs_f64() * 1e9 / f64::from(n)
        })
        .collect();
    runs.sort_by(f64::total_cmp);
    println!("{name}: min {:.2} median {:.2}", runs[0], runs[3]);
}

fn main() {
    let mut args = std::env::args().skip(1);
    let n = args.next().map_or(1, |v| v.parse().unwrap()) * 1_000_000;
    let only = args.next().unwrap_or_default();
    for (cpu_type, model) in [
        (CpuType::M68000, "68000"),
        (CpuType::M68030, "68030"),
        (CpuType::M68040, "68040"),
        (CpuType::M68060, "68060"),
    ] {
        for (code, name) in [(MOVES, "moves"), (MIXED, "mixed")] {
            let bus = || BusOnly(LinearMemoryBus::new(0x4000));
            time(
                &format!("{model} {name} step bus"),
                cpu_type,
                code,
                bus(),
                false,
                n,
                &only,
            );
            time(
                &format!("{model} {name} batch bus"),
                cpu_type,
                code,
                bus(),
                true,
                n,
                &only,
            );
            time(
                &format!("{model} {name} batch fast_mem"),
                cpu_type,
                code,
                LinearMemoryBus::new(0x4000),
                true,
                n,
                &only,
            );
        }
    }
}
