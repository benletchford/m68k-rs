//! The wait states a host reports for the 68020 and 68030, see
//! `AddressBus::take_data_stall`.

use m68k::core::memory::{AddressBus, DataStall};
use m68k::core::timing_060::Oep060Timing;
use m68k::{CpuCore, CpuType, NoOpHleHandler, StepResult};

const CODE: u32 = 0x0800;
const READ: u16 = 0x2010; // move.l (a0),d0
const WRITE: u16 = 0x2081; // move.l d1,(a0)
const NOP: u16 = 0x4E71;

/// Memory with wait states for its data, one longword at a time.
struct SlowMemory {
    bytes: Vec<u8>,
    read: u32,
    write: u32,
    fetch: u32,
    wait: u32,
    pending: u32,
    accessed: bool,
}

impl SlowMemory {
    fn new(read: u32, write: u32, fetch: u32) -> Self {
        Self {
            bytes: vec![0; 0x10000],
            read,
            write,
            fetch,
            wait: 0,
            pending: 0,
            accessed: false,
        }
    }
}

impl AddressBus for SlowMemory {
    fn read_byte(&mut self, a: u32) -> u8 {
        self.bytes[a as usize & 0xFFFF]
    }
    fn read_word(&mut self, a: u32) -> u16 {
        u16::from_be_bytes([self.read_byte(a), self.read_byte(a + 1)])
    }
    fn read_long(&mut self, a: u32) -> u32 {
        self.accessed = true;
        self.wait += std::mem::take(&mut self.pending) + self.read;
        (u32::from(self.read_word(a)) << 16) | u32::from(self.read_word(a + 2))
    }
    fn write_byte(&mut self, a: u32, v: u8) {
        self.bytes[a as usize & 0xFFFF] = v;
    }
    fn write_word(&mut self, a: u32, v: u16) {
        for (i, b) in v.to_be_bytes().into_iter().enumerate() {
            self.write_byte(a + i as u32, b);
        }
    }
    fn write_long(&mut self, a: u32, v: u32) {
        self.accessed = true;
        self.wait += std::mem::replace(&mut self.pending, self.write);
        self.write_word(a, (v >> 16) as u16);
        self.write_word(a + 2, v as u16);
    }
    fn instruction_fetch_stall_cycles(&self) -> u32 {
        self.fetch
    }
    fn take_data_stall(&mut self) -> DataStall {
        let mut stall = DataStall::default();
        stall.accessed = std::mem::take(&mut self.accessed);
        stall.wait = std::mem::take(&mut self.wait);
        stall.write = std::mem::take(&mut self.pending);
        stall
    }
}

/// A CPU at the start of `code` in `bus`.
fn machine(cpu_type: CpuType, code: &[u16], bus: &mut SlowMemory) -> CpuCore {
    for (i, w) in code.iter().enumerate() {
        bus.write_word(CODE + 2 * i as u32, *w);
    }
    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(cpu_type);
    cpu.set_sr(0x2700);
    cpu.pc = CODE;
    cpu.dar[8] = 0x2000; // a0
    cpu.dar[15] = 0x3000;
    cpu
}

fn step(cpu: &mut CpuCore, bus: &mut SlowMemory) -> i32 {
    match cpu.step_with_hle_handler(bus, &mut NoOpHleHandler) {
        StepResult::Ok { cycles } => cycles,
        other => panic!("{other:?}"),
    }
}

/// What each instruction takes beyond its clocks without wait states.
fn extra(cpu_type: CpuType, code: &[u16], read: u32, write: u32, fetch: u32) -> Vec<i32> {
    let run = |mut bus: SlowMemory| {
        let mut cpu = machine(cpu_type, code, &mut bus);
        (0..code.len())
            .map(|_| step(&mut cpu, &mut bus))
            .collect::<Vec<_>>()
    };
    let slow = run(SlowMemory::new(read, write, fetch));
    let fast = run(SlowMemory::new(0, 0, 0));
    slow.iter().zip(fast).map(|(s, f)| s - f).collect()
}

#[test]
fn a_read_waits_and_a_write_does_not() {
    for cpu_type in [CpuType::M68020, CpuType::M68030] {
        assert_eq!(extra(cpu_type, &[READ, READ], 4, 20, 0), [4, 4]);
        assert_eq!(extra(cpu_type, &[WRITE, NOP], 4, 20, 0), [0, 0]);
    }
}

#[test]
fn an_access_waits_for_the_rest_of_the_write_before_it() {
    for cpu_type in [CpuType::M68020, CpuType::M68030] {
        assert_eq!(extra(cpu_type, &[WRITE, WRITE], 4, 20, 0), [0, 19]);
        assert_eq!(extra(cpu_type, &[WRITE, READ], 4, 20, 0), [0, 23]);
        // A NOP is two clocks of it.
        let code = [WRITE, NOP, NOP, READ, READ];
        assert_eq!(extra(cpu_type, &code, 4, 20, 0), [0, 0, 0, 19, 4]);
        // Long gone.
        let mut code = vec![NOP; 12];
        code[0] = WRITE;
        code[11] = WRITE;
        assert_eq!(extra(cpu_type, &code, 4, 20, 0), [0; 12]);
    }
}

#[test]
fn an_access_without_wait_states_waits_for_the_write_before_it() {
    for cpu_type in [CpuType::M68020, CpuType::M68030] {
        assert_eq!(extra(cpu_type, &[WRITE, READ], 0, 20, 0), [0, 19]);
        assert_eq!(extra(cpu_type, &[WRITE, WRITE], 0, 20, 0), [0, 19]);
        // An instruction without a data access does not wait.
        assert_eq!(extra(cpu_type, &[WRITE, NOP], 0, 20, 0), [0, 0]);
    }
}

#[test]
fn large_wait_states_saturate_and_never_fall() {
    for cpu_type in [CpuType::M68020, CpuType::M68030] {
        let max = i32::MAX as u32;
        let mut last = 0;
        for write in [max - 2, max - 1, max, max + 1, max / 2 * 3, u32::MAX] {
            let waits = extra(cpu_type, &[WRITE, READ], 2, write, 0);
            assert_eq!(waits[0], 0);
            assert!(waits[1] >= last, "{write}: {waits:?} after {last}");
            last = waits[1];
        }
        // The cycle count of the read stops at i32::MAX.
        let mut bus = SlowMemory::new(2, u32::MAX, 0);
        let mut cpu = machine(cpu_type, &[WRITE, READ], &mut bus);
        step(&mut cpu, &mut bus);
        assert_eq!(step(&mut cpu, &mut bus), i32::MAX);
    }
}

#[test]
fn reset_ends_the_write_held_on_the_bus() {
    for cpu_type in [CpuType::M68020, CpuType::M68030] {
        // The same reset without a held write. A reset also ends the
        // 68030's overlap with the instruction before, so the read after it
        // is compared with a read after a reset.
        let mut fast = SlowMemory::new(0, 0, 0);
        let mut cpu = machine(cpu_type, &[WRITE, READ], &mut fast);
        step(&mut cpu, &mut fast);
        cpu.reset_soft();
        cpu.set_sr(0x2700);
        cpu.pc = CODE + 2;
        let read = step(&mut cpu, &mut fast);

        let mut bus = SlowMemory::new(0, 20, 0);
        let mut cpu = machine(cpu_type, &[WRITE, READ], &mut bus);
        step(&mut cpu, &mut bus);
        cpu.reset_soft();
        cpu.set_sr(0x2700);
        cpu.pc = CODE + 2;
        assert_eq!(step(&mut cpu, &mut bus), read);
    }
}

#[test]
fn hosts_construct_the_060_timing_from_its_public_fields() {
    let timing = Oep060Timing {
        branch_cache: Default::default(),
        pending_head: None,
    };
    let mut cpu = CpuCore::new();
    cpu.oep060 = timing;
    assert!(cpu.oep060.pending_head.is_none());
}

#[test]
fn a_fetch_waits() {
    for cpu_type in [CpuType::M68020, CpuType::M68030] {
        assert_eq!(extra(cpu_type, &[NOP, NOP], 0, 0, 3), [3, 3]);
    }
}

#[test]
fn the_other_models_ignore_data_waits() {
    for cpu_type in [CpuType::M68000, CpuType::M68040, CpuType::M68060] {
        assert_eq!(extra(cpu_type, &[WRITE, READ], 4, 20, 0), [0, 0]);
    }
}

/// The batch total saturates when a read charges `i32::MAX` after a NOP
/// has already spent part of the budget.
#[test]
fn execute_saturates_batch() {
    let mut bus = SlowMemory::new(i32::MAX as u32, 0, 0);
    let mut cpu = machine(CpuType::M68020, &[NOP, READ], &mut bus);
    assert_eq!(cpu.execute(&mut bus, 100), i32::MAX);
}

/// The same for `run_for_cycles`: both instructions retire and the total
/// stops at `i32::MAX`.
#[test]
fn run_for_cycles_saturates_batch() {
    let mut bus = SlowMemory::new(i32::MAX as u32, 0, 0);
    let mut cpu = machine(CpuType::M68020, &[NOP, READ], &mut bus);
    let result = cpu.run_for_cycles(&mut bus, 100);
    assert_eq!(result.instructions, 2);
    assert_eq!(result.cycles, i32::MAX);
}

#[test]
fn trace_after_max_wait() {
    let mut bus = SlowMemory::new(i32::MAX as u32, 0, 0);
    let mut cpu = machine(CpuType::M68020, &[READ], &mut bus);
    cpu.set_sr(0xa700);
    assert_eq!(cpu.execute(&mut bus, 1), i32::MAX);
}

#[test]
fn trace_after_max_wait_step() {
    let mut bus = SlowMemory::new(i32::MAX as u32, 0, 0);
    let mut cpu = machine(CpuType::M68020, &[READ], &mut bus);
    cpu.set_sr(0xa700);
    assert_eq!(cpu.step(&mut bus), StepResult::Ok { cycles: i32::MAX });
}

#[test]
fn trace_after_max_wait_hle() {
    let mut bus = SlowMemory::new(i32::MAX as u32, 0, 0);
    let mut cpu = machine(CpuType::M68020, &[READ], &mut bus);
    cpu.set_sr(0xa700);
    assert_eq!(step(&mut cpu, &mut bus), i32::MAX);
}
