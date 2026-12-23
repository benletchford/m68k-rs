// SPDX-License-Identifier: MIT

use m68k::{AddressBus, CpuCore, CpuType, LinearMemoryBus, NoOpHleHandler, StepResult};

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Read(u32),
    Fallthrough(u8),
}

struct TimedBus {
    events: Vec<Event>,
    memory: LinearMemoryBus,
    pins: Option<u8>,
    sample: Option<u8>,
    stop_polls: u8,
}

impl AddressBus for TimedBus {
    fn read_byte(&mut self, a: u32) -> u8 {
        self.memory.read_byte(a)
    }
    fn read_word(&mut self, a: u32) -> u16 {
        self.events.push(Event::Read(a));
        if let Some(level) = self.pins {
            self.sample = Some(level);
        }
        self.memory.read_word(a)
    }
    fn read_long(&mut self, a: u32) -> u32 {
        self.memory.read_long(a)
    }
    fn write_byte(&mut self, a: u32, v: u8) {
        self.memory.write_byte(a, v);
    }
    fn ipl_branch_fallthrough(&mut self, displacement_byte: u8) {
        self.events.push(Event::Fallthrough(displacement_byte));
    }
    fn write_word(&mut self, a: u32, v: u16) {
        self.memory.write_word(a, v);
    }
    fn write_long(&mut self, a: u32, v: u32) {
        self.memory.write_long(a, v);
    }
    fn begin_instruction_fetches(&mut self) {
        self.sample = None;
    }
    fn ipl_hold_sample(&mut self) {
        // The device deasserts its request just after the polling access.
        self.pins = Some(0);
    }
    fn enter_stop_68000(&mut self) -> u8 {
        // Level 2 arrives after the last fetch, at the first STOP poll.
        self.stop_polls += 1;
        self.sample = Some(2);
        8
    }
    fn sampled_ipl(&self) -> Option<u8> {
        self.sample
    }
}

fn fixture(opcode: u16, pins: Option<u8>) -> (CpuCore, TimedBus) {
    let mut memory = LinearMemoryBus::new(0x1000);
    memory.write_long(26 * 4, 0x200);
    memory.write_word(0x100, opcode);
    memory.write_word(0x102, 0x4e71); // NOP
    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(CpuType::M68000);
    cpu.set_sr(0x2000);
    cpu.set_sp(0x1000);
    cpu.pc = 0x100;
    (
        cpu,
        TimedBus {
            events: Vec::new(),
            memory,
            pins,
            sample: None,
            stop_polls: 0,
        },
    )
}

#[test]
fn stop_wake_can_stack_a_second_interrupt_before_handler_dispatch() {
    for hle in [false, true] {
        for level in [1, 2, 3, 7] {
            let (mut cpu, mut bus) = fixture(0x4e71, Some(level));
            if level > 2 {
                bus.memory.write_long((24 + u32::from(level)) * 4, 0x300);
            }
            cpu.stop(0x2000);
            cpu.set_irq(2);
            let clocks = step(&mut cpu, &mut bus, hle).cycles();
            if level > 2 {
                assert_eq!(clocks, Some(88));
                assert_eq!(cpu.pc, 0x300);
                assert_eq!(bus.memory.read_word(cpu.sp()), 0x2200);
                assert_eq!(bus.memory.read_long(cpu.sp() + 2), 0x200);
            } else {
                assert_eq!(clocks, Some(44));
                assert_eq!(cpu.pc, 0x200);
            }
            assert_eq!(bus.memory.read_long(0xffc), 0x100);
        }
    }
}

fn step(cpu: &mut CpuCore, bus: &mut TimedBus, hle: bool) -> StepResult {
    if hle {
        cpu.step_with_hle_handler(bus, &mut NoOpHleHandler)
    } else {
        cpu.step(bus)
    }
}

#[test]
fn single_step_distinguishes_a_missing_ipl_sample_from_level_zero() {
    for hle in [false, true] {
        for (initial, sampled, clocks, pc) in [
            (0, Some(2), 48, 0x200),
            (2, Some(0), 4, 0x102),
            (2, None, 48, 0x200),
            (0, None, 4, 0x102),
        ] {
            let (mut cpu, mut bus) = fixture(0x4e71, sampled); // NOP
            cpu.set_irq(initial);
            assert_eq!(step(&mut cpu, &mut bus, hle).cycles(), Some(clocks));
            assert_eq!(cpu.pc, pc);
        }
    }
}

#[test]
fn branch_fallthrough_precedes_the_first_refill_read() {
    use Event::{Fallthrough, Read};
    for hle in [false, true] {
        // Start with a full queue and Z clear. A true DBcc refills while
        // consuming the extension. An expired DBF first discards a read.
        for (opcode, counter, pc, expected) in [
            (0x6702, 0, 0x102, &[Fallthrough(2), Read(0x104)][..]),
            (
                0x6700,
                0,
                0x104,
                &[Fallthrough(0), Read(0x104), Read(0x106)],
            ),
            (0x67ff, 0, 0x102, &[Fallthrough(0xff), Read(0x104)]),
            (0x6602, 0, 0x104, &[Read(0x104), Read(0x106)]),
            (
                0x50c8,
                1,
                0x104,
                &[Fallthrough(0), Read(0x104), Read(0x106)],
            ),
            (0x51c8, 1, 0x106, &[Read(0x106), Read(0x108)]),
            (
                0x51c8,
                0,
                0x104,
                &[Read(0x104), Fallthrough(0), Read(0x104), Read(0x106)],
            ),
        ] {
            let (mut cpu, mut bus) = fixture(opcode, None);
            cpu.dar[0] = counter;
            bus.memory.write_word(0x102, 4);
            cpu.full_prefetch(&mut bus);
            bus.events.clear();
            step(&mut cpu, &mut bus, hle);
            assert_eq!(cpu.pc, pc, "opcode {opcode:04x}");
            assert_eq!(
                bus.events, expected,
                "opcode {opcode:04x}, counter {counter}"
            );
        }
    }
}

#[test]
fn consecutive_fallthroughs_each_mark_their_own_refill() {
    use Event::{Fallthrough, Read};
    for hle in [false, true] {
        let (mut cpu, mut bus) = fixture(0x6700, None);
        bus.memory.write_word(0x102, 4);
        bus.memory.write_word(0x104, 0x6702);
        cpu.full_prefetch(&mut bus);
        bus.events.clear();
        step(&mut cpu, &mut bus, hle);
        step(&mut cpu, &mut bus, hle);
        assert_eq!(cpu.pc, 0x106);
        assert_eq!(
            bus.events,
            [
                Fallthrough(0),
                Read(0x104),
                Read(0x106),
                Fallthrough(2),
                Read(0x108)
            ]
        );
    }
}

#[test]
fn m68010_fallthroughs_do_not_signal_the_m68000_hook() {
    for hle in [false, true] {
        for opcode in [0x6702, 0x6700, 0x50c8, 0x51c8] {
            let (mut cpu, mut bus) = fixture(opcode, None);
            cpu.set_cpu_type(CpuType::M68010);
            cpu.dar[0] = 0;
            bus.memory.write_word(0x102, 4);
            step(&mut cpu, &mut bus, hle);
            assert_eq!(cpu.pc, if opcode == 0x6702 { 0x102 } else { 0x104 });
            assert!(bus.events.iter().all(|e| matches!(e, Event::Read(_))));
        }
    }
}

#[test]
fn interrupt_entry_uses_the_held_level_even_if_the_request_drops() {
    for hle in [false, true] {
        // NOT.L D0 polls on the final prefetch, before two internal clocks.
        let (mut cpu, mut bus) = fixture(0x4680, Some(2));
        let result = step(&mut cpu, &mut bus, hle);
        assert_eq!(bus.pins, Some(0));
        assert_eq!(result.cycles(), Some(6 + 44));
        assert_eq!(cpu.pc, 0x200);
        assert_eq!(bus.memory.read_long(cpu.sp() + 2), 0x102);
    }
}

#[test]
fn second_nop_without_a_poll_does_not_reuse_the_first_sample() {
    for hle in [false, true] {
        let (mut cpu, mut bus) = fixture(0x4e71, Some(0));
        cpu.set_irq(2);
        assert_eq!(step(&mut cpu, &mut bus, hle).cycles(), Some(4));
        assert_eq!(cpu.pc, 0x102);

        bus.pins = None;
        cpu.set_irq(2);
        assert_eq!(step(&mut cpu, &mut bus, hle).cycles(), Some(48));
        assert_eq!(cpu.pc, 0x200);
        assert_eq!(bus.memory.read_long(cpu.sp() + 2), 0x104);
    }
}

#[test]
fn stop_polls_with_the_new_mask_and_charges_the_bus_timing_once() {
    for hle in [false, true] {
        let (mut cpu, mut bus) = fixture(0x4e72, Some(0));
        cpu.set_sr(0x2700);
        bus.memory.write_word(0x102, 0x2000); // STOP unmasks level 2
        assert_eq!(step(&mut cpu, &mut bus, hle).cycles(), Some(8 + 44));
        assert_eq!(bus.stop_polls, 1);
        assert_eq!(cpu.pc, 0x200);
        assert_eq!(bus.memory.read_word(cpu.sp()), 0x2000);
        assert_eq!(bus.memory.read_long(cpu.sp() + 2), 0x104);

        let (mut cpu, mut bus) = fixture(0x4e72, Some(0));
        bus.memory.write_word(0x102, 0x2200); // STOP masks level 2
        assert_eq!(step(&mut cpu, &mut bus, hle).cycles(), Some(8));
        assert!(cpu.is_stopped());
        assert!(matches!(step(&mut cpu, &mut bus, hle), StepResult::Stopped));
        assert_eq!(bus.stop_polls, 1);
    }
}

#[test]
fn stop_poll_is_specific_to_privileged_68000_stop() {
    for hle in [false, true] {
        let (mut cpu, mut bus) = fixture(0x4e72, None);
        cpu.set_cpu_type(CpuType::M68010);
        bus.memory.write_word(0x102, 0x2000);
        step(&mut cpu, &mut bus, hle);
        assert!(cpu.is_stopped());
        assert_eq!(bus.stop_polls, 0);

        let (mut cpu, mut bus) = fixture(0x4e72, None);
        bus.memory.write_long(8 * 4, 0x300); // privilege violation
        cpu.set_sr(0);
        step(&mut cpu, &mut bus, hle);
        assert_eq!(cpu.pc, 0x300);
        assert_eq!(bus.stop_polls, 0);
    }
}
