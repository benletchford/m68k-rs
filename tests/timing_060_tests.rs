//! 68060 cycle-cost model: classification spot checks and scalar costs.
//! Pairing and branch-cache behavior get their own tests as those land.

use m68k::core::memory::AddressBus;
use m68k::core::timing_060::{OepClass, info_060};
use m68k::{CpuCore, CpuType, NoOpHleHandler, StepResult};

struct TestBus {
    memory: Vec<u8>,
}

impl TestBus {
    fn new() -> Self {
        Self {
            memory: vec![0; 0x10000],
        }
    }

    fn write_word_at(&mut self, addr: u32, value: u16) {
        let bytes = value.to_be_bytes();
        self.memory[addr as usize] = bytes[0];
        self.memory[addr as usize + 1] = bytes[1];
    }

    fn write_long_at(&mut self, addr: u32, value: u32) {
        let bytes = value.to_be_bytes();
        self.memory[addr as usize..addr as usize + 4].copy_from_slice(&bytes);
    }
}

impl AddressBus for TestBus {
    fn read_byte(&mut self, address: u32) -> u8 {
        self.memory[(address as usize) & 0xFFFF]
    }

    fn read_word(&mut self, address: u32) -> u16 {
        let addr = (address as usize) & 0xFFFF;
        u16::from_be_bytes([self.memory[addr], self.memory[addr + 1]])
    }

    fn read_long(&mut self, address: u32) -> u32 {
        let addr = (address as usize) & 0xFFFF;
        u32::from_be_bytes([
            self.memory[addr],
            self.memory[addr + 1],
            self.memory[addr + 2],
            self.memory[addr + 3],
        ])
    }

    fn write_byte(&mut self, address: u32, value: u8) {
        self.memory[(address as usize) & 0xFFFF] = value;
    }

    fn write_word(&mut self, address: u32, value: u16) {
        let addr = (address as usize) & 0xFFFF;
        let bytes = value.to_be_bytes();
        self.memory[addr] = bytes[0];
        self.memory[addr + 1] = bytes[1];
    }

    fn write_long(&mut self, address: u32, value: u32) {
        let addr = (address as usize) & 0xFFFF;
        let bytes = value.to_be_bytes();
        self.memory[addr..addr + 4].copy_from_slice(&bytes);
    }
}

fn setup(cpu_type: CpuType) -> (CpuCore, TestBus) {
    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(cpu_type);
    let mut bus = TestBus::new();
    bus.write_long_at(0x00, 0x1000);
    bus.write_long_at(0x04, 0x0200);
    cpu.reset(&mut bus);
    cpu.pc = 0x0200;
    cpu.set_sr(0x2700);
    (cpu, bus)
}

fn step_cycles(cpu: &mut CpuCore, bus: &mut TestBus) -> i32 {
    let mut hle = NoOpHleHandler;
    match cpu.step_with_hle_handler(bus, &mut hle) {
        StepResult::Ok { cycles } => cycles,
        other => panic!("unexpected step result: {other:?}"),
    }
}

#[test]
fn classification_spot_checks() {
    // MOVEQ #0,D0: the canonical 1-cycle pOEP|sOEP instruction.
    assert_eq!(info_060(0x7000).class(), OepClass::PoepSoep);
    assert_eq!(info_060(0x7000).cycles(), 1);
    // MULU.W D0,D0: pOEP-only.
    assert_eq!(info_060(0xC0C0).class(), OepClass::PoepOnly);
    // MOVEM.L D0-A6,-(A7): pOEP-until-last.
    assert_eq!(info_060(0x48E7).class(), OepClass::PoepUntilLast);
    // ADD.L D1,D0 (0xD081): pOEP|sOEP.
    assert_eq!(info_060(0xD081).class(), OepClass::PoepSoep);
    // LSL.L #1,D0 (0xE388): register shifts pair.
    assert_eq!(info_060(0xE388).class(), OepClass::PoepSoep);
    // ROXL.L #1,D0 (0xE390): consumes X, pOEP-only.
    assert_eq!(info_060(0xE390).class(), OepClass::PoepOnly);
}

#[test]
fn scalar_costs_one_cycle_alu_on_68060() {
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    bus.write_word_at(0x0200, 0x7000); // MOVEQ #0,D0
    bus.write_word_at(0x0202, 0xD081); // ADD.L D1,D0
    bus.write_word_at(0x0204, 0x4E71); // NOP
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1, "MOVEQ is 1 cycle");
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1, "ADD.L Dn,Dn is 1 cycle");
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1, "NOP is 1 cycle");
}

#[test]
fn branch_costs_taken_vs_not_taken_on_68060() {
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    // BEQ.S +2 with Z clear: not taken.
    bus.write_word_at(0x0200, 0x6702);
    // BRA.S back to 0x0200: taken.
    bus.write_word_at(0x0202, 0x60FC);
    cpu.set_sr(0x2700); // Z clear
    assert_eq!(
        step_cycles(&mut cpu, &mut bus),
        1,
        "not-taken Bcc is 1 cycle"
    );
    assert_eq!(
        step_cycles(&mut cpu, &mut bus),
        7,
        "taken branch without branch cache pays the refill"
    );
    assert_eq!(cpu.pc, 0x0200);
}

#[test]
fn dbcc_loop_cost_on_68060() {
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    // DBF D0,-2 (loop on itself while D0 >= 0).
    bus.write_word_at(0x0200, 0x51C8);
    bus.write_word_at(0x0202, 0xFFFE);
    cpu.dar[0] = 1;
    assert_eq!(step_cycles(&mut cpu, &mut bus), 2, "looping DBcc");
    assert_eq!(cpu.pc, 0x0200);
    assert_eq!(step_cycles(&mut cpu, &mut bus), 3, "expired DBcc");
    assert_eq!(cpu.pc, 0x0204);
}

#[test]
fn flow_change_pays_refill_floor_on_68060() {
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    bus.write_word_at(0x0200, 0x4ED0); // JMP (A0)
    cpu.dar[8] = 0x0300;
    let cycles = step_cycles(&mut cpu, &mut bus);
    assert!(cycles >= 5, "JMP must pay the refill floor, got {cycles}");
    assert_eq!(cpu.pc, 0x0300);
}

#[test]
fn other_models_keep_their_cycle_counts() {
    // Regression guard: the 060 cost model must not disturb the other
    // models' paths. The 68000 keeps its exact count, the 030 runs the
    // MC68020UM tables (MOVEQ Cache Case = 2), and the 040 its
    // single-issue pipeline model (one clock).
    for (cpu_type, moveq_expected) in [
        (CpuType::M68000, 4),
        (CpuType::M68030, 2),
        (CpuType::M68040, 1),
    ] {
        let (mut cpu, mut bus) = setup(cpu_type);
        bus.write_word_at(0x0200, 0x7000);
        assert_eq!(
            step_cycles(&mut cpu, &mut bus),
            moveq_expected,
            "{cpu_type:?} MOVEQ cycles changed"
        );
    }
}

/// Enable the branch cache (CACR.EBC) via MOVEC.
fn enable_ebc(cpu: &mut CpuCore, bus: &mut TestBus, extra: u32) {
    let pc = cpu.pc;
    bus.write_word_at(0x0100, 0x4E7B); // MOVEC D0,CACR
    bus.write_word_at(0x0102, 0x0002);
    cpu.dar[0] = (1 << 23) | extra;
    cpu.pc = 0x0100;
    step_cycles(cpu, bus);
    cpu.pc = pc;
}

#[test]
fn branch_cache_folds_the_second_taken_branch() {
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    enable_ebc(&mut cpu, &mut bus, 0);
    // MOVEQ + BRA.S back to the MOVEQ: the branch folds onto the MOVEQ.
    bus.write_word_at(0x0200, 0x7000);
    bus.write_word_at(0x0202, 0x60FC);
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1, "moveq");
    assert_eq!(
        step_cycles(&mut cpu, &mut bus),
        7,
        "first taken branch misses and pays the refill"
    );
    step_cycles(&mut cpu, &mut bus); // moveq
    assert_eq!(
        step_cycles(&mut cpu, &mut bus),
        0,
        "predicted branch folds onto the preceding instruction"
    );

    // A bare self-loop cannot fold into nothing: one clock per iteration,
    // so a predicted idle loop still advances emulated time.
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    enable_ebc(&mut cpu, &mut bus, 0);
    bus.write_word_at(0x0200, 0x60FE); // BRA.S self
    assert_eq!(step_cycles(&mut cpu, &mut bus), 7);
    assert_eq!(
        step_cycles(&mut cpu, &mut bus),
        1,
        "lone branch still issues"
    );
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1);
}

#[test]
fn branch_cache_cabc_strobe_clears_and_ebc_off_is_static() {
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    enable_ebc(&mut cpu, &mut bus, 0);
    bus.write_word_at(0x0200, 0x60FE); // BRA.S self
    step_cycles(&mut cpu, &mut bus);
    assert_eq!(
        step_cycles(&mut cpu, &mut bus),
        1,
        "predicted before the clear"
    );

    enable_ebc(&mut cpu, &mut bus, 1 << 22); // EBC | CABC strobe
    assert_eq!(
        step_cycles(&mut cpu, &mut bus),
        7,
        "CABC cleared the entry: miss again"
    );

    // EBC off: static cost every time, no learning.
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    bus.write_word_at(0x0200, 0x60FE);
    assert_eq!(step_cycles(&mut cpu, &mut bus), 7);
    assert_eq!(step_cycles(&mut cpu, &mut bus), 7, "EBC off never folds");
}

#[test]
fn branch_cache_counter_follows_alternating_condition() {
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    enable_ebc(&mut cpu, &mut bus, 0);
    // BEQ.S +2: toggle Z each execution by re-running the same branch.
    bus.write_word_at(0x0200, 0x6702);
    // taken (Z set), miss -> mispredict cost, allocates weakly-taken.
    cpu.set_sr(0x2704);
    cpu.pc = 0x0200;
    assert_eq!(step_cycles(&mut cpu, &mut bus), 7, "taken miss");
    // not taken (Z clear), predicted taken -> mispredict; counter 2->1.
    cpu.set_sr(0x2700);
    cpu.pc = 0x0200;
    assert_eq!(step_cycles(&mut cpu, &mut bus), 7, "hit-wrong");
    // not taken again, counter 1 predicts not-taken -> 1 cycle.
    cpu.pc = 0x0200;
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1, "correct not-taken");
    // taken, predicted not-taken -> mispredict; counter 0->1... then grows.
    cpu.set_sr(0x2704);
    cpu.pc = 0x0200;
    assert_eq!(step_cycles(&mut cpu, &mut bus), 7);
}

#[test]
fn branch_cache_cubc_clears_only_user_entries() {
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    enable_ebc(&mut cpu, &mut bus, 0);
    // Allocate in supervisor mode.
    bus.write_word_at(0x0200, 0x60FE);
    step_cycles(&mut cpu, &mut bus);
    assert_eq!(
        step_cycles(&mut cpu, &mut bus),
        1,
        "supervisor entry predicted"
    );
    // CUBC must not clear a supervisor entry.
    enable_ebc(&mut cpu, &mut bus, 1 << 21);
    assert_eq!(
        step_cycles(&mut cpu, &mut bus),
        1,
        "supervisor entry survives CUBC"
    );
}

#[test]
fn dbra_loop_takes_one_clock_with_branch_cache() {
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    enable_ebc(&mut cpu, &mut bus, 0);
    bus.write_word_at(0x0200, 0x51C8); // DBF D0,-2 (self-loop)
    bus.write_word_at(0x0202, 0xFFFE);
    cpu.dar[0] = 3;
    assert_eq!(
        step_cycles(&mut cpu, &mut bus),
        3,
        "no entry yet: a DBcc is predicted as taken (UM Table 10-17)"
    );
    assert_eq!(
        step_cycles(&mut cpu, &mut bus),
        1,
        "a correctly predicted DBRA takes one clock (UM Table 10-17)"
    );
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1);
    // Expiry: predicted taken but falls through -> mispredict.
    assert_eq!(step_cycles(&mut cpu, &mut bus), 7, "loop exit mispredicts");
}

#[test]
fn predicted_dbra_does_not_fold_onto_the_instruction_before_it() {
    // addq.l #1,d1 ; dbra d0,-4: two clocks for each iteration.  A Bcc in
    // the place of the DBRA folds onto the addq and the pair takes one.
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    enable_ebc(&mut cpu, &mut bus, 0);
    bus.write_word_at(0x0200, 0x5281); // ADDQ.L #1,D1
    bus.write_word_at(0x0202, 0x51C8); // DBF D0,*-2
    bus.write_word_at(0x0204, 0xFFFC);
    cpu.dar[0] = 5;
    for _ in 0..2 {
        step_cycles(&mut cpu, &mut bus);
        step_cycles(&mut cpu, &mut bus);
    }
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1, "addq");
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1, "predicted dbra");
}

#[test]
fn predicted_dbcc_with_a_condition_takes_two_clocks() {
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    enable_ebc(&mut cpu, &mut bus, 0);
    bus.write_word_at(0x0200, 0x56C8); // DBNE D0,*+0 (self-loop while Z)
    bus.write_word_at(0x0202, 0xFFFE);
    cpu.dar[0] = 5;
    cpu.set_sr(cpu.get_sr() | 0x04); // Z set: the condition NE is false
    step_cycles(&mut cpu, &mut bus);
    step_cycles(&mut cpu, &mut bus);
    assert_eq!(
        step_cycles(&mut cpu, &mut bus),
        2,
        "UM Table 10-17: DBcc 2 clocks"
    );
}

#[test]
fn fpu_table_10_25_costs() {
    use m68k::core::timing_060::fpu_cycles_060;
    let total = |op: u16, w2: u16| fpu_cycles_060(op, w2).map(|(t, o)| t + o - 1);
    // fmove.s (a0),fp1 / d1,fp1 / fp0,(a0) / fp0,d2: 1, 3, 1, 3 clocks.
    assert_eq!(total(0xF210, 0x4480), Some(1));
    assert_eq!(total(0xF201, 0x4480), Some(3));
    assert_eq!(total(0xF210, 0x6400), Some(1));
    assert_eq!(total(0xF202, 0x6400), Some(3));
    // fsmul.s (a0),fp0 / d1,fp0 / fmul.x fp1,fp0: 3, 5, 3.
    assert_eq!(total(0xF210, 0x4463), Some(3));
    assert_eq!(total(0xF201, 0x4463), Some(5));
    assert_eq!(total(0xF200, 0x0423), Some(3));
    // fadd.l d0,fp0: a data register and a long operand, 3 + 2 + 3.
    assert_eq!(total(0xF200, 0x4022), Some(8));
    // fdiv.d (a0),fp0 and fsqrt.x fp1,fp0: 37 and 68.
    assert_eq!(total(0xF210, 0x5420), Some(37));
    assert_eq!(total(0xF200, 0x0404), Some(68));
    // Between two FPU registers bits 12-10 name the source register, not a
    // format: FADD FPm,FP0 takes the same 3 clocks for every FPm, and
    // FMOVE FPm,FP0 and FCMP FPm,FP0 one.
    for fpm in 0..8u16 {
        assert_eq!(
            total(0xF200, (fpm << 10) | 0x0022),
            Some(3),
            "fadd fp{fpm},fp0"
        );
        assert_eq!(total(0xF200, fpm << 10), Some(1), "fmove fp{fpm},fp0");
        assert_eq!(
            total(0xF200, (fpm << 10) | 0x0038),
            Some(1),
            "fcmp fp{fpm},fp0"
        );
    }
    // fmove.s, fsub.s, fadd.s #imm: 1, 3 and 4; one more for a double.
    assert_eq!(total(0xF23C, 0x4400), Some(1));
    assert_eq!(total(0xF23C, 0x4428), Some(3));
    assert_eq!(total(0xF23C, 0x4422), Some(4));
    assert_eq!(total(0xF23C, 0x5422), Some(5));
    // FINT has columns of its own: fint.s d1 4, (a1) 3, (d8,a1,d3) 3.
    assert_eq!(total(0xF201, 0x4401), Some(4));
    assert_eq!(total(0xF211, 0x4401), Some(3));
    assert_eq!(total(0xF231, 0x4401), Some(3));
    // fmove.l d1,fpcr and fpcr,d1; fmovem.x (a1),fp2-fp5.
    assert_eq!(total(0xF201, 0x9000), Some(8));
    assert_eq!(total(0xF201, 0xB000), Some(4));
    assert_eq!(total(0xF211, 0xD03C), Some(13));
    // Packed decimal and FSIN are not in the table.
    assert_eq!(total(0xF210, 0x4C00), None);
    assert_eq!(total(0xF200, 0x040E), None);
}

#[test]
fn fpu_operand_with_the_full_index_format() {
    // fmove.s <ea>,fp0 with (8,a1,d3.l), ($1000,a1,d3.l) and
    // ([$1000,a1],d3.l): 2, 3 and 5 clocks (UM Tables 10-5 and 10-25).
    for (index, clocks) in [
        (&[0x3808][..], 2),
        (&[0x3920, 0x1000], 3),
        (&[0x3925, 0x1000], 5),
    ] {
        let (mut cpu, mut bus) = setup(CpuType::M68060);
        bus.write_word_at(0x0200, 0xF231);
        bus.write_word_at(0x0202, 0x4400);
        for (i, w) in index.iter().enumerate() {
            bus.write_word_at(0x0204 + 2 * i as u32, *w);
        }
        assert_eq!(step_cycles(&mut cpu, &mut bus), clocks, "{index:04x?}");
    }
}

/// Enable superscalar dispatch (PCR.ESS) via MOVEC.
fn enable_ess(cpu: &mut CpuCore, bus: &mut TestBus) {
    let pc = cpu.pc;
    bus.write_word_at(0x0110, 0x4E7B); // MOVEC D0,PCR
    bus.write_word_at(0x0112, 0x0808);
    cpu.dar[0] = 1; // ESS
    cpu.pc = 0x0110;
    step_cycles(cpu, bus);
    cpu.pc = pc;
    cpu.dar[0] = 0;
}

#[test]
fn independent_pair_folds_to_one_cycle_total() {
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    enable_ess(&mut cpu, &mut bus);
    bus.write_word_at(0x0200, 0x7000); // MOVEQ #0,D0
    bus.write_word_at(0x0202, 0x7201); // MOVEQ #1,D1
    bus.write_word_at(0x0204, 0x7402); // MOVEQ #2,D2
    bus.write_word_at(0x0206, 0x7603); // MOVEQ #3,D3
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1, "head pays the cycle");
    assert_eq!(step_cycles(&mut cpu, &mut bus), 0, "partner folds");
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1, "next head");
    assert_eq!(step_cycles(&mut cpu, &mut bus), 0, "next partner");
}

#[test]
fn dependencies_and_classes_block_pairing() {
    // RAW: the partner reads the head's result.
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    enable_ess(&mut cpu, &mut bus);
    bus.write_word_at(0x0200, 0x7007); // MOVEQ #7,D0
    bus.write_word_at(0x0202, 0x2200); // MOVE.L D0,D1
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1);
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1, "RAW blocks the fold");

    // WAW: both write the same register.
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    enable_ess(&mut cpu, &mut bus);
    bus.write_word_at(0x0200, 0x7007);
    bus.write_word_at(0x0202, 0x7009); // MOVEQ #9,D0
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1);
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1, "WAW blocks the fold");

    // pOEP-only partner never dispatches to the sOEP.
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    enable_ess(&mut cpu, &mut bus);
    bus.write_word_at(0x0200, 0x7007);
    bus.write_word_at(0x0202, 0xC4C1); // MULU.W D1,D2
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1);
    assert_eq!(step_cycles(&mut cpu, &mut bus), 2, "pOEP-only partner");

    // A late CCR consumer cannot pair behind a CCR producer.
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    enable_ess(&mut cpu, &mut bus);
    bus.write_word_at(0x0200, 0x7007); // MOVEQ (defines CCR)
    bus.write_word_at(0x0202, 0x51C1); // SF D1 (consumes CCR late)
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1);
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1, "CCR rule blocks");
}

#[test]
fn ess_clear_or_uncached_stream_never_folds() {
    // ESS clear (reset state): scalar.
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    bus.write_word_at(0x0200, 0x7000);
    bus.write_word_at(0x0202, 0x7201);
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1);
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1, "ESS clear runs scalar");

    // A bus whose fetches never hit an icache: scalar too.
    struct UncachedBus(TestBus);
    impl AddressBus for UncachedBus {
        fn read_byte(&mut self, a: u32) -> u8 {
            self.0.read_byte(a)
        }
        fn read_word(&mut self, a: u32) -> u16 {
            self.0.read_word(a)
        }
        fn read_long(&mut self, a: u32) -> u32 {
            self.0.read_long(a)
        }
        fn write_byte(&mut self, a: u32, v: u8) {
            self.0.write_byte(a, v)
        }
        fn write_word(&mut self, a: u32, v: u16) {
            self.0.write_word(a, v)
        }
        fn write_long(&mut self, a: u32, v: u32) {
            self.0.write_long(a, v)
        }
        fn last_fetch_was_cached(&self) -> bool {
            false
        }
    }
    let (mut cpu, bus) = setup(CpuType::M68060);
    let mut bus = UncachedBus(bus);
    // Enable ESS directly (the helper wants a TestBus).
    cpu.write_control_register(0x808, 1);
    bus.0.write_word_at(0x0200, 0x7000);
    bus.0.write_word_at(0x0202, 0x7201);
    let mut hle = NoOpHleHandler;
    let c1 = match cpu.step_with_hle_handler(&mut bus, &mut hle) {
        StepResult::Ok { cycles } => cycles,
        other => panic!("{other:?}"),
    };
    let c2 = match cpu.step_with_hle_handler(&mut bus, &mut hle) {
        StepResult::Ok { cycles } => cycles,
        other => panic!("{other:?}"),
    };
    assert_eq!((c1, c2), (1, 1), "uncached fetch stream runs scalar");
}

#[test]
fn no_fold_across_a_trap_or_taken_branch() {
    // TRAP between two otherwise-pairable instructions.
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    enable_ess(&mut cpu, &mut bus);
    bus.write_long_at(0x80, 0x0300); // vector 32 (TRAP #0)
    bus.write_word_at(0x0200, 0x7000); // MOVEQ (opens a window)
    bus.write_word_at(0x0202, 0x4E40); // TRAP #0
    bus.write_word_at(0x0300, 0x7201); // MOVEQ at the handler
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1);
    step_cycles(&mut cpu, &mut bus); // TRAP
    assert_eq!(cpu.pc, 0x0300);
    assert_eq!(
        step_cycles(&mut cpu, &mut bus),
        1,
        "no pairing window survives an exception"
    );

    // Taken branch between the pair.
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    enable_ess(&mut cpu, &mut bus);
    bus.write_word_at(0x0200, 0x7000); // MOVEQ (opens a window)
    bus.write_word_at(0x0202, 0x6002); // BRA.S +2
    bus.write_word_at(0x0206, 0x7201); // MOVEQ at the target
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1);
    step_cycles(&mut cpu, &mut bus); // BRA
    assert_eq!(
        step_cycles(&mut cpu, &mut bus),
        1,
        "no pairing window survives a taken branch"
    );
}

#[test]
#[cfg(feature = "serde")]
fn pairing_state_survives_serialization() {
    let (mut cpu, mut bus) = setup(CpuType::M68060);
    enable_ess(&mut cpu, &mut bus);
    bus.write_word_at(0x0200, 0x7000);
    bus.write_word_at(0x0202, 0x7201);
    assert_eq!(step_cycles(&mut cpu, &mut bus), 1, "head opens the window");

    // Round-trip the whole CPU mid-window: the partner must still fold.
    let blob = serde_json::to_string(&cpu).expect("serialize");
    let mut restored: CpuCore = serde_json::from_str(&blob).expect("deserialize");
    assert_eq!(
        {
            let mut hle = NoOpHleHandler;
            match restored.step_with_hle_handler(&mut bus, &mut hle) {
                StepResult::Ok { cycles } => cycles,
                other => panic!("{other:?}"),
            }
        },
        0,
        "restored state folds identically"
    );
}
