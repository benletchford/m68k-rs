//! A 68030 PMOVE whose operand read is refused leaves the MMU register alone.

use m68k::core::memory::{AddressBus, BusFault, BusFaultKind};
use m68k::{CpuCore, CpuType, LinearMemoryBus, NoOpHleHandler};

const CODE: u32 = 0x0100;
const HANDLER: u32 = 0x0300;
const SSP: u32 = 0x1F00;
const OPERAND: u32 = 0x3000;

/// RAM in which reads of one longword raise a bus error.
struct FaultBus {
    ram: LinearMemoryBus,
    fault_at: Option<u32>,
}

impl FaultBus {
    fn check(&self, address: u32) -> Result<(), BusFault> {
        if self.fault_at == Some(address & !3) {
            return Err(BusFault {
                kind: BusFaultKind::BusError,
                address,
            });
        }
        Ok(())
    }
}

impl AddressBus for FaultBus {
    fn read_byte(&mut self, addr: u32) -> u8 {
        self.ram.read_byte(addr)
    }
    fn read_word(&mut self, addr: u32) -> u16 {
        self.ram.read_word(addr)
    }
    fn read_long(&mut self, addr: u32) -> u32 {
        self.ram.read_long(addr)
    }
    fn write_byte(&mut self, addr: u32, value: u8) {
        self.ram.write_byte(addr, value);
    }
    fn write_word(&mut self, addr: u32, value: u16) {
        self.ram.write_word(addr, value);
    }
    fn write_long(&mut self, addr: u32, value: u32) {
        self.ram.write_long(addr, value);
    }
    fn try_read_word(&mut self, addr: u32) -> Result<u16, BusFault> {
        self.check(addr)?;
        Ok(self.ram.read_word(addr))
    }
    fn try_read_long(&mut self, addr: u32) -> Result<u32, BusFault> {
        self.check(addr)?;
        Ok(self.ram.read_long(addr))
    }
}

fn mmu_registers(cpu: &CpuCore) -> [u32; 8] {
    [
        cpu.mmu_tc,
        cpu.mmu_srp_limit,
        cpu.mmu_srp_aptr,
        cpu.mmu_crp_limit,
        cpu.mmu_crp_aptr,
        cpu.mmu_tt0,
        cpu.mmu_tt1,
        cpu.mmu_sr,
    ]
}

#[test]
fn refused_operand_keeps_the_register_until_the_restart() {
    // Extension word, operand offset that faults, expected registers after
    // the restart (index and value).
    type Case = (&'static str, u16, u32, &'static [(usize, u32)]);
    let cases: [Case; 8] = [
        ("TC", 0x4000, 0, &[(0, 0x0012_3450)]),
        ("SRP limit", 0x4800, 0, &[(1, 0x0012_3450), (2, 0x6000)]),
        ("SRP address", 0x4800, 4, &[(1, 0x0012_3450), (2, 0x6000)]),
        ("CRP limit", 0x4C00, 0, &[(3, 0x0012_3450), (4, 0x6000)]),
        ("CRP address", 0x4C00, 4, &[(3, 0x0012_3450), (4, 0x6000)]),
        ("TT0", 0x0800, 0, &[(5, 0x0012_3450)]),
        ("TT1", 0x0C00, 0, &[(6, 0x0012_3450)]),
        ("MMUSR", 0x6000, 0, &[(7, 0x0012)]),
    ];
    for (name, extension, fault_offset, loaded) in cases {
        let mut bus = FaultBus {
            ram: LinearMemoryBus::new(0x4000),
            fault_at: Some(OPERAND + fault_offset),
        };
        bus.write_long(2 * 4, HANDLER);
        bus.write_word(HANDLER, 0x4E73); // RTE
        bus.write_word(CODE, 0xF010); // PMOVE (A0),<register>
        bus.write_word(CODE + 2, extension);
        bus.write_long(OPERAND, 0x0012_3450);
        bus.write_long(OPERAND + 4, 0x6000);

        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68030);
        cpu.set_sr(0x2700);
        cpu.set_a(7, SSP);
        cpu.set_a(0, OPERAND);
        cpu.pc = CODE;
        cpu.mmu_tc = 0x00C0_7760;
        cpu.mmu_srp_limit = 0x7FFF_0002;
        cpu.mmu_srp_aptr = 0x1110;
        cpu.mmu_crp_limit = 0x7FFF_0003;
        cpu.mmu_crp_aptr = 0x2220;
        cpu.mmu_tt0 = 0x3330;
        cpu.mmu_tt1 = 0x4440;
        cpu.mmu_sr = 0x5;
        let before = mmu_registers(&cpu);

        let _ = cpu.step_with_hle_handler(&mut bus, &mut NoOpHleHandler);
        assert_eq!(cpu.pc, HANDLER, "{name}: bus error taken");
        assert_eq!(mmu_registers(&cpu), before, "{name}: registers kept");

        // The handler repairs the operand; the restart loads the register.
        bus.fault_at = None;
        for _ in 0..2 {
            let _ = cpu.step_with_hle_handler(&mut bus, &mut NoOpHleHandler);
        }
        let mut expected = before;
        for &(index, value) in loaded {
            expected[index] = value;
        }
        assert_eq!(cpu.pc, CODE + 4, "{name}: restarted and completed");
        assert_eq!(mmu_registers(&cpu), expected, "{name}: loaded on restart");
    }
}
