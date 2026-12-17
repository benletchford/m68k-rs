//! Opt-in WebAssembly region JIT backend (cargo feature `jit-wasm`).
//!
//! Decodes hot cyclic 68k regions via multi-successor BFS ([`build_region`]),
//! emits standalone WebAssembly modules via `wasm-encoder` ([`compile_region`]),
//! and manages asynchronous compilation with pre-install stale-result
//! invalidation and [`AddressBus::code_page_epoch`](crate::AddressBus::code_page_epoch)
//! tracking ([`WasmJitManager`]) so WebAssembly hosts (such as browser Web
//! Workers) can compile hot 68k loops with `WebAssembly.compile` while the
//! interpreter keeps running.

mod abi;
mod emit;
mod manager;
mod region;

pub use abi::{
    WASM_FAULT_BIT, WASM_FLAG_PRE_68020, WASM_PAGE_SHIFT, WASM_STOPPED_BAIL, WASM_STOPPED_NONE,
    WASM_STOPPED_WATCH_PC, WasmCpuState, WasmExecCtx,
};
pub use emit::compile_region;
pub use manager::{
    WasmCompileJob, WasmDispatch, WasmInstallOutcome, WasmJitConfig, WasmJitManager, WasmJitStats,
    WasmRegionHandle,
};
pub use region::{
    AddrAluKind, AluKind, BitKind, MAX_REGION_BLOCKS, MAX_REGION_INSNS, ShiftKind, UnaryKind,
    WasmBlock, WasmEa, WasmInsn, WasmOp, WasmRegion, WasmTerm, build_region,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::BatchExit;
    use crate::core::cpu::CpuCore;
    use crate::core::memory::{AddressBus, FastMem, TrackedMem};
    use crate::core::types::CpuType;

    static NEXT_UNIT_EPOCH: AtomicU64 = AtomicU64::new(1);

    struct VecBus {
        boundary: Option<u32>,
        ram: Vec<u8>,
        filter: Vec<u8>,
        epoch: u64,
        expose_fast: bool,
        expose_tracked: bool,
        decline_page: Option<u32>,
        mutate_on_mark: Option<(u32, u32, u16, bool)>,
        mark_calls: Vec<u32>,
    }

    impl VecBus {
        fn new(size: usize) -> Self {
            let pages = (size >> 12) + 2;
            Self {
                boundary: None,
                ram: vec![0u8; size],
                filter: vec![0u8; pages + 1],
                epoch: NEXT_UNIT_EPOCH.fetch_add(1, Ordering::Relaxed),
                expose_fast: false,
                expose_tracked: true,
                decline_page: None,
                mutate_on_mark: None,
                mark_calls: Vec::new(),
            }
        }

        fn bump_epoch(&mut self) {
            self.epoch = NEXT_UNIT_EPOCH.fetch_add(1, Ordering::Relaxed);
        }

        fn write_words(&mut self, addr: u32, words: &[u16]) {
            let mut pc = addr as usize;
            for &w in words {
                let b = w.to_be_bytes();
                self.ram[pc] = b[0];
                self.ram[pc + 1] = b[1];
                pc += 2;
            }
            self.bump_epoch();
        }
    }

    impl AddressBus for VecBus {
        fn batch_boundary(&mut self, retired: u32, _: u32, _: u16) -> bool {
            self.boundary.is_some_and(|limit| retired >= limit)
        }
        fn read_byte(&mut self, address: u32) -> u8 {
            self.ram[address as usize]
        }

        fn read_word(&mut self, address: u32) -> u16 {
            let i = address as usize;
            u16::from_be_bytes([self.ram[i], self.ram[i + 1]])
        }

        fn read_long(&mut self, address: u32) -> u32 {
            let i = address as usize;
            u32::from_be_bytes([
                self.ram[i],
                self.ram[i + 1],
                self.ram[i + 2],
                self.ram[i + 3],
            ])
        }

        fn write_byte(&mut self, address: u32, value: u8) {
            self.ram[address as usize] = value;
            self.bump_epoch();
        }

        fn write_word(&mut self, address: u32, value: u16) {
            let i = address as usize;
            let b = value.to_be_bytes();
            self.ram[i] = b[0];
            self.ram[i + 1] = b[1];
            self.bump_epoch();
        }

        fn write_long(&mut self, address: u32, value: u32) {
            let i = address as usize;
            let b = value.to_be_bytes();
            self.ram[i..i + 4].copy_from_slice(&b);
            self.bump_epoch();
        }

        fn fast_mem(&mut self) -> Option<FastMem> {
            if !self.expose_fast {
                return None;
            }
            Some(FastMem {
                ptr: self.ram.as_mut_ptr(),
                base: 0,
                len: self.ram.len() as u32,
            })
        }

        fn tracked_mem(&mut self) -> Option<TrackedMem> {
            if !self.expose_tracked {
                return None;
            }
            Some(TrackedMem {
                ptr: self.ram.as_mut_ptr(),
                base: 0,
                len: self.ram.len() as u32,
            })
        }

        fn tracked_store_filter(&mut self) -> *const u8 {
            self.filter.as_ptr()
        }

        fn code_page_epoch(&mut self) -> Option<u64> {
            if self.expose_tracked {
                Some(self.epoch)
            } else {
                None
            }
        }

        fn mark_code_page(&mut self, page: u32) -> bool {
            self.mark_calls.push(page);
            if let Some((trigger_page, addr, word, bump_epoch)) = self.mutate_on_mark.take() {
                if trigger_page == page {
                    let i = addr as usize;
                    let b = word.to_be_bytes();
                    self.ram[i] = b[0];
                    self.ram[i + 1] = b[1];
                    if bump_epoch {
                        self.bump_epoch();
                    }
                } else {
                    self.mutate_on_mark = Some((trigger_page, addr, word, bump_epoch));
                }
            }
            if self.decline_page == Some(page) {
                return false;
            }
            let idx = 1 + (page as usize);
            if idx < self.filter.len() {
                self.filter[idx] = 1;
            }
            true
        }
    }

    #[test]
    fn single_and_multi_block_68k_regions_pass_wasmparser_validation() {
        let mut bus = VecBus::new(0x10000);

        // Single-block DBRA copy+sum loop at 0x1000:
        //   0x1000: MOVE.L (A0)+, D1     (0x2218)
        //   0x1002: ADD.L  D1, D0        (0xD081)
        //   0x1004: MOVE.L D1, (A1)+     (0x22C1)
        //   0x1006: DBRA   D2, 0x1000    (0x51CA, 0xFFF8)
        bus.write_words(0x1000, &[0x2218, 0xD081, 0x22C1, 0x51CA, 0xFFF8]);

        for (cpu_type, mask) in [
            (CpuType::M68000, 0x00FF_FFFF),
            (CpuType::M68020, 0xFFFF_FFFF),
        ] {
            let region =
                build_region(&mut bus, 0x1000, cpu_type, mask).expect("build single-block loop");
            assert!(region.has_cycle);
            assert_eq!(region.blocks.len(), 1);
            let bytes = compile_region(&region).expect("compile single-block loop");
            wasmparser::Validator::new()
                .validate_all(&bytes)
                .expect("single-block loop module must validate");
        }

        // Multi-block diamond if/else loop exercising ALU, shifts, bits, mul, Scc,
        // mem-to-mem MOVE, SWAP, EXT, EXG, LEA, ADDQ/SUBQ:
        //   0x2000: MOVE.B (A0)+, D1     (0x1218)
        //   0x2002: BTST   #7, D1        (0x0801, 0x0007)
        //   0x2006: BEQ.S  +6 (0x200E)   (0x6706)
        //   0x2008: NEG.B  D1            (0x4401)
        //   0x200A: ASL.L  #2, D1        (0xE581)
        //   0x200C: BRA.S  +4 (0x2012)   (0x6004)
        //   0x200E: NOT.B  D1            (0x4601)
        //   0x2010: LSR.L  #1, D1        (0xE289)
        //   0x2012: SNE    D3            (0x56C3)
        //   0x2014: SWAP   D1            (0x4841)
        //   0x2016: EXT.W  D1            (0x4881)
        //   0x2018: MULS.W D4, D1        (0xC3C4)
        //   0x201A: EXG    D1, D5        (0xC345)
        //   0x201C: MOVE.W (A2)+, (A3)+  (0x36DA)
        //   0x201E: LEA    4(A4), A4     (0x49EC, 0x0004)
        //   0x2022: ADDQ.L #1, D0        (0x5280)
        //   0x2024: DBRA   D2, 0x2000    (0x51CA, 0xFFDA)
        bus.write_words(
            0x2000,
            &[
                0x1218, 0x0801, 0x0007, 0x6706, 0x4401, 0xE581, 0x6004, 0x4601, 0xE289, 0x56C3,
                0x4841, 0x4881, 0xC3C4, 0xC345, 0x36DA, 0x49EC, 0x0004, 0x5280, 0x51CA, 0xFFDA,
            ],
        );

        let region = build_region(&mut bus, 0x2000, CpuType::M68020, 0xFFFF_FFFF)
            .expect("build multi-block diamond loop");
        assert!(region.has_cycle);
        assert_eq!(region.blocks.len(), 4);
        let bytes = compile_region(&region).expect("compile multi-block diamond loop");
        wasmparser::Validator::new()
            .validate_all(&bytes)
            .expect("multi-block diamond module must validate");
    }

    #[test]
    fn acyclic_straight_line_code_is_declined() {
        let mut bus = VecBus::new(0x10000);
        // ADDQ.L #1, D0; RTS (0x4E75)
        bus.write_words(0x1000, &[0x5280, 0x4E75]);
        assert!(build_region(&mut bus, 0x1000, CpuType::M68020, 0xFFFF_FFFF).is_none());
    }

    #[test]
    fn stale_async_compile_is_discarded_when_code_changes_before_install() {
        let mut bus = VecBus::new(0x10000);
        // 0x1000: ADDQ.L #1, D0 (0x5280); DBRA D1, 0x1000 (0x51C9, 0xFFFC)
        bus.write_words(0x1000, &[0x5280, 0x51C9, 0xFFFC]);

        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68020);
        cpu.pc = 0x1000;
        cpu.dar[0] = 0;
        cpu.dar[1] = 19;

        let mut mgr = WasmJitManager::new(WasmJitConfig {
            hot_threshold: 1,
            max_pending: 4,
            max_installed: 16,
        });

        let job_id = mgr
            .queue_compile(0x1000, cpu.cpu_type, cpu.address_mask, &mut bus)
            .expect("queue loop");
        let jobs = mgr.take_pending_compiles();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, job_id);
        wasmparser::Validator::new()
            .validate_all(&jobs[0].wasm_bytes)
            .expect("queued job must validate");

        // Mutate the loop body before async compile completes: ADDQ.L #2, D0 (0x5480)
        bus.write_words(0x1000, &[0x5480, 0x51C9, 0xFFFC]);

        let outcome = mgr.complete_compile(
            job_id,
            WasmRegionHandle(0),
            &mut bus,
            cpu.cpu_type,
            cpu.address_mask,
        );
        assert_eq!(outcome, WasmInstallOutcome::DiscardedStale);
        assert_eq!(mgr.stats().stale_discarded, 1);
        assert_eq!(mgr.installed_count(), 0);
        assert!(mgr.lookup_dispatch(&cpu, &mut bus, &[]).is_none());
    }

    #[test]
    fn reentrant_mark_code_page_mutation_never_stamps_stale_bytes() {
        let mut bus = VecBus::new(0x10000);
        // 0x1000: ADDQ.L #1, D0 (0x5280); DBRA D1, 0x1000 (0x51C9, 0xFFFC)
        bus.write_words(0x1000, &[0x5280, 0x51C9, 0xFFFC]);

        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68020);
        cpu.pc = 0x1000;

        let mut mgr = WasmJitManager::default();
        let job_id = mgr
            .queue_compile(0x1000, cpu.cpu_type, cpu.address_mask, &mut bus)
            .expect("queue loop");
        let _ = mgr.take_pending_compiles();

        // When `mark_code_page(1)` runs during `complete_compile`, mutate the
        // instruction word AND bump epoch! Must discard as stale.
        bus.mutate_on_mark = Some((1, 0x1000, 0x5480, true));
        let outcome = mgr.complete_compile(
            job_id,
            WasmRegionHandle(0),
            &mut bus,
            cpu.cpu_type,
            cpu.address_mask,
        );
        assert_eq!(outcome, WasmInstallOutcome::DiscardedStale);
        assert_eq!(mgr.installed_count(), 0);

        // Now test epoch change WITHOUT byte mutation during `mark_code_page`:
        // installs unstamped (epoch == 0) so the next dispatch still revalidates.
        bus.write_words(0x1000, &[0x5280, 0x51C9, 0xFFFC]);
        let job2 = mgr
            .queue_compile(0x1000, cpu.cpu_type, cpu.address_mask, &mut bus)
            .expect("queue loop 2");
        let _ = mgr.take_pending_compiles();
        bus.mutate_on_mark = Some((1, 0x1000, 0x5280, true));
        let outcome2 = mgr.complete_compile(
            job2,
            WasmRegionHandle(1),
            &mut bus,
            cpu.cpu_type,
            cpu.address_mask,
        );
        assert!(matches!(outcome2, WasmInstallOutcome::Installed { .. }));

        // Mutate bytes silently WITHOUT bumping epoch: because the region was
        // NOT stamped with the new epoch, `lookup_dispatch` MUST still
        // revalidate and drop it!
        bus.ram[0x1000] = 0x54;
        bus.ram[0x1001] = 0x80;
        assert!(mgr.lookup_dispatch(&cpu, &mut bus, &[]).is_none());
        assert_eq!(mgr.installed_count(), 0);
        assert_eq!(mgr.take_retired_handles(), vec![WasmRegionHandle(1)]);
    }

    #[test]
    fn invalidation_eviction_and_preconditions() {
        let mut bus = VecBus::new(0x10000);
        bus.write_words(0x1000, &[0x5280, 0x51C9, 0xFFFC]);
        bus.write_words(0x2000, &[0x5280, 0x51C9, 0xFFFC]);

        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68020);
        cpu.pc = 0x1000;

        let mut mgr = WasmJitManager::new(WasmJitConfig {
            hot_threshold: 2,
            max_pending: 4,
            max_installed: 1,
        });

        let j1 = mgr
            .queue_compile(0x1000, cpu.cpu_type, cpu.address_mask, &mut bus)
            .unwrap();
        let _ = mgr.take_pending_compiles();
        assert!(matches!(
            mgr.complete_compile(
                j1,
                WasmRegionHandle(10),
                &mut bus,
                cpu.cpu_type,
                cpu.address_mask
            ),
            WasmInstallOutcome::Installed { .. }
        ));

        // Preconditions: trace flag or watchpoint declines dispatch.
        cpu.t1_flag = 1;
        assert!(mgr.lookup_dispatch(&cpu, &mut bus, &[]).is_none());
        cpu.t1_flag = 0;
        assert!(mgr.lookup_dispatch(&cpu, &mut bus, &[0x1002]).is_none());
        assert!(mgr.lookup_dispatch(&cpu, &mut bus, &[]).is_some());

        // Installing a second region with max_installed == 1 evicts the first.
        let j2 = mgr
            .queue_compile(0x2000, cpu.cpu_type, cpu.address_mask, &mut bus)
            .unwrap();
        let _ = mgr.take_pending_compiles();
        assert!(matches!(
            mgr.complete_compile(
                j2,
                WasmRegionHandle(20),
                &mut bus,
                cpu.cpu_type,
                cpu.address_mask
            ),
            WasmInstallOutcome::Installed { .. }
        ));
        assert_eq!(mgr.installed_count(), 1);
        assert_eq!(mgr.take_retired_handles(), vec![WasmRegionHandle(10)]);

        // invalidate_range removes overlapping region and retires its handle.
        mgr.invalidate_range(0x2002, 2);
        assert_eq!(mgr.installed_count(), 0);
        assert_eq!(mgr.take_retired_handles(), vec![WasmRegionHandle(20)]);
    }

    #[test]
    fn run_batch_discovers_hot_loop_and_falls_back_cleanly() {
        let mut bus = VecBus::new(0x10000);
        // 0x1000: ADDQ.L #1, D0 (0x5280); DBRA D1, 0x1000 (0x51C9, 0xFFFC); STOP #$2000 (0x4E72, 0x2000)
        bus.write_words(0x1000, &[0x5280, 0x51C9, 0xFFFC, 0x4E72, 0x2000]);

        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68020);
        cpu.set_sr(0x2000);
        cpu.pc = 0x1000;
        cpu.dar[0] = 0;
        cpu.dar[1] = 200;

        let mut mgr = WasmJitManager::new(WasmJitConfig {
            hot_threshold: 2,
            max_pending: 4,
            max_installed: 16,
        });

        let res = mgr.run_batch(&mut cpu, &mut bus, 1000, &[], |_, _, _, _, _| {
            unreachable!("no regions installed yet")
        });
        assert_eq!(res.exit, BatchExit::Stopped);
        assert_eq!(cpu.dar[0], 201);
        assert!(
            mgr.pending_count() >= 1,
            "hot loop must be automatically discovered and queued"
        );
    }

    #[test]
    fn pre_68020_pc_relative_tst_is_declined() {
        let mut bus = VecBus::new(0x10000);
        // 0x1000: TST.W 16(PC) (0x4A7A, 0x0010); DBRA D0, 0x1000 (0x51C8, 0xFFFA)
        bus.write_words(0x1000, &[0x4A7A, 0x0010, 0x51C8, 0xFFFA]);

        assert!(
            build_region(&mut bus, 0x1000, CpuType::M68000, 0x00FF_FFFF).is_none(),
            "68000 must decline PC-relative TST (illegal instruction)"
        );
        assert!(
            build_region(&mut bus, 0x1000, CpuType::M68010, 0x00FF_FFFF).is_none(),
            "68010 must decline PC-relative TST (illegal instruction)"
        );
        let region_020 = build_region(&mut bus, 0x1000, CpuType::M68020, 0xFFFF_FFFF)
            .expect("68020 must accept PC-relative TST");
        let bytes = compile_region(&region_020).expect("compile 68020 PC-relative TST");
        wasmparser::Validator::new()
            .validate_all(&bytes)
            .expect("68020 PC-relative TST module must validate");
    }

    #[test]
    fn ineligible_window_clears_stale_validated_epoch() {
        let mut bus = VecBus::new(0x10000);
        // 0x1000: ADDQ.L #1, D0 (0x5280); DBRA D1, 0x1000 (0x51C9, 0xFFFC)
        bus.write_words(0x1000, &[0x5280, 0x51C9, 0xFFFC]);

        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68020);
        cpu.pc = 0x1000;

        let mut mgr = WasmJitManager::default();
        let job_id = mgr
            .queue_compile(0x1000, cpu.cpu_type, cpu.address_mask, &mut bus)
            .expect("queue loop");
        let _ = mgr.take_pending_compiles();
        assert!(matches!(
            mgr.complete_compile(
                job_id,
                WasmRegionHandle(0),
                &mut bus,
                cpu.cpu_type,
                cpu.address_mask
            ),
            WasmInstallOutcome::Installed { .. }
        ));
        // Region is stamped with `bus.epoch` under TrackedMem.
        let d1 = mgr.lookup_dispatch(&cpu, &mut bus, &[]).expect("stamped");
        assert_eq!(d1.epoch, bus.epoch);

        // Temporarily expose FastMem (`!epoch_eligible`) -> must clear `validated_epoch`.
        bus.expose_fast = true;
        let d2 = mgr.lookup_dispatch(&cpu, &mut bus, &[]).expect("fastmem");
        assert_eq!(d2.epoch, 0);

        // Mutate code byte silently WITHOUT bumping `bus.epoch` (e.g. direct FastMem store).
        bus.ram[0x1000] = 0x54;
        bus.ram[0x1001] = 0x80;

        // Resume TrackedMem with the SAME `bus.epoch` -> must revalidate and drop!
        bus.expose_fast = false;
        assert!(
            mgr.lookup_dispatch(&cpu, &mut bus, &[]).is_none(),
            "stale epoch stamp must not survive an ineligible window transition"
        );
        assert_eq!(mgr.installed_count(), 0);
        assert_eq!(mgr.take_retired_handles(), vec![WasmRegionHandle(0)]);
    }

    #[test]
    fn boundary_across_slices() {
        for managed in [false, true] {
            let mut bus = VecBus::new(0x10000);
            bus.boundary = Some(35);
            bus.write_words(0x1000, &[0x5280, 0x60fc]);
            let mut cpu = CpuCore::new();
            cpu.set_cpu_type(CpuType::M68020);
            cpu.pc = 0x1000;
            let mut mgr = WasmJitManager::new(WasmJitConfig {
                hot_threshold: 100,
                ..Default::default()
            });
            let result = if managed {
                mgr.run_batch(&mut cpu, &mut bus, 64, &[], |_, _, _, _, _| unreachable!())
            } else {
                cpu.run_batch(&mut bus, 64, &[])
            };
            assert_eq!(result.exit, BatchExit::BoundaryRequested);
            assert_eq!(cpu.dar[0], 18);
            assert_eq!(result.instructions, 35);
        }
    }

    #[test]
    fn cancelled_job_releases_slot_without_disturbing_retry() {
        let mut bus = VecBus::new(0x10000);
        bus.write_words(0x1000, &[0x5280, 0x60fc]);
        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68020);
        let mut mgr = WasmJitManager::new(WasmJitConfig {
            max_pending: 1,
            hot_threshold: 1,
            ..Default::default()
        });
        mgr.observe_pc(0x1000, &cpu, &mut bus);
        let old = mgr.take_pending_compiles()[0].id;
        assert!(mgr.cancel_compile(old));
        mgr.observe_pc(0x1000, &cpu, &mut bus);
        assert!(!mgr.cancel_compile(old));
        assert_eq!(
            mgr.complete_compile(
                old,
                WasmRegionHandle(1),
                &mut bus,
                cpu.cpu_type,
                cpu.address_mask
            ),
            WasmInstallOutcome::UnknownJob
        );
        assert_eq!(mgr.pending_count(), 1);
        assert!(mgr.cancel_compile(old + 1));
        assert!(mgr.take_pending_compiles().is_empty());
        assert_eq!(mgr.pending_count(), 0);
    }
}
