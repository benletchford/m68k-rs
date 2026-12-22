//! `run_batch` decodes common instructions ahead of ordinary dispatch. It must
//! refuse every encoding that `step` refuses.

use m68k::core::memory::LinearMemoryBus;
use m68k::{AddressBus, BatchExit, CpuCore, CpuType, StepResult};

const CODE: u32 = 0x1000;
const HANDLER: u32 = 0x0800;

/// Memory with every vector pointing at `HANDLER` and `opcode` at `CODE`.
fn image(opcode: u16) -> Vec<u8> {
    let mut image = vec![0; 0x4000];
    for vector in (0..0x400).step_by(4) {
        image[vector..vector + 4].copy_from_slice(&HANDLER.to_be_bytes());
    }
    image[CODE as usize..][..2].copy_from_slice(&opcode.to_be_bytes());
    image
}

fn cpu(cpu_type: CpuType) -> CpuCore {
    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(cpu_type);
    cpu.set_sr(0x2700);
    for reg in 0..8 {
        cpu.set_d(reg, 0x0101_0101 * (reg as u32 + 1));
        cpu.set_a(reg, 0x2000 + 0x100 * reg as u32);
    }
    cpu.pc = CODE;
    cpu
}

/// Every opcode that `step` refuses, `run_batch` must refuse too. The other
/// direction needs no check: what the batch does not decode itself goes to the
/// dispatcher that `step` uses.
fn assert_batch_refuses_what_step_refuses(cpu_type: CpuType) {
    let blank = image(0);
    let mut step_bus = LinearMemoryBus::from_vec(blank.clone());
    let mut batch_bus = LinearMemoryBus::from_vec(blank.clone());
    let mut stepped = cpu(cpu_type);
    let mut batched = cpu(cpu_type);
    let mut refused = 0;
    let mut wrong = Vec::new();
    for opcode in 0..=u16::MAX {
        step_bus.write_word(CODE, opcode);
        stepped.pc = CODE;
        if !matches!(
            stepped.step(&mut step_bus),
            StepResult::IllegalInstruction { .. }
        ) {
            // It ran, and may have changed anything.
            stepped = cpu(cpu_type);
            step_bus = LinearMemoryBus::from_vec(blank.clone());
            continue;
        }
        refused += 1;
        batch_bus.write_word(CODE, opcode);
        batched.pc = CODE;
        let result = batched.run_batch(&mut batch_bus, 1, &[]);
        if result.exit != (BatchExit::IllegalInstruction { opcode }) {
            wrong.push(format!("{opcode:04X}"));
            batched = cpu(cpu_type);
            batch_bus = LinearMemoryBus::from_vec(blank.clone());
        }
    }
    assert!(
        refused > 5000,
        "{cpu_type:?}: only {refused} illegal opcodes"
    );
    assert!(
        wrong.is_empty(),
        "{cpu_type:?}: run_batch executes {} illegal opcodes, first {:?}",
        wrong.len(),
        &wrong[..wrong.len().min(16)]
    );
}

#[test]
fn batch_refuses_what_step_refuses_on_every_cpu() {
    for cpu_type in [
        CpuType::M68000,
        CpuType::M68010,
        CpuType::M68EC020,
        CpuType::M68020,
        CpuType::M68EC030,
        CpuType::M68030,
        CpuType::M68EC040,
        CpuType::M68LC040,
        CpuType::M68040,
        CpuType::SCC68070,
        CpuType::M68060,
    ] {
        assert_batch_refuses_what_step_refuses(cpu_type);
    }
}

#[test]
fn register_operations_without_an_encoding_trap_in_a_batch() {
    // (operation, opcode with the operand registers clear)
    let illegal = [
        ("MOVE.B An,Dn", 0x1008),
        ("ADDQ.B #n,An", 0x5008),
        ("SUBQ.B #n,An", 0x5108),
        ("MOVEQ with bit 8 set", 0x7100),
        ("OR.B An,Dn", 0x8008),
        ("OR.W An,Dn", 0x8048),
        ("OR.L An,Dn", 0x8088),
        ("SUB.B An,Dn", 0x9008),
        ("CMP.B An,Dn", 0xB008),
        ("AND.B An,Dn", 0xC008),
        ("AND.W An,Dn", 0xC048),
        ("AND.L An,Dn", 0xC088),
        ("ADD.B An,Dn", 0xD008),
    ];
    for cpu_type in [CpuType::M68000, CpuType::M68020, CpuType::M68040] {
        for (name, base) in illegal {
            // Both register fields: bits 11 to 9 and bits 2 to 0.
            for opcode in (0..64).map(|n: u16| base | (n >> 3) << 9 | (n & 7)) {
                let mut bus = LinearMemoryBus::from_vec(image(opcode));
                let mut batch_cpu = cpu(cpu_type);
                let before = batch_cpu.dar;
                let result = batch_cpu.run_batch(&mut bus, 1, &[]);
                assert_eq!(
                    (result.exit, result.instructions),
                    (BatchExit::IllegalInstruction { opcode }, 0),
                    "{name} ({opcode:04X}) on {cpu_type:?}"
                );
                assert_eq!(batch_cpu.dar, before, "{name} ({opcode:04X})");
            }
        }
    }
}

#[test]
fn neighbouring_register_operations_still_run_in_a_batch() {
    let legal = [
        ("MOVE.W A2,D1", 0x320A),
        ("MOVE.B D2,D1", 0x1202),
        ("ADDQ.W #8,A2", 0x504A),
        ("SUBQ.B #1,D2", 0x5302),
        ("MOVEQ #1,D1", 0x7201),
        ("OR.B D2,D1", 0x8202),
        ("SUB.W A2,D1", 0x924A),
        ("CMP.L A2,D1", 0xB28A),
        ("AND.L D2,D1", 0xC282),
        ("EXG A1,A2", 0xC34A),
        ("ADD.W A2,D1", 0xD24A),
    ];
    for (name, opcode) in legal {
        let mut buses = [(); 2].map(|()| LinearMemoryBus::from_vec(image(opcode)));
        let (mut stepped, mut batched) = (cpu(CpuType::M68000), cpu(CpuType::M68000));
        assert!(
            matches!(stepped.step(&mut buses[0]), StepResult::Ok { .. }),
            "{name}"
        );
        let result = batched.run_batch(&mut buses[1], 1, &[]);
        assert_eq!(result.exit, BatchExit::BudgetExhausted, "{name}");
        assert_eq!(
            (batched.dar, batched.pc, batched.get_sr()),
            (stepped.dar, stepped.pc, stepped.get_sr()),
            "{name}"
        );
    }
}
