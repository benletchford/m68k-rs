//! Code-page epoch validation skipping (`AddressBus::code_page_epoch` and
//! `AddressBus::mark_code_page`).
use super::*;
use crate::core::memory::{FastMem, TrackedMem};
use std::collections::{BTreeMap, BTreeSet};

const RAM: usize = 0x1_0000;
const PAGES: usize = RAM >> 12;

enum WindowMode {
    Tracked { base: u32, len: u32 },
    Fast,
}

struct EpochBus {
    ram: Vec<u8>,
    filter: Vec<u8>,
    mode: WindowMode,
    epoch: Option<u64>,
    tracked_pages: BTreeSet<u32>,
    opt_out_pages: BTreeSet<u32>,
    mark_counts: BTreeMap<u32, usize>,
    epoch_bumps: usize,
    /// Optional one-shot mutation fired when `mark_code_page(trigger_page)`
    /// runs: writes optional `(addr, word)` and bumps `epoch` while returning
    /// `true`.
    on_mark_bump: Option<(u32, Option<(u32, u16)>)>,
}

impl EpochBus {
    fn new(epoch: Option<u64>) -> Self {
        Self {
            ram: vec![0u8; RAM],
            filter: vec![0u8; 1 + PAGES + 1],
            mode: WindowMode::Tracked {
                base: 0,
                len: RAM as u32,
            },
            epoch,
            tracked_pages: BTreeSet::new(),
            opt_out_pages: BTreeSet::new(),
            mark_counts: BTreeMap::new(),
            epoch_bumps: 0,
            on_mark_bump: None,
        }
    }

    fn write_words_raw(&mut self, addr: u32, words: &[u16]) {
        for (i, word) in words.iter().enumerate() {
            let at = addr as usize + i * 2;
            self.ram[at..at + 2].copy_from_slice(&word.to_be_bytes());
        }
    }

    fn bump_epoch(&mut self) {
        if let Some(ep) = &mut self.epoch {
            *ep = ep.wrapping_add(1);
            if *ep == 0 || *ep == u64::MAX {
                *ep = 1;
            }
        }
        self.epoch_bumps += 1;
        for page in std::mem::take(&mut self.tracked_pages) {
            self.filter[1 + page as usize] = 0;
        }
    }

    fn store(&mut self, addr: u32, value: u32, bytes: u32) {
        let first_page = addr >> 12;
        let last_page = (addr + bytes - 1) >> 12;
        let mut hit = false;
        for page in first_page..=last_page {
            if self.tracked_pages.contains(&page) {
                hit = true;
            }
        }
        for i in 0..bytes {
            self.ram[(addr + i) as usize] = (value >> ((bytes - 1 - i) * 8)) as u8;
        }
        if hit {
            self.bump_epoch();
        }
    }
}

impl AddressBus for EpochBus {
    fn read_byte(&mut self, a: u32) -> u8 {
        self.ram[a as usize]
    }
    fn read_word(&mut self, a: u32) -> u16 {
        u16::from_be_bytes([self.ram[a as usize], self.ram[a as usize + 1]])
    }
    fn read_long(&mut self, a: u32) -> u32 {
        let a = a as usize;
        u32::from_be_bytes(self.ram[a..a + 4].try_into().unwrap())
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
    fn fast_mem(&mut self) -> Option<FastMem> {
        match self.mode {
            WindowMode::Fast => Some(FastMem {
                ptr: self.ram.as_mut_ptr(),
                base: 0,
                len: RAM as u32,
            }),
            WindowMode::Tracked { .. } => None,
        }
    }
    fn tracked_mem(&mut self) -> Option<TrackedMem> {
        match self.mode {
            WindowMode::Tracked { base, len } => Some(TrackedMem {
                ptr: unsafe { self.ram.as_mut_ptr().add(base as usize).cast_const() },
                base,
                len,
            }),
            WindowMode::Fast => None,
        }
    }
    fn tracked_store_filter(&mut self) -> *const u8 {
        match self.mode {
            WindowMode::Tracked { base: 0, .. } => self.filter.as_ptr(),
            _ => std::ptr::null(),
        }
    }
    fn code_page_epoch(&mut self) -> Option<u64> {
        self.epoch
    }
    fn mark_code_page(&mut self, page: u32) -> bool {
        *self.mark_counts.entry(page).or_insert(0) += 1;
        let declined = self.opt_out_pages.contains(&page);
        if !declined {
            self.tracked_pages.insert(page);
            if (page as usize) + 2 < self.filter.len() {
                self.filter[1 + page as usize] = 1;
            }
        }
        if let Some((_, rewrite)) = self
            .on_mark_bump
            .filter(|(trigger_page, _)| *trigger_page == page)
        {
            self.on_mark_bump = None;
            if let Some((addr, word)) = rewrite {
                self.write_words_raw(addr, &[word]);
            }
            self.bump_epoch();
        }
        !declined
    }
}

fn fresh_cpu(pc: u32) -> CpuCore {
    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(CpuType::M68040);
    cpu.set_sr(0x2700);
    cpu.pc = pc;
    cpu.set_a(7, 0x8000);
    cpu
}

/// `addq.l #1,d0 / addq.l #1,d1 / bra.s -4` (3 instructions, 6 bytes).
const ADD1_LOOP: [u16; 3] = [0x5280, 0x5281, 0x60fa];
/// `addq.l #2,d0 / addq.l #1,d1 / bra.s -4`.
const ADD2_LOOP: [u16; 3] = [0x5480, 0x5281, 0x60fa];

#[test]
fn unchanged_code_marks_spanned_pages_once_and_skips_revalidation() {
    // Straddle the page 1 / page 2 boundary: bytes at 0x1FFE..0x2004.
    const HEAD: u32 = 0x1ffe;
    let mut bus = EpochBus::new(Some(101));
    bus.write_words_raw(HEAD, &ADD1_LOOP);
    let mut cpu = fresh_cpu(HEAD);

    for _ in 0..200 {
        cpu.run_batch(&mut bus, 300, &[]);
    }
    assert_eq!(
        bus.mark_counts.get(&1).copied(),
        Some(1),
        "first spanned page marked exactly once"
    );
    assert_eq!(
        bus.mark_counts.get(&2).copied(),
        Some(1),
        "second spanned page marked exactly once"
    );

    // Further batches at the same epoch must not re-mark or re-validate.
    for _ in 0..10 {
        cpu.run_batch(&mut bus, 300, &[]);
    }
    assert_eq!(bus.mark_counts.get(&1).copied(), Some(1));
    assert_eq!(bus.mark_counts.get(&2).copied(), Some(1));

    // White-box proof that validation was actually skipped while epoch stayed
    // unchanged: tampering RAM silently without bumping epoch continues running
    // the already-validated trace until the epoch advances.
    let d0_before = cpu.d(0);
    let d1_before = cpu.d(1);
    bus.write_words_raw(HEAD, &ADD2_LOOP);
    cpu.run_batch(&mut bus, 300, &[]);
    let d0_delta_stale = cpu.d(0).wrapping_sub(d0_before);
    let d1_delta_stale = cpu.d(1).wrapping_sub(d1_before);
    assert!(d1_delta_stale > 0);
    assert_eq!(
        d0_delta_stale, d1_delta_stale,
        "unchanged epoch must skip code revalidation"
    );

    // Advancing the epoch forces revalidation and observes ADD2_LOOP.
    bus.bump_epoch();
    let d0_after_bump = cpu.d(0);
    let d1_after_bump = cpu.d(1);
    cpu.run_batch(&mut bus, 300, &[]);
    let d0_delta_fresh = cpu.d(0).wrapping_sub(d0_after_bump);
    let d1_delta_fresh = cpu.d(1).wrapping_sub(d1_after_bump);
    assert!(d1_delta_fresh > 0);
    assert_eq!(
        d0_delta_fresh,
        d1_delta_fresh * 2,
        "bumping epoch must revalidate and execute the rewritten instruction"
    );
}

#[test]
fn host_rewrite_with_epoch_bump_invalidates_middle_instruction() {
    const HEAD: u32 = 0x3000;
    let mut bus = EpochBus::new(Some(201));
    bus.write_words_raw(HEAD, &ADD1_LOOP);
    let mut cpu = fresh_cpu(HEAD);
    for _ in 0..200 {
        cpu.run_batch(&mut bus, 300, &[]);
    }
    assert_eq!(bus.mark_counts.get(&3).copied(), Some(1));

    // Rewrite the SECOND instruction (`addq.l #1,d1` -> `addq.l #4,d1`),
    // keeping the head word identical, and bump epoch as a compliant bus does.
    bus.write_words_raw(HEAD + 2, &[0x5881]);
    bus.bump_epoch();

    let d0_before = cpu.d(0);
    let d1_before = cpu.d(1);
    cpu.run_batch(&mut bus, 300, &[]);
    let iters = cpu.d(0).wrapping_sub(d0_before);
    assert!(iters > 0);
    assert_eq!(cpu.d(1).wrapping_sub(d1_before), iters * 4);
}

#[test]
fn compiled_store_into_another_traces_code_page_invalidates_within_same_batch() {
    // Trace A at 0x4000 (page 4):
    //   0x4000: move.w d2,(a0)     ; 0x3082
    //   0x4002: addq.l #1,d0       ; 0x5280
    //   0x4004: dbra   d3,0x4000   ; 0x51CB 0xFFFA
    //   0x4008: moveq  #1,d3       ; 0x7601
    //   0x400A: bra.w  0x5000      ; 0x6000 0x0FF4
    // Trace B at 0x5000 (page 5):
    //   0x5000: nop                ; 0x4E71
    //   0x5002: addq.l #1,d1       ; 0x5281 <-- overwritten by Trace A to 0x5681 (addq.l #3,d1)
    //   0x5004: dbra   d4,0x5000   ; 0x51CC 0xFFFA
    //   0x5008: moveq  #1,d4       ; 0x7801
    //   0x500A: bra.w  0x4000      ; 0x6000 0xEFF4
    const TRACE_A: u32 = 0x4000;
    const TRACE_B: u32 = 0x5000;
    let prog_a: [u16; 7] = [0x3082, 0x5280, 0x51cb, 0xfffa, 0x7601, 0x6000, 0x0ff4];
    let prog_b: [u16; 7] = [0x4e71, 0x5281, 0x51cc, 0xfffa, 0x7801, 0x6000, 0xeff4];

    let run = |epoch: Option<u64>| {
        let mut bus = EpochBus::new(epoch);
        bus.write_words_raw(TRACE_A, &prog_a);
        bus.write_words_raw(TRACE_B, &prog_b);
        let mut cpu = fresh_cpu(TRACE_A);
        cpu.set_a(0, 0x6000); // Initially write to harmless data page 6.
        cpu.set_d(2, 0x5681); // `addq.l #3,d1`
        cpu.set_d(3, 1);
        cpu.set_d(4, 1);

        // Warm both Trace A and Trace B until both are compiled and epoch-stamped.
        for _ in 0..200 {
            cpu.run_batch(&mut bus, 300, &[]);
        }
        if epoch.is_some() {
            #[cfg(all(feature = "jit", not(target_family = "wasm")))]
            assert_eq!(bus.mark_counts.get(&4).copied(), Some(1));
            assert_eq!(bus.mark_counts.get(&5).copied(), Some(1));
            assert_eq!(bus.filter[1 + 5], 1, "code page 5 must be marked in filter");
        }

        // Now aim Trace A's store directly at Trace B's second instruction and
        // run one batch containing BOTH Trace A's store and Trace B's entry.
        cpu.set_a(0, TRACE_B + 2);
        let bumps_before = bus.epoch_bumps;
        cpu.run_batch(&mut bus, 1_200, &[]);
        (cpu.d(0), cpu.d(1), bus.epoch_bumps - bumps_before)
    };

    let (ref_d0, ref_d1, _) = run(None);
    let (ep_d0, ep_d1, bumps) = run(Some(301));
    assert!(bumps >= 1, "store into tracked code page 5 must bump epoch");
    assert_eq!(ep_d0, ref_d0);
    assert_eq!(ep_d1, ref_d1);
}

#[test]
fn opt_out_page_validates_every_entry_without_blocking_other_pages() {
    const MIXED_HEAD: u32 = 0x6000;
    const PURE_HEAD: u32 = 0x7000;

    let mut bus = EpochBus::new(Some(401));
    bus.opt_out_pages.insert(6);
    bus.write_words_raw(MIXED_HEAD, &ADD1_LOOP);
    bus.write_words_raw(PURE_HEAD, &ADD1_LOOP);

    // Warm mixed-page trace.
    let mut cpu = fresh_cpu(MIXED_HEAD);
    for _ in 0..200 {
        cpu.run_batch(&mut bus, 300, &[]);
    }
    assert_eq!(
        bus.mark_counts.get(&6).copied(),
        Some(1),
        "opted-out trace should query mark_code_page only once"
    );
    for _ in 0..5 {
        cpu.run_batch(&mut bus, 300, &[]);
    }
    assert_eq!(bus.mark_counts.get(&6).copied(), Some(1));

    // Silent rewrite on opted-out page 6 (WITHOUT bumping epoch) MUST still be
    // caught because opted-out traces keep per-entry validation.
    bus.write_words_raw(MIXED_HEAD, &ADD2_LOOP);
    let d0_before = cpu.d(0);
    let d1_before = cpu.d(1);
    cpu.run_batch(&mut bus, 300, &[]);
    let iters = cpu.d(1).wrapping_sub(d1_before);
    assert!(iters > 0);
    assert_eq!(
        cpu.d(0).wrapping_sub(d0_before),
        iters * 2,
        "opted-out page must still revalidate every entry"
    );

    // Meanwhile, pure page 7 still gets epoch skipping.
    let mut pure_cpu = fresh_cpu(PURE_HEAD);
    for _ in 0..200 {
        pure_cpu.run_batch(&mut bus, 300, &[]);
    }
    assert_eq!(bus.mark_counts.get(&7).copied(), Some(1));
    assert_eq!(bus.filter[1 + 7], 1);
}

#[test]
fn distinct_buses_with_distinct_epochs_never_share_stamps() {
    const HEAD: u32 = 0x8000;
    let mut bus_a = EpochBus::new(Some(501));
    bus_a.write_words_raw(HEAD, &ADD1_LOOP);
    let mut cpu_a = fresh_cpu(HEAD);
    for _ in 0..200 {
        cpu_a.run_batch(&mut bus_a, 300, &[]);
    }
    assert_eq!(bus_a.mark_counts.get(&8).copied(), Some(1));

    // Second bus on the same thread has different code at the same PC and a
    // distinct epoch: it must revalidate and run ADD2_LOOP, not ADD1_LOOP.
    let mut bus_b = EpochBus::new(Some(502));
    bus_b.write_words_raw(HEAD, &ADD2_LOOP);
    let mut cpu_b = fresh_cpu(HEAD);
    cpu_b.run_batch(&mut bus_b, 300, &[]);
    assert!(cpu_b.d(1) > 0);
    assert_eq!(cpu_b.d(0), cpu_b.d(1) * 2);
}

#[test]
fn reserved_epochs_and_ineligible_windows_never_skip_validation() {
    const HEAD: u32 = 0x9000;

    for (label, epoch, mode) in [
        (
            "none",
            None,
            WindowMode::Tracked {
                base: 0,
                len: RAM as u32,
            },
        ),
        (
            "zero",
            Some(0),
            WindowMode::Tracked {
                base: 0,
                len: RAM as u32,
            },
        ),
        (
            "u64_max",
            Some(u64::MAX),
            WindowMode::Tracked {
                base: 0,
                len: RAM as u32,
            },
        ),
        (
            "nonzero_base",
            Some(601),
            WindowMode::Tracked {
                base: 0x1000,
                len: (RAM - 0x1000) as u32,
            },
        ),
        (
            "segment_past_fm_len",
            Some(602),
            WindowMode::Tracked {
                base: 0,
                len: HEAD + 2,
            },
        ),
        ("fast_mem", Some(603), WindowMode::Fast),
    ] {
        let mut bus = EpochBus::new(epoch);
        bus.mode = mode;
        bus.write_words_raw(HEAD, &ADD1_LOOP);
        let mut cpu = fresh_cpu(HEAD);
        for _ in 0..200 {
            cpu.run_batch(&mut bus, 300, &[]);
        }
        assert!(
            bus.mark_counts.is_empty(),
            "{label}: ineligible configuration must never call mark_code_page"
        );

        // Silent RAM rewrite without bumping epoch must still be caught.
        bus.write_words_raw(HEAD, &ADD2_LOOP);
        let d0_before = cpu.d(0);
        let d1_before = cpu.d(1);
        cpu.run_batch(&mut bus, 300, &[]);
        let iters = cpu.d(1).wrapping_sub(d1_before);
        assert!(iters > 0, "{label}: loop should make progress");
        assert_eq!(
            cpu.d(0).wrapping_sub(d0_before),
            iters * 2,
            "{label}: ineligible configuration must revalidate every entry"
        );
    }
}

#[test]
fn code_segments_max_end_handles_empty_zero_len_and_overflow() {
    assert_eq!(code_segments_max_end(&[]), u64::MAX);
    assert_eq!(
        code_segments_max_end(&[TraceCodeSegment {
            start: 0x1000,
            len: 0,
            code_offset: 0,
        }]),
        u64::MAX
    );
    assert_eq!(
        code_segments_max_end(&[TraceCodeSegment {
            start: u32::MAX - 1,
            len: 4,
            code_offset: 0,
        }]),
        u64::MAX
    );
    assert_eq!(
        code_segments_max_end(&[
            TraceCodeSegment {
                start: 0x2000,
                len: 8,
                code_offset: 0,
            },
            TraceCodeSegment {
                start: 0x1000,
                len: 16,
                code_offset: 8,
            },
        ]),
        0x2008
    );
}

#[test]
fn epoch_change_during_mark_code_page_revalidates_and_does_not_stamp_stale_bytes() {
    // Straddle the page 10 / page 11 boundary: first word at 0xAFFE (page 10),
    // remaining words at 0xB000..0xB004 (page 11).
    const HEAD: u32 = 0xaffe;
    let mut bus = EpochBus::new(Some(701));
    bus.write_words_raw(HEAD, &ADD1_LOOP);
    // While marking the second page (11), rewrite the first page's word from
    // `addq.l #1,d0` (0x5280) to `addq.l #2,d0` (0x5480) and advance the epoch.
    bus.on_mark_bump = Some((11, Some((HEAD, ADD2_LOOP[0]))));
    let mut cpu = fresh_cpu(HEAD);

    let mut observed_bump = false;
    for _ in 0..200 {
        let d0_before = cpu.d(0);
        let d1_before = cpu.d(1);
        let bumps_before = bus.epoch_bumps;
        cpu.run_batch(&mut bus, 300, &[]);
        if bus.epoch_bumps > bumps_before {
            observed_bump = true;
            // The batch that triggered the rewrite must not run the stale
            // ADD1_LOOP trace after page 10 changed; every iteration executed
            // after the rewrite adds 2 to d0 for each 1 added to d1.
            let d0_after = cpu.d(0);
            let d1_after = cpu.d(1);
            cpu.run_batch(&mut bus, 300, &[]);
            let d0_delta = cpu.d(0).wrapping_sub(d0_after);
            let d1_delta = cpu.d(1).wrapping_sub(d1_after);
            assert!(d1_delta > 0);
            assert_eq!(
                d0_delta,
                d1_delta * 2,
                "changed epoch during mark_code_page must never certify stale bytes"
            );
            // Also verify the triggering batch itself never executed ADD1_LOOP
            // after the rewrite (d0_delta_trig >= d1_delta_trig).
            let d0_trig = d0_after.wrapping_sub(d0_before);
            let d1_trig = d1_after.wrapping_sub(d1_before);
            assert!(
                d0_trig > d1_trig,
                "revalidation after epoch change must catch the rewritten first page immediately (d0={d0_trig}, d1={d1_trig})"
            );
            break;
        }
    }
    assert!(
        observed_bump,
        "test must reach compiled trace marking on page 11"
    );
}

#[test]
fn epoch_change_during_mark_code_page_without_code_change_does_not_stamp_new_epoch() {
    // Straddle page 12 / page 13 (0xCFFE..0xD004). Bump epoch while marking
    // page 13 without modifying bytes; the trace must NOT stamp the new epoch
    // (because bump_epoch cleared tracked_pages), so the next entry must
    // re-mark both pages before skipping validation.
    const HEAD: u32 = 0xcffe;
    let mut bus = EpochBus::new(Some(801));
    bus.write_words_raw(HEAD, &ADD1_LOOP);
    bus.on_mark_bump = Some((13, None));
    let mut cpu = fresh_cpu(HEAD);

    let mut observed_bump = false;
    for _ in 0..200 {
        let bumps_before = bus.epoch_bumps;
        cpu.run_batch(&mut bus, 300, &[]);
        if bus.epoch_bumps > bumps_before {
            observed_bump = true;
            assert!(
                bus.tracked_pages.is_empty(),
                "epoch bump cleared tracked pages before returning"
            );
            // The next batch must re-validate and re-mark both pages rather
            // than trusting an unstamped/mismatched epoch.
            cpu.run_batch(&mut bus, 300, &[]);
            assert_eq!(bus.mark_counts.get(&12).copied(), Some(2));
            assert_eq!(bus.mark_counts.get(&13).copied(), Some(2));
            assert!(bus.tracked_pages.contains(&12));
            assert!(bus.tracked_pages.contains(&13));
            break;
        }
    }
    assert!(observed_bump);
}

#[test]
fn epoch_change_and_decline_during_mark_code_page_revalidates_first_dispatch() {
    // Straddle page 14 / page 15 (0xEFFE..0xF004). While marking page 15, the
    // bus rewrites the already-marked page 14, bumps the epoch, AND returns
    // `false` to decline page 15. Even though `mark_trace_code_pages` returns
    // false, this first dispatch must revalidate before entering the trace so
    // it never executes the stale ADD1_LOOP body.
    const HEAD: u32 = 0xeffe;
    let mut bus = EpochBus::new(Some(901));
    bus.write_words_raw(HEAD, &ADD1_LOOP);
    bus.opt_out_pages.insert(15);
    bus.on_mark_bump = Some((15, Some((HEAD, ADD2_LOOP[0]))));
    let mut cpu = fresh_cpu(HEAD);

    let mut observed_bump = false;
    for _ in 0..200 {
        let d0_before = cpu.d(0);
        let d1_before = cpu.d(1);
        let bumps_before = bus.epoch_bumps;
        cpu.run_batch(&mut bus, 300, &[]);
        if bus.epoch_bumps > bumps_before {
            observed_bump = true;
            // The triggering batch itself must catch the rewritten first page
            // before running the stale trace (d0_trig > d1_trig because the
            // iterations after the rewrite add 2 to d0 per 1 to d1).
            let d0_after = cpu.d(0);
            let d1_after = cpu.d(1);
            let d0_trig = d0_after.wrapping_sub(d0_before);
            let d1_trig = d1_after.wrapping_sub(d1_before);
            assert!(
                d0_trig > d1_trig,
                "declining callback that also bumped epoch must revalidate first dispatch (d0={d0_trig}, d1={d1_trig})"
            );
            // Subsequent batches also execute ADD2_LOOP.
            cpu.run_batch(&mut bus, 300, &[]);
            let d0_delta = cpu.d(0).wrapping_sub(d0_after);
            let d1_delta = cpu.d(1).wrapping_sub(d1_after);
            assert!(d1_delta > 0);
            assert_eq!(d0_delta, d1_delta * 2);
            break;
        }
    }
    assert!(
        observed_bump,
        "test must reach declining mark_code_page on page 15"
    );
}
