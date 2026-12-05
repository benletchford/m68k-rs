//! Decoded memory ops under a tracked window (`AddressBus::tracked_mem`).
//!
//! The oracle is the bus: it counts every store and copy notification that
//! reaches it. Interpreted stores must reach the bus exactly as often as the
//! guest stores, except where the bus's inline store filter clears the page,
//! and guest RAM must hold the same bytes either way.
use crate::core::cpu::CpuCore;
use crate::core::memory::{AddressBus, TrackedMem};
use crate::core::types::CpuType;

const RAM: usize = 0x1_0000;
const PAGES: usize = RAM >> 12;
const LOOP: u32 = 0x1000;
const DST: u32 = 0x4000;
const SRC: u32 = 0x5000;

struct Bus {
    ram: Vec<u8>,
    filter: Option<Vec<u8>>,
    writes: usize,
    copies: usize,
}

impl Bus {
    fn new(program: &[u16], filter: Option<Vec<u8>>) -> Self {
        let mut ram = vec![0u8; RAM];
        for (i, word) in program.iter().enumerate() {
            let at = LOOP as usize + 2 * i;
            ram[at..at + 2].copy_from_slice(&word.to_be_bytes());
        }
        ram[SRC as usize..SRC as usize + 4].copy_from_slice(&0x1234_5678u32.to_be_bytes());
        Self {
            ram,
            filter,
            writes: 0,
            copies: 0,
        }
    }
    fn long(&self, address: u32) -> u32 {
        let a = address as usize;
        u32::from_be_bytes(self.ram[a..a + 4].try_into().unwrap())
    }
    fn store(&mut self, address: u32, value: u32, bytes: u32) {
        self.writes += 1;
        for i in 0..bytes {
            self.ram[(address + i) as usize] = (value >> ((bytes - 1 - i) * 8)) as u8;
        }
    }
}

impl AddressBus for Bus {
    fn read_byte(&mut self, a: u32) -> u8 {
        self.ram[a as usize]
    }
    fn read_word(&mut self, a: u32) -> u16 {
        u16::from_be_bytes([self.ram[a as usize], self.ram[a as usize + 1]])
    }
    fn read_long(&mut self, a: u32) -> u32 {
        self.long(a)
    }
    fn write_byte(&mut self, a: u32, v: u8) {
        self.store(a, u32::from(v), 1);
    }
    fn write_word(&mut self, a: u32, v: u16) {
        self.store(a, u32::from(v), 2);
    }
    fn write_long(&mut self, a: u32, v: u32) {
        self.store(a, v, 4);
    }
    fn begin_memory_copy(&mut self, _source: u32, _bytes: u32) -> bool {
        self.copies += 1;
        false
    }
    fn tracked_mem(&mut self) -> Option<TrackedMem> {
        Some(TrackedMem {
            // A cleared filter page is written through this pointer, so
            // it must carry write provenance.
            ptr: self.ram.as_mut_ptr().cast_const(),
            base: 0,
            len: RAM as u32,
        })
    }
    fn tracked_store_filter(&mut self) -> *const u8 {
        self.filter
            .as_deref()
            .map_or(std::ptr::null(), <[u8]>::as_ptr)
    }
}

/// `move.l d0,(a0) / addq.l #1,d0 / bra.s loop`: one register-to-memory
/// store per iteration.
const STORE: [u16; 3] = [0x2080, 0x5280, 0x60fa];
/// `move.l (a1),(a0) / addq.l #1,d0 / bra.s loop`: one memory-to-memory
/// store per iteration.
const COPY: [u16; 3] = [0x2091, 0x5280, 0x60fa];
/// Iterations run. Native builds may compile the loop within them; the
/// assertions hold for native traces too, which use the same filter.
const ITERATIONS: u32 = 4;

fn run(program: &[u16], filter: Option<Vec<u8>>) -> (Bus, CpuCore) {
    let mut bus = Bus::new(program, filter);
    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(CpuType::M68040);
    cpu.set_sr(0x2700);
    cpu.pc = LOOP;
    cpu.set_a(0, DST);
    cpu.set_a(1, SRC);
    cpu.set_a(7, 0x8000);
    cpu.dar[0] = 0xCAFE_0000;
    let result = cpu.run_batch(&mut bus, 3 * ITERATIONS, &[]);
    assert_eq!(result.instructions, 3 * ITERATIONS);
    (bus, cpu)
}

fn filter_marking(page: Option<usize>) -> Option<Vec<u8>> {
    let mut filter = vec![0u8; 1 + PAGES + 1];
    if let Some(page) = page {
        filter[1 + page] = 1;
    }
    Some(filter)
}

#[test]
fn interpreted_stores_reach_the_bus_without_a_filter() {
    let (bus, cpu) = run(&STORE, None);
    assert_eq!(bus.writes, ITERATIONS as usize);
    assert_eq!(bus.long(DST), 0xCAFE_0000 + ITERATIONS - 1);
    assert_eq!(cpu.dar[0], 0xCAFE_0000 + ITERATIONS);
}

#[test]
fn interpreted_stores_reach_the_bus_on_a_marked_page() {
    let (bus, _) = run(&STORE, filter_marking(Some((DST >> 12) as usize)));
    assert_eq!(bus.writes, ITERATIONS as usize);
    assert_eq!(bus.long(DST), 0xCAFE_0000 + ITERATIONS - 1);
}

#[test]
fn interpreted_stores_skip_the_bus_on_a_cleared_page() {
    // Another page is marked: only the stored page's byte matters.
    let (bus, _) = run(&STORE, filter_marking(Some((SRC >> 12) as usize)));
    assert_eq!(bus.writes, 0);
    assert_eq!(bus.long(DST), 0xCAFE_0000 + ITERATIONS - 1);
}

#[test]
fn interpreted_stores_reach_the_bus_while_the_global_byte_is_set() {
    let mut filter = filter_marking(None);
    filter.as_mut().unwrap()[0] = 1;
    let (bus, _) = run(&STORE, filter);
    assert_eq!(bus.writes, ITERATIONS as usize);
}

#[test]
fn a_store_across_a_page_boundary_needs_both_pages_cleared() {
    // `move.l d0,(a0)` at the last two bytes of the destination page.
    let mut bus = Bus::new(&STORE, filter_marking(Some((DST >> 12) as usize + 1)));
    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(CpuType::M68040);
    cpu.set_sr(0x2700);
    cpu.pc = LOOP;
    cpu.set_a(0, DST + 0xFFE);
    cpu.set_a(7, 0x8000);
    cpu.dar[0] = 0xCAFE_F00D;
    cpu.run_batch(&mut bus, 1, &[]);
    assert_eq!(bus.writes, 1);
    assert_eq!(bus.long(DST + 0xFFE), 0xCAFE_F00D);
}

#[test]
fn interpreted_memory_to_memory_moves_keep_their_copy_notifications() {
    // The destination page is marked, so every store and its copy
    // notification must reach the bus, from the interpreter or from a
    // native trace alike.
    let (bus, _) = run(&COPY, filter_marking(Some((DST >> 12) as usize)));
    assert_eq!(bus.copies, ITERATIONS as usize);
    assert_eq!(bus.writes, ITERATIONS as usize);
    assert_eq!(bus.long(DST), 0x1234_5678);
}

#[test]
fn a_copy_from_a_marked_page_keeps_its_copy_notification() {
    // Only the source page is marked. A direct store into the cleared
    // destination would lose the bus's copy notification, which describes
    // where the bytes came from (`AddressBus::tracked_store_filter`).
    let (bus, _) = run(&COPY, filter_marking(Some((SRC >> 12) as usize)));
    assert_eq!(bus.copies, ITERATIONS as usize);
    assert_eq!(bus.writes, ITERATIONS as usize);
    assert_eq!(bus.long(DST), 0x1234_5678);
}
