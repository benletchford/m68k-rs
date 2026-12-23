// SPDX-License-Identifier: MIT

//! MC68000UM, Interrupt Processing and Double Bus Fault, M68000PRM, STOP.
//! Compare the two single-step paths with the 0.19.0 cycle executor
//! (ff2b674). Interrupt entry must not retire the first handler instruction.

use m68k::{AddressBus, CpuCore, CpuType, LinearMemoryBus, NoOpHleHandler, StepResult};

fn fixture(model: CpuType, sr: u16) -> (CpuCore, LinearMemoryBus) {
    let mut bus = LinearMemoryBus::new(0x1000);
    bus.write_long(26 * 4, 0x200);
    bus.write_word(0x200, 0x7007); // MOVEQ #7,D0
    bus.write_word(0x100, 0x4e72); // STOP
    bus.write_word(0x102, sr);
    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(model);
    cpu.set_sr(0x2000);
    cpu.set_sp(0x1000);
    cpu.pc = 0x100;
    let stop = cpu.step(&mut bus);
    if model == CpuType::M68000 {
        assert_eq!(stop.cycles(), Some(4));
    }
    assert!(cpu.is_stopped());
    assert_eq!(cpu.pc, 0x104);
    (cpu, bus)
}

fn step(cpu: &mut CpuCore, bus: &mut LinearMemoryBus, hle: bool) -> StepResult {
    if hle {
        cpu.step_with_hle_handler(bus, &mut NoOpHleHandler)
    } else {
        cpu.step(bus)
    }
}

#[test]
fn irq_entry_wakes_stop_and_accounts_for_the_frame_before_dispatch() {
    for model in [CpuType::M68000, CpuType::M68020] {
        let (mut reference, mut memory) = fixture(model, 0x2000);
        reference.set_irq(2);
        let cycles = reference.execute(&mut memory, 1);
        assert_eq!(cycles, 44);
        for hle in [false, true] {
            let (mut cpu, mut bus) = fixture(model, 0x2000);
            assert!(matches!(step(&mut cpu, &mut bus, hle), StepResult::Stopped));
            cpu.set_irq(2);
            assert_eq!(step(&mut cpu, &mut bus, hle).cycles(), Some(cycles));
            assert_eq!(cpu.pc, 0x200);
            assert_eq!(cpu.dar, reference.dar);
            assert_eq!(cpu.int_level, 0);
            assert_eq!(cpu.get_sr(), 0x2200);
            assert_eq!(bus.as_slice(), memory.as_slice());
            assert_eq!(bus.read_long(cpu.sp() + 2), 0x104);
            step(&mut cpu, &mut bus, hle);
            assert_eq!(cpu.dar[0], 7);
        }
    }
}

#[test]
fn a_masked_irq_or_halt_does_not_enter_the_handler() {
    for hle in [false, true] {
        let (mut cpu, mut bus) = fixture(CpuType::M68000, 0x2200);
        cpu.set_irq(2);
        assert!(matches!(step(&mut cpu, &mut bus, hle), StepResult::Stopped));
        cpu.halt();
        cpu.set_irq(7);
        assert!(matches!(step(&mut cpu, &mut bus, hle), StepResult::Stopped));
        cpu.execute(&mut bus, 1);
        assert_eq!(cpu.sp(), 0x1000);
        assert_eq!(cpu.pc, 0x104);
        assert!(cpu.is_halted());
    }
}

// The 68060 HALT opcode must enter the same reset-only state as halt().
#[test]
fn m68060_halt_ignores_level_seven_until_reset() {
    for hle in [false, true] {
        let mut bus = LinearMemoryBus::new(0x1000);
        bus.write_long(0, 0x1000);
        bus.write_long(4, 0x100);
        bus.write_long(31 * 4, 0x200);
        bus.write_word(0x100, 0x4ac8); // HALT
        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68060);
        cpu.set_sr(0x2000);
        cpu.set_sp(0x1000);
        cpu.pc = 0x100;
        step(&mut cpu, &mut bus, hle);
        assert_eq!(cpu.pc, 0x102);
        cpu.set_irq(7);
        assert!(matches!(step(&mut cpu, &mut bus, hle), StepResult::Stopped));
        assert!(cpu.is_halted());
        assert!(!cpu.is_stopped());
        assert_eq!(cpu.sp(), 0x1000);
        assert_eq!(cpu.pc, 0x102);
        cpu.reset(&mut bus);
        assert!(!cpu.is_halted());
        assert_eq!(cpu.pc, 0x100);
    }
}

// An untaken conditional branch still charges the cost of a pending IRQ.
#[test]
fn untaken_branch_keeps_pending_irq_on_the_default_bus() {
    for (opcode, next_pc, clocks) in [(0x6700, 0x104, 12), (0x6702, 0x102, 8)] {
        let mut bus = LinearMemoryBus::new(0x1000);
        bus.write_long(26 * 4, 0x200);
        bus.write_word(0x100, opcode);
        bus.write_word(0x102, 4);
        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68000);
        cpu.set_sr(0x2000); // Z clear, BEQ falls through
        cpu.set_sp(0x1000);
        cpu.pc = 0x100;
        cpu.set_irq(2);
        assert_eq!(cpu.step(&mut bus).cycles(), Some(clocks + 44));
        assert_eq!(bus.read_long(cpu.sp() + 2), next_pc);
        assert_eq!(cpu.pc, 0x200);
    }
}

// Upstream exception_frame_matrix_tests::autovector_interrupt_frames_and_masking
// (ff2b674). A running CPU samples IPL at retirement, stacking the next PC.
#[test]
fn running_irq_stacks_the_next_pc_and_includes_entry_cycles() {
    for hle in [false, true] {
        let mut bus = LinearMemoryBus::new(0x1000);
        bus.write_long(26 * 4, 0x200);
        bus.write_word(0x100, 0x4e71); // NOP
        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68000);
        cpu.set_sr(0x2000);
        cpu.set_sp(0x1000);
        cpu.pc = 0x100;
        cpu.set_irq(2);
        let cycles = step(&mut cpu, &mut bus, hle).cycles();
        assert_eq!(bus.read_long(cpu.sp() + 2), 0x102);
        assert_eq!(cpu.pc, 0x200);
        assert_eq!(cycles, Some(4 + 44));
    }
}

#[test]
fn batch_wakes_stop_without_charging_entry_as_an_instruction() {
    for model in [CpuType::M68000, CpuType::M68040] {
        let (mut cpu, mut bus) = fixture(model, 0x2000);
        cpu.set_irq(2);
        assert_eq!(cpu.run_batch(&mut bus, 0, &[]).instructions, 0);
        assert!(cpu.is_stopped());
        assert_eq!(cpu.run_batch(&mut bus, 1, &[]).instructions, 1);
        assert_eq!(cpu.dar[0], 7);
        assert_eq!(bus.read_long(cpu.sp() + 2), 0x104);
        let (mut cpu, mut bus) = fixture(model, 0x2200);
        cpu.set_irq(2);
        assert_eq!(cpu.run_batch(&mut bus, 1, &[]).instructions, 0);
        cpu.halt();
        cpu.set_irq(7);
        assert_eq!(cpu.run_batch(&mut bus, 1, &[]).instructions, 0);
        assert_eq!(cpu.pc, 0x104);
    }
}

#[test]
fn batch_checks_stop_privilege_before_the_first_handler_instruction() {
    let (mut cpu, mut bus) = fixture(CpuType::M68000, 0);
    bus.write_long(8 * 4, 0x200);
    // Entry does not retire an instruction. Watch only after MOVEQ.
    let result = cpu.run_batch(&mut bus, 2, &[0x200, 0x202]);
    assert_eq!(result.instructions, 1);
    assert_eq!(result.exit, m68k::BatchExit::WatchedPc { pc: 0x202 });
    assert_eq!(cpu.dar[0], 7);
    assert_eq!(bus.read_long(cpu.sp() + 2), 0x100);
}
