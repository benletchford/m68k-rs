//! A 68040 instruction restarted after a write fault must not repeat what it
//! had already done.
//!
//! The 68040 goes on from the pending write (MC68040UM 8.4.6.7). The core
//! rolls the instruction back and runs it again, so what the first run read
//! and wrote has to survive the handler: Linux completes WB3 itself and
//! clears WB3S.V, Enforcer only clears it, a pager maps the page and leaves
//! the write to the CPU.

use m68k::core::memory::{AddressBus, BusFault, BusFaultKind, FastMem};
use m68k::{BatchExit, CpuCore, CpuType, NoOpHleHandler};

const SSP: u32 = 0x1F00;
const CODE: u32 = 0x0100;
const HANDLER: u32 = 0x0300;
const IRQ_HANDLER: u32 = 0x0400;
const ROOT_TABLE: u32 = 0x8000;
const PTR_TABLE: u32 = 0x8200;
const PAGE_TABLE: u32 = 0x8400;

/// Pages 5 and 6 are the data pages, on frames that are neither adjacent nor
/// identity-mapped. Pages 10 and 11 are writable aliases of them.
const DATA: u32 = 0x5000;
const PHYS_5: u32 = 0xD000;
const PHYS_6: u32 = 0xB000;
const PROTECTED: u32 = 5;
const WRITABLE: u32 = 1;

const BRA_SELF: u16 = 0x60FE;
const RTE: u16 = 0x4E73;
/// ANDI.W #$FF7F,($E,A7): clear WB3S.V.
const CLEAR_WB3S_V: [u16; 3] = [0x026F, 0xFF7F, 0x000E];
/// ADDQ.L #1,D7: count the faults.
const COUNT: u16 = 0x5287;

struct TestBus {
    mem: Vec<u8>,
    /// Physical longword whose writes raise a bus error.
    bad_write: Option<u32>,
    /// Let `run_batch` access the memory directly.
    window: bool,
    /// Physical address of a read-sensitive register, and what successive
    /// byte reads of it return.
    register: Option<(u32, Vec<u8>)>,
    register_reads: usize,
    writes: [usize; 3],
    /// End a batch once the word at this address has been fetched.
    stop_on_fetch: Option<u32>,
    stop: bool,
}

impl TestBus {
    fn check_write(&self, address: u32, size: u32) -> Result<(), BusFault> {
        match self.bad_write {
            Some(bad) if address < bad + 4 && bad < address + size => Err(BusFault {
                kind: BusFaultKind::BusError,
                address,
            }),
            _ => Ok(()),
        }
    }

    fn words(&mut self, address: u32, words: &[u16]) {
        for (i, word) in words.iter().enumerate() {
            self.write_word(address + 2 * i as u32, *word);
        }
    }

    fn map(&mut self, page: u32, descriptor: u32) {
        self.write_long(PAGE_TABLE + 4 * page, descriptor);
    }
}

impl AddressBus for TestBus {
    fn batch_boundary(&mut self, _retired: u32, _pc: u32, _sr: u16) -> bool {
        std::mem::take(&mut self.stop)
    }
    fn fast_mem(&mut self) -> Option<FastMem> {
        self.window.then_some(FastMem {
            ptr: self.mem.as_mut_ptr(),
            base: 0,
            len: self.mem.len() as u32,
        })
    }
    fn read_byte(&mut self, addr: u32) -> u8 {
        if let Some((register, values)) = &self.register
            && *register == addr
        {
            let value = values.get(self.register_reads).copied().unwrap_or(0x55);
            self.register_reads += 1;
            return value;
        }
        self.mem.get(addr as usize).copied().unwrap_or(0)
    }
    fn read_word(&mut self, addr: u32) -> u16 {
        self.stop |= self.stop_on_fetch == Some(addr);
        u16::from_be_bytes([self.read_byte(addr), self.read_byte(addr + 1)])
    }
    fn read_long(&mut self, addr: u32) -> u32 {
        u32::from(self.read_word(addr)) << 16 | u32::from(self.read_word(addr + 2))
    }
    fn write_byte(&mut self, addr: u32, value: u8) {
        if let Some(count) = self
            .writes
            .get_mut(addr.wrapping_sub(PHYS_5 + 0xffd) as usize)
        {
            *count += 1;
        }
        if let Some(byte) = self.mem.get_mut(addr as usize) {
            *byte = value;
        }
    }
    fn write_word(&mut self, addr: u32, value: u16) {
        let [high, low] = value.to_be_bytes();
        self.write_byte(addr, high);
        self.write_byte(addr + 1, low);
    }
    fn write_long(&mut self, addr: u32, value: u32) {
        self.write_word(addr, (value >> 16) as u16);
        self.write_word(addr + 2, value as u16);
    }
    fn try_write_byte(&mut self, addr: u32, value: u8) -> Result<(), BusFault> {
        self.check_write(addr, 1)?;
        self.write_byte(addr, value);
        Ok(())
    }
    fn try_write_word(&mut self, addr: u32, value: u16) -> Result<(), BusFault> {
        self.check_write(addr, 2)?;
        self.write_word(addr, value);
        Ok(())
    }
    fn try_write_long(&mut self, addr: u32, value: u32) -> Result<(), BusFault> {
        self.check_write(addr, 4)?;
        self.write_long(addr, value);
        Ok(())
    }
}

/// A supervisor-mode 68040 with translation on. `page_5` and `page_6` are the
/// low bits of the data pages' descriptors.
fn machine(page_5: u32, page_6: u32, code: &[u16], handler: &[u16]) -> (CpuCore, TestBus) {
    let mut bus = TestBus {
        mem: vec![0; 0x10000],
        bad_write: None,
        window: false,
        register: None,
        register_reads: 0,
        writes: [0; 3],
        stop_on_fetch: None,
        stop: false,
    };
    bus.write_long(ROOT_TABLE, PTR_TABLE | 2);
    bus.write_long(PTR_TABLE, PAGE_TABLE | 2);
    bus.map(0, WRITABLE);
    bus.map(1, 0x1000 | WRITABLE);
    bus.map(8, 0x8000 | WRITABLE);
    bus.map(5, PHYS_5 | page_5);
    bus.map(6, PHYS_6 | page_6);
    bus.map(10, PHYS_5 | WRITABLE);
    bus.map(11, PHYS_6 | WRITABLE);
    bus.write_long(2 * 4, HANDLER);
    bus.write_long(27 * 4, IRQ_HANDLER);
    bus.words(CODE, code);
    bus.words(HANDLER, handler);

    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(CpuType::M68040);
    cpu.mmu_crp_aptr = ROOT_TABLE;
    cpu.mmu_srp_aptr = ROOT_TABLE;
    cpu.mmu_tc = 0x8000;
    cpu.pmmu_enabled = true;
    cpu.set_sr(0x2700);
    cpu.set_a(7, SSP);
    cpu.set_a(0, DATA);
    cpu.pc = CODE;
    (cpu, bus)
}

fn step(cpu: &mut CpuCore, bus: &mut TestBus) {
    cpu.step_with_hle_handler(bus, &mut NoOpHleHandler);
}

#[derive(Debug, Clone, Copy)]
enum Runner {
    Step,
    Execute,
    Batch,
    BatchWindow,
}

const RUNNERS: [Runner; 4] = [
    Runner::Step,
    Runner::Execute,
    Runner::Batch,
    Runner::BatchWindow,
];

/// Run long enough for every test program to reach its closing BRA.
fn run(runner: Runner, cpu: &mut CpuCore, bus: &mut TestBus) {
    match runner {
        Runner::Step => (0..200).for_each(|_| step(cpu, bus)),
        Runner::Execute => {
            cpu.execute(bus, 4000);
        }
        Runner::Batch | Runner::BatchWindow => {
            // The window would bypass the bus errors and the register.
            bus.window = matches!(runner, Runner::BatchWindow)
                && bus.bad_write.is_none()
                && bus.register.is_none();
            cpu.run_batch(bus, 200, &[]);
        }
    }
}

/// Complete the write the way Linux does: map page 5 writable, store WB3D at
/// WB3A and clear WB3S.V.
fn linux_handler() -> Vec<u16> {
    let mut handler = vec![COUNT, 0x23FC]; // MOVE.L #descriptor,(page 5 slot).L
    handler.extend([0, (PHYS_5 | WRITABLE) as u16, 0, (PAGE_TABLE + 20) as u16]);
    handler.extend([0xF518, 0x226F, 0x0018, 0x22AF, 0x001C]); // PFLUSHA; MOVEA.L WB3A,A1; MOVE.L WB3D,(A1)
    handler.extend(CLEAR_WB3S_V);
    handler.push(RTE);
    handler
}

/// Map `page` writable and let the CPU finish the write.
fn pager(page: u32, frame: u32) -> Vec<u16> {
    let slot = PAGE_TABLE + 4 * page;
    vec![
        COUNT,
        0x23FC,
        0,
        (frame | WRITABLE) as u16,
        0,
        slot as u16,
        0xF518,
        RTE,
    ]
}

/// Discard the write.
fn absorb() -> Vec<u16> {
    let mut handler = vec![COUNT];
    handler.extend(CLEAR_WB3S_V);
    handler.push(RTE);
    handler
}

/// Condition codes come from the values the instruction first read, not from
/// what the handler stored.
#[test]
fn completed_write_keeps_the_condition_codes() {
    // Name, opcode, D0, memory before; memory and CCR after.
    let cases = [
        ("ADD.L D0,(A0)", 0xD190, 1, 0xFFFF_FFFFu32, 0, 0x15),
        ("SUBQ.L #1,(A0)", 0x5390, 0, 2, 1, 0x00),
        ("NOT.L (A0)", 0x4690, 0, 0xFFFF_FFFF, 0, 0x04),
    ];
    for runner in RUNNERS {
        for (name, opcode, d0, before, after, ccr) in cases {
            let code = [opcode, 0x42C6, BRA_SELF]; // MOVE CCR,D6
            let (mut cpu, mut bus) = machine(PROTECTED, WRITABLE, &code, &linux_handler());
            bus.write_long(PHYS_5, before);
            cpu.set_d(0, d0);
            run(runner, &mut cpu, &mut bus);
            assert_eq!(cpu.d(7), 1, "{runner:?} {name}: one fault");
            assert_eq!(bus.read_long(PHYS_5), after, "{runner:?} {name}: memory");
            assert_eq!(cpu.d(6) as u16, ccr, "{runner:?} {name}: CCR");
        }
    }
}

/// The destination of a MOVE may overlap its source.
#[test]
fn completed_overlapping_move_keeps_the_condition_codes() {
    for runner in RUNNERS {
        let code = [0x2150, 0x0002, 0x42C6, BRA_SELF]; // MOVE.L (A0),(2,A0)
        let (mut cpu, mut bus) = machine(PROTECTED, WRITABLE, &code, &linux_handler());
        bus.write_long(PHYS_5, 0x8000);
        step(&mut cpu, &mut bus);
        let stacked_pc = bus.read_long(cpu.a(7) + 2);
        assert_eq!(stacked_pc, CODE, "{runner:?}: stacked PC");
        run(runner, &mut cpu, &mut bus);
        assert_eq!(bus.read_long(PHYS_5 + 2), 0x8000, "{runner:?}: memory");
        assert_eq!(cpu.d(6) & 0x1F, 0, "{runner:?}: not zero");
    }
}

/// Every write of an instruction can be refused and absorbed in turn.
#[test]
fn each_absorbed_write_stays_absorbed() {
    let cases: [(&str, &[u16], u32); 2] = [
        ("MOVEP.L D0,(0,A0)", &[0x01C8, 0x0000], 4),
        ("MOVEM.L D0-D3,(A0)", &[0x48D0, 0x000F], 4),
    ];
    for runner in RUNNERS {
        for (name, instruction, writes) in cases {
            let mut code = instruction.to_vec();
            code.extend([0x7C01, BRA_SELF]); // MOVEQ #1,D6
            let (mut cpu, mut bus) = machine(PROTECTED, WRITABLE, &code, &absorb());
            cpu.set_d(0, 0x1234_5678);
            run(runner, &mut cpu, &mut bus);
            assert_eq!(cpu.d(6), 1, "{runner:?} {name}: finished");
            assert_eq!(cpu.d(7), writes, "{runner:?} {name}: one fault each");
            assert_eq!(bus.read_long(PHYS_5), 0, "{runner:?} {name}: discarded");
        }
    }
}

/// Two writes to one address are two accesses: absorbing the first does not
/// absorb the second. The bus refuses them, as a locked read would already
/// fault on a protected page.
#[test]
fn successive_writes_to_one_address_are_distinct() {
    // CAS2.L D0:D0,D2:D3,(A0):(A0)
    let code = [0x0EFC, 0x8080, 0x80C0, 0x7C01, BRA_SELF];
    for runner in RUNNERS {
        let (mut cpu, mut bus) = machine(WRITABLE, WRITABLE, &code, &absorb());
        bus.bad_write = Some(PHYS_5);
        cpu.set_d(2, 0x2222_2222);
        cpu.set_d(3, 0x3333_3333);
        run(runner, &mut cpu, &mut bus);
        assert_eq!((cpu.d(6), cpu.d(7)), (1, 2), "{runner:?}: two faults");
        assert_eq!(bus.read_long(PHYS_5), 0, "{runner:?}: discarded");
    }

    // Absorb only the first.
    let (mut cpu, mut bus) = machine(WRITABLE, WRITABLE, &code, &absorb());
    bus.bad_write = Some(PHYS_5);
    cpu.set_d(2, 0x2222_2222);
    cpu.set_d(3, 0x3333_3333);
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.pc, HANDLER);
    bus.bad_write = None;
    run(Runner::Step, &mut cpu, &mut bus);
    assert_eq!((cpu.d(6), cpu.d(7)), (1, 1), "one fault");
    assert_eq!(bus.read_long(PHYS_5), 0x3333_3333, "second write only");
}

/// Reads of one I/O address return different values, so the restart needs
/// them in their order and must not read the register again.
#[test]
fn repeated_register_reads_replay_in_order() {
    for runner in RUNNERS {
        let code = [0x9308, 0x42C6, BRA_SELF]; // SUBX.B -(A0),-(A1)
        let (mut cpu, mut bus) = machine(PROTECTED, WRITABLE, &code, &pager(5, PHYS_5));
        bus.register = Some((PHYS_5, vec![1, 0]));
        cpu.set_a(0, DATA + 1);
        cpu.set_a(1, DATA + 1);
        run(runner, &mut cpu, &mut bus);
        assert_eq!(cpu.d(7), 1, "{runner:?}: one fault");
        assert_eq!(bus.register_reads, 2, "{runner:?}: register reads");
        assert_eq!(bus.mem[PHYS_5 as usize], 0xFF, "{runner:?}: 0 - 1");
        assert_eq!(cpu.d(6), 0x19, "{runner:?}: CCR");
        assert_eq!((cpu.a(0), cpu.a(1)), (DATA, DATA), "{runner:?}: addresses");
    }
}

/// A handler that changes the saved PC abandons the instruction. Nothing of
/// it may leak into the code that runs instead.
#[test]
fn changed_pc_abandons_the_replay() {
    for runner in RUNNERS {
        let code = [
            0xD190,   // ADD.L D0,(A0), abandoned
            BRA_SELF, // skipped
            0x2010,   // MOVE.L (A0),D0: reads memory, not the log
            0x2081,   // MOVE.L D1,(A0): written, not absorbed
            BRA_SELF,
        ];
        let mut handler = vec![COUNT];
        handler.extend([
            0x23FC,
            0,
            (PHYS_5 | WRITABLE) as u16,
            0,
            (PAGE_TABLE + 20) as u16,
        ]);
        handler.extend([0xF518, 0x23FC, 0x5555, 0x5555, 0, 0xA000]); // PFLUSHA; new contents
        handler.extend(CLEAR_WB3S_V);
        handler.extend([0x58AF, 0x0002, RTE]); // ADDQ.L #4,(2,A7)
        let (mut cpu, mut bus) = machine(PROTECTED, WRITABLE, &code, &handler);
        bus.write_long(PHYS_5, 0x1111_1111);
        cpu.set_d(0, 1);
        cpu.set_d(1, 0x7777_7777);
        run(runner, &mut cpu, &mut bus);
        assert_eq!(cpu.d(0), 0x5555_5555, "{runner:?}: read from memory");
        assert_eq!(bus.read_long(PHYS_5), 0x7777_7777, "{runner:?}: written");
        assert_eq!(cpu.d(7), 1, "{runner:?}: one fault");
    }
}

/// A read-modify-write across two pages is applied once, whichever page is
/// refused and whoever completes the write.
#[test]
fn split_read_modify_write_is_applied_once() {
    for runner in RUNNERS {
        for offset in 1..4 {
            for (protected, frame) in [(5, PHYS_5), (6, PHYS_6)] {
                let descriptor = |page| {
                    if page == protected {
                        PROTECTED
                    } else {
                        WRITABLE
                    }
                };
                let code = [0x5290, 0x42C6, BRA_SELF]; // ADDQ.L #1,(A0)
                let (mut cpu, mut bus) = machine(
                    descriptor(5),
                    descriptor(6),
                    &code,
                    &pager(protected, frame),
                );
                let operand = DATA + 0x1000 - offset;
                let bytes = 0x0000_FFFFu32.to_be_bytes();
                let physical = |i: u32| {
                    if i < offset {
                        PHYS_5 + 0x1000 - offset + i
                    } else {
                        PHYS_6 + i - offset
                    }
                };
                for (i, byte) in bytes.iter().enumerate() {
                    bus.write_byte(physical(i as u32), *byte);
                }
                cpu.set_a(0, operand);
                run(runner, &mut cpu, &mut bus);
                let result = [0, 1, 2, 3].map(|i| bus.read_byte(physical(i)));
                let tag = format!("{runner:?} {offset} bytes on page 5, page {protected} refused");
                assert_eq!(u32::from_be_bytes(result), 0x0001_0000, "{tag}");
                assert_eq!((cpu.d(7), cpu.d(6)), (1, 0), "{tag}: faults, CCR");
            }
        }
    }
}

/// A restart answers the accesses of the first run and then goes on live,
/// here through an operand split between the two pages.
#[test]
fn restart_goes_on_live_after_the_replayed_accesses() {
    // MOVEM.L D0-D3,(A0); MOVEM.L (A0),D2-D5
    let code = [0x48D0, 0x000F, 0x4CD0, 0x003C, BRA_SELF];
    for runner in RUNNERS {
        for (handler, stored) in [(pager(6, PHYS_6), true), (absorb(), false)] {
            let (mut cpu, mut bus) = machine(WRITABLE, PROTECTED, &code, &handler);
            let values = [0x0011_2233, 0x4455_6677, 0x8899_AABB, 0xCCDD_EEFF];
            for (register, value) in values.into_iter().enumerate() {
                cpu.set_d(register, value);
            }
            cpu.set_a(0, DATA + 0x1000 - 6);
            run(runner, &mut cpu, &mut bus);
            let loaded = [2, 3, 4, 5].map(|register| cpu.d(register));
            let tag = format!("{runner:?}, stored {stored}");
            if stored {
                assert_eq!(cpu.d(7), 1, "{tag}: one fault");
                assert_eq!(loaded, values, "{tag}");
            } else {
                // The first longword is on the writable page.
                assert_eq!(cpu.d(7), 3, "{tag}: a fault for each other one");
                assert_eq!(loaded[0], values[0], "{tag}");
                assert_eq!(loaded[2..], [0, 0], "{tag}");
            }
        }
    }
}

/// SSW, WB3S, FA, WB3A and WB3D of the frame on the stack.
fn frame(cpu: &CpuCore, bus: &mut TestBus) -> (u16, u16, u32, u32, u32) {
    let sp = cpu.a(7);
    assert_eq!(sp, SSP - 60, "one format $7 frame");
    (
        bus.read_word(sp + 0x0C),
        bus.read_word(sp + 0x0E),
        bus.read_long(sp + 0x14),
        bus.read_long(sp + 0x18),
        bus.read_long(sp + 0x1C),
    )
}

/// The frame describes the operand, not the half that failed: FA is its first
/// byte and SIZE the original size (MC68040UM 8.4.6.2, 8.4.6.4). MA alone
/// tells the handler that the second page was refused.
#[test]
fn split_translation_fault_reports_the_whole_operand() {
    for (page_5, page_6, ma) in [(PROTECTED, WRITABLE, 0), (WRITABLE, PROTECTED, 0x0800)] {
        let (mut cpu, mut bus) = machine(page_5, page_6, &[0x2080], &[]); // MOVE.L D0,(A0)
        let operand = DATA + 0xFFE;
        cpu.set_a(0, operand);
        cpu.set_d(0, 0x1234_5678);
        step(&mut cpu, &mut bus);
        assert_eq!(
            frame(&cpu, &mut bus),
            (0x0405 | ma, 0x0085, operand, operand, 0x1234_5678)
        );
    }

    // The same for a read from an invalid second page.
    let (mut cpu, mut bus) = machine(WRITABLE, 0, &[0x2010], &[]); // MOVE.L (A0),D0
    let operand = DATA + 0xFFE;
    cpu.set_a(0, operand);
    step(&mut cpu, &mut bus);
    assert_eq!(frame(&cpu, &mut bus), (0x0D05, 0, operand, 0, 0));
}

/// A physical bus error has neither ATC nor MA, and FA is the logical address
/// although the page is mapped elsewhere.
#[test]
fn physical_write_fault_reports_the_logical_operand() {
    for (operand, bad) in [(DATA + 0x10, PHYS_5 + 0x10), (DATA + 0xFFE, PHYS_6)] {
        let (mut cpu, mut bus) = machine(WRITABLE, WRITABLE, &[0x2080], &[]);
        bus.bad_write = Some(bad);
        cpu.set_a(0, operand);
        cpu.set_d(0, 0x1234_5678);
        step(&mut cpu, &mut bus);
        assert_eq!(
            frame(&cpu, &mut bus),
            (0x0005, 0x0085, operand, operand, 0x1234_5678)
        );
    }
}

/// A handler can absorb a physical bus error too. The half of a split operand
/// that was stored before the error does not change what the restart sees.
#[test]
fn physical_write_fault_can_be_absorbed() {
    for runner in RUNNERS {
        for (operand, bad) in [(DATA, PHYS_5), (DATA + 0xFFE, PHYS_6)] {
            let code = [0xD190, 0x42C6, BRA_SELF]; // ADD.L D0,(A0)
            let (mut cpu, mut bus) = machine(WRITABLE, WRITABLE, &code, &absorb());
            bus.bad_write = Some(bad);
            for (i, byte) in [0xFF; 4].into_iter().enumerate() {
                let address = operand - DATA + i as u32;
                let physical = if address < 0x1000 {
                    PHYS_5 + address
                } else {
                    PHYS_6 + address - 0x1000
                };
                bus.write_byte(physical, byte);
            }
            cpu.set_a(0, operand);
            cpu.set_d(0, 1);
            run(runner, &mut cpu, &mut bus);
            assert_eq!(cpu.d(7), 1, "{runner:?} {operand:X}: one fault");
            assert_eq!(cpu.d(6), 0x15, "{runner:?} {operand:X}: CCR");
        }
    }
}

/// An interrupt pending at the RTE is taken after the restarted instruction,
/// which the 68040 has already finished by then.
#[test]
fn pending_interrupt_waits_for_the_restart() {
    for runner in RUNNERS {
        let code = [0xD190, 0x42C6, BRA_SELF];
        let (mut cpu, mut bus) = machine(PROTECTED, WRITABLE, &code, &linux_handler());
        bus.words(IRQ_HANDLER, &[0x2A2F, 0x0002, RTE]); // MOVE.L (2,A7),D5
        bus.write_long(PHYS_5, 0xFFFF_FFFF);
        cpu.set_sr(0x2000);
        cpu.set_a(7, SSP);
        cpu.set_d(0, 1);
        step(&mut cpu, &mut bus);
        assert_eq!(cpu.pc, HANDLER);
        // Block the interrupt in the handler; its RTE restores mask 0.
        cpu.set_sr(0x2700);
        cpu.set_irq(3);
        run(runner, &mut cpu, &mut bus);
        assert_eq!(cpu.d(5), CODE + 2, "{runner:?}: interrupted after ADD");
        assert_eq!(cpu.d(7), 1, "{runner:?}: one fault");
        assert_eq!(bus.read_long(PHYS_5), 0, "{runner:?}: added once");
        assert_eq!(cpu.d(6), 0x15, "{runner:?}: CCR");
    }
}

/// A handler may fault itself before it returns.
#[test]
fn nested_faults_keep_their_own_replay() {
    for runner in RUNNERS {
        let code = [0xD190, 0x42C6, BRA_SELF]; // ADD.L D0,(A0)
        // The first entry adds to page 6, which is refused as well; both
        // entries then store WB3D through the alias $5000 above WB3A.
        let mut handler = vec![COUNT, 0x0C87, 0, 1, 0x6602]; // CMPI.L #1,D7; BNE.S +2
        handler.push(0xD192); // ADD.L D0,(A2)
        handler.extend([0x226F, 0x0018, 0x236F, 0x001C, 0x5000]); // MOVE.L WB3D,($5000,A1)
        handler.extend(CLEAR_WB3S_V);
        handler.push(RTE);
        let (mut cpu, mut bus) = machine(PROTECTED, PROTECTED, &code, &handler);
        bus.write_long(PHYS_5, 0xFFFF_FFFF);
        bus.write_long(PHYS_6, 0x10);
        cpu.set_a(2, DATA + 0x1000);
        cpu.set_d(0, 1);
        run(runner, &mut cpu, &mut bus);
        assert_eq!(cpu.d(7), 2, "{runner:?}: two faults");
        assert_eq!(bus.read_long(PHYS_5), 0, "{runner:?}: outer write");
        assert_eq!(bus.read_long(PHYS_6), 0x11, "{runner:?}: inner write");
        assert_eq!(cpu.d(6), 0x15, "{runner:?}: outer CCR");
    }
}

/// A traced handler takes the trace exception between its RTE and the
/// restarted instruction.
#[test]
fn trace_of_the_rte_keeps_the_replay() {
    let code = [0xD190, 0x42C6, BRA_SELF];
    let (mut cpu, mut bus) = machine(PROTECTED, WRITABLE, &code, &linux_handler());
    bus.write_long(9 * 4, IRQ_HANDLER);
    bus.words(IRQ_HANDLER, &[0x5285, RTE]); // ADDQ.L #1,D5
    bus.write_long(PHYS_5, 0xFFFF_FFFF);
    cpu.set_d(0, 1);
    step(&mut cpu, &mut bus);
    assert_eq!(cpu.pc, HANDLER);
    while bus.read_word(cpu.pc) != RTE {
        step(&mut cpu, &mut bus);
    }
    cpu.set_sr(0xA700); // T1
    run(Runner::Step, &mut cpu, &mut bus);
    assert_eq!((cpu.d(5), cpu.d(7)), (1, 1), "one trace, one fault");
    assert_eq!(bus.read_long(PHYS_5), 0, "added once");
    assert_eq!(cpu.d(6), 0x15, "CCR");
}

/// Software may return through a copy of the frame. The core has no log for
/// it, but the absorbed write is still discarded.
#[test]
fn absorbed_write_of_a_moved_frame_is_discarded() {
    for runner in RUNNERS {
        let code = [0x2080, 0x7C01, BRA_SELF]; // MOVE.L D0,(A0); MOVEQ #1,D6
        let (mut cpu, mut bus) = machine(PROTECTED, WRITABLE, &code, &[COUNT, RTE]);
        cpu.set_d(0, 0x1234_5678);
        step(&mut cpu, &mut bus);
        let sp = cpu.a(7);
        for offset in (0..60).step_by(2) {
            let word = bus.read_word(sp + offset);
            bus.write_word(sp - 0x100 + offset, word);
        }
        bus.write_word(sp - 0x100 + 0x0E, 0); // WB3S
        cpu.set_a(7, sp - 0x100);
        run(runner, &mut cpu, &mut bus);
        assert_eq!((cpu.d(6), cpu.d(7)), (1, 1), "{runner:?}: one fault");
        assert_eq!(bus.read_long(PHYS_5), 0, "{runner:?}: discarded");
    }
}

/// A batch that ends between the RTE and the restart resumes it.
#[test]
fn replay_survives_the_end_of_a_batch() {
    for window in [false, true] {
        let code = [0xD190, 0x42C6, BRA_SELF];
        let (mut cpu, mut bus) = machine(PROTECTED, WRITABLE, &code, &linux_handler());
        bus.window = window;
        bus.write_long(PHYS_5, 0xFFFF_FFFF);
        cpu.set_d(0, 1);
        for _ in 0..30 {
            cpu.run_batch(&mut bus, 1, &[]);
        }
        assert_eq!(bus.read_long(PHYS_5), 0, "window {window}: added once");
        assert_eq!((cpu.d(6), cpu.d(7)), (0x15, 1), "window {window}");
    }
}

/// A state saved in the handler, or right after its RTE, restores the replay.
#[cfg(feature = "serde")]
#[test]
fn saved_state_keeps_the_replay() {
    // The fault, the seven instructions of the handler and one more.
    for steps in 1..=9 {
        let code = [0xD190, 0x42C6, BRA_SELF];
        let (mut cpu, mut bus) = machine(PROTECTED, WRITABLE, &code, &linux_handler());
        bus.write_long(PHYS_5, 0xFFFF_FFFF);
        cpu.set_d(0, 1);
        for _ in 0..steps {
            step(&mut cpu, &mut bus);
        }
        let state = serde_json::to_value(&cpu).unwrap();
        let mut cpu: CpuCore = serde_json::from_value(state).unwrap();
        run(Runner::Step, &mut cpu, &mut bus);
        assert_eq!(bus.read_long(PHYS_5), 0, "after {steps} steps: added once");
        assert_eq!((cpu.d(6), cpu.d(7)), (0x15, 1), "after {steps} steps");
    }
}

/// Interrupt entry is not part of the instruction before it: a fault on its
/// stack frame must not file that instruction's accesses for a restart.
#[cfg(feature = "serde")]
#[test]
fn interrupt_entry_fault_files_no_replay() {
    let code = [0x5290, BRA_SELF]; // ADDQ.L #1,(A0)
    let (mut cpu, mut bus) = machine(WRITABLE, PROTECTED, &code, &pager(6, PHYS_6));
    cpu.set_sr(0x2000);
    cpu.set_a(7, DATA + 0x1008);
    step(&mut cpu, &mut bus);
    assert_eq!(bus.read_long(PHYS_5), 1);
    cpu.set_irq(3);
    step(&mut cpu, &mut bus);
    let state = serde_json::to_value(&cpu).unwrap();
    assert_eq!(state["replay_040"]["pending"], serde_json::json!([]));
}

#[test]
fn split_store_retries_only_unwritten_bytes() {
    for runner in RUNNERS {
        for prefix in 1..=3 {
            let (mut cpu, mut bus) =
                machine(WRITABLE, PROTECTED, &[0x2080, BRA_SELF], &pager(6, PHYS_6));
            cpu.set_a(0, DATA + 0x1000 - prefix);
            cpu.set_d(0, 0x12345678);
            bus.writes = [0; 3];
            run(runner, &mut cpu, &mut bus);
            assert_eq!(cpu.d(7), 1);
            assert_eq!(
                &bus.writes[3 - prefix as usize..],
                &vec![1; prefix as usize],
                "{runner:?}"
            );
            let tail = PHYS_6 as usize;
            assert_eq!(
                &bus.mem[tail..tail + 4 - prefix as usize],
                &0x12345678u32.to_be_bytes()[prefix as usize..]
            );
        }
    }
}

/// A batch that ends with the restart already fetched keeps the bytes a split
/// store has written.
#[test]
fn split_store_survives_a_batch_boundary() {
    let (mut cpu, mut bus) = machine(WRITABLE, PROTECTED, &[0x2080, BRA_SELF], &pager(6, PHYS_6));
    cpu.set_a(0, DATA + 0x1000 - 2);
    cpu.set_d(0, 0x12345678);
    bus.writes = [0; 3];
    bus.stop_on_fetch = Some(CODE);
    let mut exits = Vec::new();
    for _ in 0..4 {
        exits.push(cpu.run_batch(&mut bus, 200, &[]).exit);
    }
    // After the faulting store, at its restart, and after that has run.
    let boundary = BatchExit::BoundaryRequested;
    assert_eq!(
        exits,
        [boundary, boundary, boundary, BatchExit::BudgetExhausted]
    );
    assert_eq!(cpu.d(7), 1);
    assert_eq!(bus.writes[1..], [1, 1]);
    assert_eq!(bus.read_word(PHYS_6), 0x5678);
}
