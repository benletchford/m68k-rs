//! The wait states a host reports for the 68020 and 68030, see
//! `AddressBus::take_data_stall`.

use m68k::core::memory::{AddressBus, DataStall};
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
        self.wait += std::mem::replace(&mut self.pending, self.write);
        self.write_word(a, (v >> 16) as u16);
        self.write_word(a + 2, v as u16);
    }
    fn instruction_fetch_stall_cycles(&self) -> u32 {
        self.fetch
    }
    fn take_data_stall(&mut self) -> DataStall {
        let mut stall = DataStall::default();
        stall.wait = std::mem::take(&mut self.wait);
        stall.write = std::mem::take(&mut self.pending);
        stall
    }
}

/// What each instruction takes beyond its clocks without wait states.
fn extra(cpu_type: CpuType, code: &[u16], read: u32, write: u32, fetch: u32) -> Vec<i32> {
    let run = |mut bus: SlowMemory| {
        for (i, w) in code.iter().enumerate() {
            bus.write_word(CODE + 2 * i as u32, *w);
        }
        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(cpu_type);
        cpu.set_sr(0x2700);
        cpu.pc = CODE;
        cpu.dar[8] = 0x2000; // a0
        cpu.dar[15] = 0x3000;
        let step = |_| match cpu.step_with_hle_handler(&mut bus, &mut NoOpHleHandler) {
            StepResult::Ok { cycles } => cycles,
            other => panic!("{other:?}"),
        };
        (0..code.len()).map(step).collect::<Vec<_>>()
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
