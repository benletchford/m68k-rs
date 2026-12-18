//! Asynchronous WebAssembly region compilation, stale-result invalidation, and
//! dispatch lifecycle for 68k execution.
//!
//! Mirrors the `ppc-rs` `jit-wasm` lifecycle: hot cyclic regions are discovered
//! via [`build_region`], emitted to standalone WebAssembly modules via
//! [`compile_region`], handed to the embedder as [`WasmCompileJob`]s for
//! off-thread / `WebAssembly.compile` compilation while the interpreter keeps
//! running, and re-validated against guest memory and [`AddressBus::code_page_epoch`]
//! before installation and dispatch.

use std::collections::{HashMap, VecDeque};

use crate::core::cpu::CpuCore;
use crate::core::execute::BatchHookOutcome;
use crate::core::memory::AddressBus;
use crate::core::op_cache::{WasmBranchHook, WasmHookAction};
use crate::core::types::CpuType;
use crate::{BatchExit, BatchResult};

use super::abi::{
    WASM_STOPPED_BAIL, WASM_STOPPED_NONE, WASM_STOPPED_WATCH_PC, WasmCpuState, WasmExecCtx,
};
use super::emit::compile_region;
use super::region::{WasmRegion, build_region};

const DEFAULT_WASM_HOT_THRESHOLD: u32 = 64;
const DEFAULT_WASM_MAX_PENDING: usize = 32;
const DEFAULT_WASM_MAX_INSTALLED: usize = 256;
const COVERED_HOT_FACTOR: u32 = 8;
/// Number of full-budget runs sampled before deciding whether an installed
/// region is profitable enough to justify the host->Wasm call boundary.
const DEMOTE_SAMPLE_RUNS: u32 = 32;
/// Minimum average retired 68k instructions per Wasm call over the sample
/// window; shorter regions are demoted back to the in-process trace cache.
const DEMOTE_MIN_AVG_INSNS: u64 = 64;
/// Demote any region that bails on at least half of its sampled runs.
const DEMOTE_MAX_BAILS: u32 = 16;

/// L1-resident direct-mapped filter for installed region entry PCs
/// (8,192 × 4 B = 32 KiB, allocated lazily when the first region installs).
const INSTALLED_FILTER_ENTRIES: usize = 1 << 13;
const INSTALLED_FILTER_MASK: usize = INSTALLED_FILTER_ENTRIES - 1;
const FILTER_EMPTY: u32 = 0;
const FILTER_COLLISION: u32 = 1;

/// Compact direct-mapped hotness table (16,384 × 8 B = 128 KiB, allocated
/// lazily on first profiled PC).
const PROFILE_TABLE_ENTRIES: usize = 1 << 14;
const PROFILE_TABLE_MASK: usize = PROFILE_TABLE_ENTRIES - 1;

/// Configuration for [`WasmJitManager`].
#[derive(Debug, Clone)]
pub struct WasmJitConfig {
    /// Dynamic observations before a hot PC builds a cyclic WebAssembly region
    /// and queues asynchronous compilation. `u32::MAX` disables automatic
    /// region queueing.
    pub hot_threshold: u32,
    /// Maximum number of concurrent in-flight WebAssembly compilations.
    pub max_pending: usize,
    /// Maximum number of installed WebAssembly regions retained simultaneously.
    /// When full, installing a new region evicts the oldest installed region
    /// and queues its handle in [`WasmJitManager::take_retired_handles`].
    pub max_installed: usize,
}

impl Default for WasmJitConfig {
    fn default() -> Self {
        Self {
            hot_threshold: DEFAULT_WASM_HOT_THRESHOLD,
            max_pending: DEFAULT_WASM_MAX_PENDING,
            max_installed: DEFAULT_WASM_MAX_INSTALLED,
        }
    }
}

/// Counters describing WebAssembly JIT activity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WasmJitStats {
    /// Regions queued for asynchronous WebAssembly compilation.
    pub regions_queued: u64,
    /// Regions successfully compiled to WebAssembly bytecode.
    pub regions_compiled: u64,
    /// Compiled regions installed after passing pre-install validation.
    pub regions_installed: u64,
    /// Candidate PCs declined during region building or bytecode emission.
    pub regions_declined: u64,
    /// Asynchronous compilation results discarded because code, epoch, or CPU
    /// configuration changed before installation.
    pub stale_discarded: u64,
    /// Previously installed regions dropped after code invalidation,
    /// configuration change, or cache eviction.
    pub regions_invalidated: u64,
    /// Dispatched WebAssembly region invocations.
    pub region_runs: u64,
    /// Guest 68k instructions retired by WebAssembly regions.
    pub region_instructions: u64,
}

/// Opaque host handle identifying an instantiated WebAssembly region module
/// (for example, an index into a JavaScript array of instances in a Web Worker).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WasmRegionHandle(pub u32);

/// One asynchronously compiling WebAssembly region handed to the host runtime.
#[derive(Debug, Clone)]
pub struct WasmCompileJob {
    /// Monotonic job identifier to pass back to [`WasmJitManager::complete_compile`].
    pub id: u64,
    /// Entry guest PC of block 0 in this region.
    pub entry_pc: u32,
    /// Snapshot of [`AddressBus::code_page_epoch`] when the region was built
    /// (`0` if epoch tracking was unavailable or ineligible).
    pub epoch: u64,
    /// CPU family for which the module was compiled.
    pub cpu_type: CpuType,
    /// CPU address mask for which the module was compiled.
    pub address_mask: u32,
    /// Standalone WebAssembly binary module bytes ready for `WebAssembly.compile`.
    pub wasm_bytes: Vec<u8>,
}

/// Outcome of [`WasmJitManager::complete_compile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WasmInstallOutcome {
    /// Code and CPU configuration are still current; `handle` is now active at `entry_pc`.
    Installed {
        /// Entry guest PC where `handle` was installed.
        entry_pc: u32,
        /// Newly installed handle.
        handle: WasmRegionHandle,
        /// Previously installed handle at `entry_pc`, if replaced.
        replaced: Option<WasmRegionHandle>,
    },
    /// Code, epoch, or CPU configuration changed before installation (or the
    /// job was explicitly invalidated); the host must discard `handle`.
    DiscardedStale,
    /// Unknown or already-completed job id; the host must discard `handle`.
    UnknownJob,
}

/// Validated region entry ready to dispatch at the current `pc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WasmDispatch {
    /// Host handle of the instantiated WebAssembly region module.
    pub handle: WasmRegionHandle,
    /// Validated `code_page_epoch` to place in [`WasmExecCtx::set_epoch`]
    /// (`0` when epoch tracking is inactive or opted out for this region).
    pub epoch: u64,
    /// Number of 68k instructions in block 0 (minimum budget to enter).
    pub entry_len: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum ProfileState {
    #[default]
    Counting,
    Covered,
    Declined,
}

#[derive(Debug, Clone, Copy, Default)]
struct ProfileSlot {
    pc: u32,
    hits: u16,
    state: ProfileState,
}

#[derive(Debug, Clone)]
struct PendingRegion {
    region: WasmRegion,
    invalidated: bool,
}

#[derive(Debug, Clone)]
struct InstalledRegion {
    handle: WasmRegionHandle,
    region: WasmRegion,
    validated_epoch: u64,
    epoch_opt_out: bool,
    sample_runs: u32,
    sample_bails: u32,
    sample_insns: u64,
    sample_settled: bool,
}

/// Manages hot-region discovery, asynchronous WebAssembly compilation jobs,
/// pre-install stale-result invalidation, code-page epoch validation, and
/// dispatch of installed 68k WebAssembly regions.
#[derive(Debug, Clone)]
pub struct WasmJitManager {
    config: WasmJitConfig,
    stats: WasmJitStats,
    next_job_id: u64,
    profile: Vec<ProfileSlot>,
    installed_filter: Vec<u32>,
    installed: HashMap<u32, InstalledRegion>,
    install_order: VecDeque<u32>,
    pending: HashMap<u64, PendingRegion>,
    pending_by_entry: HashMap<u32, u64>,
    ready_jobs: Vec<WasmCompileJob>,
    retired_handles: Vec<WasmRegionHandle>,
    skip_pc_once: Option<u32>,
    batch_skip_dispatch_pc: Option<u32>,
}

impl Default for WasmJitManager {
    fn default() -> Self {
        Self::new(WasmJitConfig::default())
    }
}

impl WasmJitManager {
    /// Create a new manager with the given configuration.
    pub fn new(config: WasmJitConfig) -> Self {
        Self {
            config,
            stats: WasmJitStats::default(),
            next_job_id: 1,
            profile: Vec::new(),
            installed_filter: Vec::new(),
            installed: HashMap::new(),
            install_order: VecDeque::new(),
            pending: HashMap::new(),
            pending_by_entry: HashMap::new(),
            ready_jobs: Vec::new(),
            retired_handles: Vec::new(),
            skip_pc_once: None,
            batch_skip_dispatch_pc: None,
        }
    }

    #[inline]
    fn profile_index(pc: u32) -> usize {
        (((pc >> 1) ^ (pc >> 15)) as usize) & PROFILE_TABLE_MASK
    }

    #[inline]
    fn filter_index(pc: u32) -> usize {
        (((pc >> 1) ^ (pc >> 14)) as usize) & INSTALLED_FILTER_MASK
    }

    #[inline]
    fn filter_tag(pc: u32) -> u32 {
        // Valid 68k instruction PCs are 2-byte aligned, so `(pc >> 1) <= 0x7FFF_FFFF`
        // and `(pc >> 1) + 2` is in `2..=0x8000_0001`, never colliding with
        // `FILTER_EMPTY` (0) or `FILTER_COLLISION` (1).
        (pc >> 1) + 2
    }

    #[inline]
    fn ensure_profile(&mut self) {
        if self.profile.is_empty() {
            self.profile = vec![ProfileSlot::default(); PROFILE_TABLE_ENTRIES];
        }
    }

    fn record_installed_filter(&mut self, entry_pc: u32) {
        if self.installed_filter.is_empty() {
            self.installed_filter = vec![FILTER_EMPTY; INSTALLED_FILTER_ENTRIES];
        }
        let idx = Self::filter_index(entry_pc);
        let tag = Self::filter_tag(entry_pc);
        let slot = &mut self.installed_filter[idx];
        if *slot == FILTER_EMPTY || *slot == tag {
            *slot = tag;
        } else {
            *slot = FILTER_COLLISION;
        }
    }

    fn rebuild_installed_filter(&mut self) {
        if self.installed_filter.is_empty() {
            return;
        }
        self.installed_filter.fill(FILTER_EMPTY);
        for &entry_pc in self.installed.keys() {
            let idx = Self::filter_index(entry_pc);
            let tag = Self::filter_tag(entry_pc);
            let slot = &mut self.installed_filter[idx];
            if *slot == FILTER_EMPTY || *slot == tag {
                *slot = tag;
            } else {
                *slot = FILTER_COLLISION;
            }
        }
    }

    /// Borrow the current configuration.
    pub fn config(&self) -> &WasmJitConfig {
        &self.config
    }

    /// Snapshot cumulative WebAssembly JIT statistics.
    pub fn stats(&self) -> WasmJitStats {
        self.stats
    }

    /// Number of compilations currently awaiting [`Self::complete_compile`].
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Number of currently installed WebAssembly regions.
    pub fn installed_count(&self) -> usize {
        self.installed.len()
    }

    /// Drain newly emitted WebAssembly compilation jobs for the host to compile
    /// asynchronously (for example with `WebAssembly.compile(job.wasm_bytes)`).
    pub fn take_pending_compiles(&mut self) -> Vec<WasmCompileJob> {
        std::mem::take(&mut self.ready_jobs)
    }

    /// Drain handles of previously installed regions that were invalidated,
    /// replaced, or evicted so the host can release their JS/Wasm instances.
    pub fn take_retired_handles(&mut self) -> Vec<WasmRegionHandle> {
        std::mem::take(&mut self.retired_handles)
    }

    /// Explicitly invalidate all installed and in-flight regions (for example
    /// on guest cache flush or code remapping). Any in-flight compilation will
    /// return [`WasmInstallOutcome::DiscardedStale`] when it completes.
    pub fn invalidate_all(&mut self) {
        for pending in self.pending.values_mut() {
            pending.invalidated = true;
        }
        for (_, old) in self.installed.drain() {
            self.retired_handles.push(old.handle);
            self.stats.regions_invalidated += 1;
        }
        self.install_order.clear();
        if !self.installed_filter.is_empty() {
            self.installed_filter.fill(FILTER_EMPTY);
        }
        if !self.profile.is_empty() {
            self.profile.fill(ProfileSlot::default());
        }
        self.skip_pc_once = None;
        self.batch_skip_dispatch_pc = None;
    }

    /// Explicitly invalidate any installed or in-flight region overlapping
    /// guest address range `[start, start.saturating_add(len))`.
    pub fn invalidate_range(&mut self, start: u32, len: u32) {
        if len == 0 {
            return;
        }
        for pending in self.pending.values_mut() {
            if pending.region.overlaps_range(start, len) {
                pending.invalidated = true;
            }
        }
        let mut removed_any = false;
        self.installed.retain(|_, inst| {
            if inst.region.overlaps_range(start, len) {
                self.retired_handles.push(inst.handle);
                self.stats.regions_invalidated += 1;
                removed_any = true;
                false
            } else {
                true
            }
        });
        if removed_any {
            self.install_order
                .retain(|pc| self.installed.contains_key(pc));
            self.rebuild_installed_filter();
        }
        if !self.profile.is_empty() {
            for slot in &mut self.profile {
                if slot.state == ProfileState::Declined {
                    slot.state = ProfileState::Counting;
                    slot.hits = 0;
                }
            }
        }
    }

    #[inline]
    fn has_installed_pc(&self, pc: u32) -> bool {
        if self.installed.is_empty() || (pc & 1) != 0 {
            return false;
        }
        let filter_tag = self.installed_filter[Self::filter_index(pc)];
        if filter_tag == Self::filter_tag(pc) {
            true
        } else if filter_tag == FILTER_COLLISION {
            self.installed.contains_key(&pc)
        } else {
            false
        }
    }

    /// Record an observed guest PC during interpretation and queue an
    /// asynchronous WebAssembly compilation once it reaches
    /// [`WasmJitConfig::hot_threshold`].
    pub fn observe_pc<B: AddressBus + ?Sized>(&mut self, pc: u32, cpu: &CpuCore, bus: &mut B) {
        if self.config.hot_threshold == u32::MAX || (pc & 1) != 0 {
            return;
        }
        if !Self::cpu_eligible(cpu) {
            return;
        }
        if !self.bump_profile_pc(pc) {
            return;
        }
        if self.pending.len() < self.config.max_pending
            && !self.installed.contains_key(&pc)
            && !self.pending_by_entry.contains_key(&pc)
        {
            self.queue_compile(pc, cpu.cpu_type, cpu.address_mask, bus);
        }
    }

    #[inline]
    fn bump_profile_pc(&mut self, pc: u32) -> bool {
        self.ensure_profile();
        let idx = Self::profile_index(pc);
        let slot = &mut self.profile[idx];
        if slot.pc != pc {
            *slot = ProfileSlot {
                pc,
                hits: 1,
                state: ProfileState::Counting,
            };
            return self.config.hot_threshold <= 1;
        }
        if slot.state == ProfileState::Declined {
            return false;
        }
        slot.hits = slot.hits.saturating_add(1);
        match slot.state {
            ProfileState::Counting => u32::from(slot.hits) >= self.config.hot_threshold.max(1),
            ProfileState::Covered => {
                let trigger = self
                    .config
                    .hot_threshold
                    .saturating_mul(COVERED_HOT_FACTOR)
                    .max(1);
                u32::from(slot.hits) >= trigger
            }
            ProfileState::Declined => false,
        }
    }

    /// Immediately attempt to decode and emit a cyclic WebAssembly region
    /// rooted at `entry_pc`, enqueueing a [`WasmCompileJob`] on success.
    ///
    /// Returns the newly assigned job id, or `None` if `entry_pc` is already
    /// pending/installed, the pending queue is full, the region is acyclic or
    /// unsupported, or the bus's `code_page_epoch` moved during decoding.
    pub fn queue_compile<B: AddressBus + ?Sized>(
        &mut self,
        entry_pc: u32,
        cpu_type: CpuType,
        address_mask: u32,
        bus: &mut B,
    ) -> Option<u64> {
        if (entry_pc & 1) != 0
            || self.pending.len() >= self.config.max_pending
            || self.installed.contains_key(&entry_pc)
            || self.pending_by_entry.contains_key(&entry_pc)
        {
            return None;
        }

        let epoch0 = raw_valid_epoch(bus);
        let Some(region) = build_region(bus, entry_pc, cpu_type, address_mask) else {
            self.stats.regions_declined += 1;
            self.mark_profile_declined(entry_pc);
            return None;
        };

        // Ensure code_page_epoch did not change while decoding the region.
        if epoch0 != 0 && raw_valid_epoch(bus) != epoch0 {
            self.reset_profile_hits(entry_pc);
            return None;
        }

        let Some(wasm_bytes) = compile_region(&region) else {
            self.stats.regions_declined += 1;
            self.mark_profile_declined(entry_pc);
            return None;
        };

        for b in &region.blocks {
            self.mark_profile_covered(b.start_pc);
        }

        let id = self.next_job_id;
        self.next_job_id += 1;
        self.stats.regions_queued += 1;
        self.stats.regions_compiled += 1;

        self.pending.insert(
            id,
            PendingRegion {
                region,
                invalidated: false,
            },
        );
        self.pending_by_entry.insert(entry_pc, id);
        self.ready_jobs.push(WasmCompileJob {
            id,
            entry_pc,
            epoch: epoch0,
            cpu_type,
            address_mask,
            wasm_bytes,
        });
        Some(id)
    }

    /// Release a job after host compilation or instantiation fails.
    /// Any late completion is an unknown job, even after retrying the same PC.
    pub fn cancel_compile(&mut self, job_id: u64) -> bool {
        let Some(job) = self.pending.remove(&job_id) else {
            return false;
        };
        self.ready_jobs.retain(|job| job.id != job_id);
        self.pending_by_entry.remove(&job.region.entry_pc);
        for block in job.region.blocks {
            self.reset_profile_hits(block.start_pc);
        }
        true
    }

    /// Validate and install a finished asynchronous compilation.
    ///
    /// Revalidates explicit invalidation flags, CPU family/address mask,
    /// `code_page_epoch` (including post-[`AddressBus::mark_code_page`]
    /// re-entrancy checks), and every code byte against `bus`. If anything
    /// changed while compiling, returns [`WasmInstallOutcome::DiscardedStale`]
    /// and increments `stats.stale_discarded`.
    pub fn complete_compile<B: AddressBus + ?Sized>(
        &mut self,
        job_id: u64,
        handle: WasmRegionHandle,
        bus: &mut B,
        current_cpu_type: CpuType,
        current_address_mask: u32,
    ) -> WasmInstallOutcome {
        let Some(pending) = self.pending.remove(&job_id) else {
            return WasmInstallOutcome::UnknownJob;
        };
        let entry_pc = pending.region.entry_pc;
        if self.pending_by_entry.get(&entry_pc) == Some(&job_id) {
            self.pending_by_entry.remove(&entry_pc);
        }

        let config_ok = !pending.invalidated
            && pending.region.cpu_type == current_cpu_type
            && pending.region.address_mask == current_address_mask;

        if !config_ok {
            self.discard_stale(entry_pc);
            return WasmInstallOutcome::DiscardedStale;
        }

        // Validate code bytes and, if the bus supports eligible epoch tracking,
        // mark code pages with a post-mark epoch re-check so a re-entrant
        // `mark_code_page(&mut self)` mutation can never certify stale bytes.
        // Check `epoch_window_eligible` BEFORE sampling `code_page_epoch` so
        // `&mut self` calls inside window queries cannot invalidate `epoch0`.
        let mut epoch_opt_out = false;
        let window_ok = epoch_window_eligible(&pending.region, bus);
        let epoch0 = if window_ok { raw_valid_epoch(bus) } else { 0 };
        if !pending.region.validate_code(bus) {
            self.discard_stale(entry_pc);
            return WasmInstallOutcome::DiscardedStale;
        }

        let validated_epoch = if window_ok && epoch0 != 0 {
            let all_marked = mark_region_code_pages(&pending.region, bus);
            if raw_valid_epoch(bus) == epoch0 {
                if all_marked {
                    epoch0
                } else {
                    epoch_opt_out = true;
                    0
                }
            } else {
                // Epoch changed during `mark_code_page(&mut self, ...)`. Never
                // stamp the new epoch onto bytes read under the earlier one;
                // discard as stale if bytes changed, or install unstamped (0)
                // after revalidating.
                if !all_marked {
                    epoch_opt_out = true;
                }
                if !pending.region.validate_code(bus) {
                    self.discard_stale(entry_pc);
                    return WasmInstallOutcome::DiscardedStale;
                }
                0
            }
        } else {
            0
        };

        // Enforce `max_installed` capacity before inserting a fresh key.
        if !self.installed.contains_key(&entry_pc) && self.config.max_installed > 0 {
            while self.installed.len() >= self.config.max_installed {
                let Some(evict_pc) = self.install_order.pop_front() else {
                    break;
                };
                if let Some(evicted) = self.installed.remove(&evict_pc) {
                    self.retired_handles.push(evicted.handle);
                    self.stats.regions_invalidated += 1;
                    self.rebuild_installed_filter();
                }
            }
        }

        let replaced = self
            .installed
            .insert(
                entry_pc,
                InstalledRegion {
                    handle,
                    region: pending.region,
                    validated_epoch,
                    epoch_opt_out,
                    sample_runs: 0,
                    sample_bails: 0,
                    sample_insns: 0,
                    sample_settled: false,
                },
            )
            .map(|old| {
                self.retired_handles.push(old.handle);
                old.handle
            });
        if replaced.is_none() {
            self.install_order.push_back(entry_pc);
        }
        self.record_installed_filter(entry_pc);
        crate::core::trace_jit::evict_trace_at(entry_pc);
        self.stats.regions_installed += 1;

        WasmInstallOutcome::Installed {
            entry_pc,
            handle,
            replaced,
        }
    }

    /// Look up an installed, current, watchpoint-clear region at `cpu.pc`.
    ///
    /// Performs an O(1) filter check for cold PCs. On a hit, checks CPU
    /// eligibility, verifies `code_page_epoch` (re-validating bytes and
    /// re-checking `mark_code_page` re-entrancy whenever epoch tracking is
    /// absent, opted out, or advanced), and ensures no `watch_pcs` entry falls
    /// inside the region.
    pub fn lookup_dispatch<B: AddressBus + ?Sized>(
        &mut self,
        cpu: &CpuCore,
        bus: &mut B,
        watch_pcs: &[u32],
    ) -> Option<WasmDispatch> {
        let pc = cpu.pc;
        if self.installed.is_empty() || (pc & 1) != 0 || !Self::cpu_eligible(cpu) {
            return None;
        }
        let filter_tag = self.installed_filter[Self::filter_index(pc)];
        if filter_tag != Self::filter_tag(pc) && filter_tag != FILTER_COLLISION {
            return None;
        }
        self.lookup_dispatch_hit(cpu, bus, watch_pcs)
    }

    fn lookup_dispatch_hit<B: AddressBus + ?Sized>(
        &mut self,
        cpu: &CpuCore,
        bus: &mut B,
        watch_pcs: &[u32],
    ) -> Option<WasmDispatch> {
        let pc = cpu.pc;
        let inst = self.installed.get_mut(&pc)?;

        if inst.region.cpu_type != cpu.cpu_type || inst.region.address_mask != cpu.address_mask {
            self.drop_installed(pc);
            return None;
        }

        let window_ok = !inst.epoch_opt_out && epoch_window_eligible(&inst.region, bus);
        let epoch0 = if window_ok { raw_valid_epoch(bus) } else { 0 };
        let epoch_eligible = window_ok && epoch0 != 0;

        let dispatch_epoch = if epoch_eligible && inst.validated_epoch == epoch0 {
            epoch0
        } else {
            if !inst.region.validate_code(bus) {
                self.drop_installed(pc);
                return None;
            }
            if epoch_eligible {
                let all_marked = mark_region_code_pages(&inst.region, bus);
                if raw_valid_epoch(bus) == epoch0 {
                    if all_marked {
                        inst.validated_epoch = epoch0;
                        epoch0
                    } else {
                        inst.epoch_opt_out = true;
                        inst.validated_epoch = 0;
                        0
                    }
                } else {
                    // Re-entrant epoch change inside `mark_code_page(&mut self)`:
                    // never stamp the new epoch, and re-validate before dispatch.
                    if !all_marked {
                        inst.epoch_opt_out = true;
                    }
                    inst.validated_epoch = 0;
                    if !inst.region.validate_code(bus) {
                        self.drop_installed(pc);
                        return None;
                    }
                    0
                }
            } else {
                // Clear any stale stamp while epoch tracking is ineligible so
                // resuming `TrackedMem` with the same epoch still revalidates.
                inst.validated_epoch = 0;
                0
            }
        };

        // Decline dispatch if any watched PC lies inside this region (the
        // interpreter enforces exact instruction-level watchpoints).
        for &w in watch_pcs {
            if inst.region.contains_pc(w) {
                return None;
            }
        }

        Some(WasmDispatch {
            handle: inst.handle,
            epoch: dispatch_epoch,
            entry_len: inst.region.entry_len(),
        })
    }

    /// Execute up to `max_instructions` on `cpu` and `bus`, dispatching
    /// installed WebAssembly regions (with direct region-to-region chaining)
    /// via `run_region`, falling back cleanly to [`CpuCore::run_batch`] for
    /// uncompiled/bailing instructions, and profiling hot PCs for async
    /// compilation.
    ///
    /// `run_region` receives `(handle, state, ctx, cpu, bus)` and must invoke
    /// the compiled module's exported `"run"` function and return the number
    /// of retired 68k instructions (with `ctx.stopped()` populated on exit).
    pub fn run_batch<B, Run>(
        &mut self,
        cpu: &mut CpuCore,
        bus: &mut B,
        max_instructions: u32,
        watch_pcs: &[u32],
        mut run_region: Run,
    ) -> BatchResult
    where
        B: AddressBus,
        Run: FnMut(
            WasmRegionHandle,
            &mut WasmCpuState,
            &mut WasmExecCtx,
            &mut CpuCore,
            &mut B,
        ) -> u32,
    {
        let boundaries = bus.wants_batch_boundaries();
        let mut retired = 0u32;
        self.batch_skip_dispatch_pc = None;

        loop {
            if boundaries && bus.batch_boundary(retired, cpu.pc, cpu.get_sr()) {
                self.batch_skip_dispatch_pc = None;
                return BatchResult {
                    instructions: retired,
                    exit: BatchExit::BoundaryRequested,
                };
            }
            if retired >= max_instructions {
                self.batch_skip_dispatch_pc = None;
                return BatchResult {
                    instructions: retired,
                    exit: BatchExit::BudgetExhausted,
                };
            }
            let remaining = max_instructions - retired;

            // Try dispatching an installed Wasm region at `cpu.pc` (unless we
            // just bailed at this PC and need the interpreter to execute 1 op).
            let skip = self.skip_pc_once.is_some() && self.skip_pc_once.take() == Some(cpu.pc);
            if !skip && !self.installed.is_empty() {
                if let Some(first) = self.lookup_dispatch(cpu, bus, watch_pcs) {
                    if remaining >= first.entry_len {
                        let mut state = WasmCpuState::from_cpu(cpu);
                        let mut ctx = WasmExecCtx::new(remaining, first.epoch);
                        let mut dispatch = first;
                        let mut dispatch_pc = cpu.pc;
                        let mut chain_total = 0u32;
                        let mut chain_runs = 0u64;
                        let mut stop_reason = WASM_STOPPED_NONE;

                        loop {
                            let rem = remaining - chain_total;
                            if rem < dispatch.entry_len {
                                break;
                            }
                            ctx.set_budget(rem);
                            ctx.set_epoch(dispatch.epoch);
                            ctx.reset_run_flags();

                            let completed =
                                run_region(dispatch.handle, &mut state, &mut ctx, cpu, bus);
                            let stopped = ctx.stopped();
                            if completed > 0 {
                                chain_total = chain_total.saturating_add(completed);
                                chain_runs += 1;
                            }
                            if rem >= 128
                                && stopped != WASM_STOPPED_WATCH_PC
                                && (completed > 0 || stopped == WASM_STOPPED_BAIL)
                            {
                                self.record_region_sample(dispatch_pc, completed, stopped);
                            }
                            if stopped != WASM_STOPPED_NONE {
                                stop_reason = stopped;
                                break;
                            }
                            if completed == 0 || chain_total >= remaining {
                                break;
                            }

                            // Check direct region-to-region chaining at the new PC.
                            if boundaries {
                                state.apply_to_cpu(cpu);
                            }
                            if boundaries
                                && bus.batch_boundary(
                                    retired + chain_total,
                                    state.pc(),
                                    cpu.get_sr(),
                                )
                            {
                                retired = retired.saturating_add(chain_total);
                                self.stats.region_runs += chain_runs;
                                self.stats.region_instructions += u64::from(chain_total);
                                self.batch_skip_dispatch_pc = None;
                                return BatchResult {
                                    instructions: retired,
                                    exit: BatchExit::BoundaryRequested,
                                };
                            }

                            let next_pc = state.pc();
                            if watch_pcs.contains(&next_pc) {
                                state.apply_to_cpu(cpu);
                                retired = retired.saturating_add(chain_total);
                                self.stats.region_runs += chain_runs;
                                self.stats.region_instructions += u64::from(chain_total);
                                self.batch_skip_dispatch_pc = None;
                                return BatchResult {
                                    instructions: retired,
                                    exit: BatchExit::WatchedPc { pc: next_pc },
                                };
                            }

                            // Temporarily reflect `next_pc` for lookup without full flush.
                            let saved_pc = cpu.pc;
                            cpu.pc = next_pc;
                            let next = self.lookup_dispatch(cpu, bus, watch_pcs);
                            cpu.pc = saved_pc;

                            let Some(next_dispatch) = next else {
                                break;
                            };
                            if remaining - chain_total < next_dispatch.entry_len {
                                break;
                            }
                            dispatch = next_dispatch;
                            dispatch_pc = next_pc;
                        }

                        if chain_total > 0 {
                            state.apply_to_cpu(cpu);
                            retired = retired.saturating_add(chain_total);
                            self.stats.region_runs += chain_runs;
                            self.stats.region_instructions += u64::from(chain_total);
                        }

                        if stop_reason == WASM_STOPPED_WATCH_PC {
                            self.batch_skip_dispatch_pc = None;
                            return BatchResult {
                                instructions: retired,
                                exit: BatchExit::WatchedPc { pc: cpu.pc },
                            };
                        }
                        if stop_reason == WASM_STOPPED_BAIL {
                            // Hand control to the interpreter for 1 instruction at the
                            // bailing PC (e.g. 68000 address error, bus fault, tracked
                            // copy notification, or self-modifying code).
                            self.skip_pc_once = Some(cpu.pc);
                            continue;
                        }
                        if chain_total > 0 {
                            if watch_pcs.contains(&cpu.pc) {
                                self.batch_skip_dispatch_pc = None;
                                return BatchResult {
                                    instructions: retired,
                                    exit: BatchExit::WatchedPc { pc: cpu.pc },
                                };
                            }
                            continue;
                        }
                    } else {
                        // Budget too short for `first.entry_len`: don't re-yield
                        // at this PC for the tail of this batch.
                        self.batch_skip_dispatch_pc = Some(cpu.pc);
                    }
                } else if self.installed.contains_key(&cpu.pc) {
                    // Installed region declined (e.g. watched PC inside region):
                    // avoid repeatedly yielding at this PC during this batch.
                    self.batch_skip_dispatch_pc = Some(cpu.pc);
                }
            }

            // Interpreter fallback: step 1 op if recovering from a bail, otherwise
            // run with full remaining budget and let the in-loop backward-branch
            // hook yield immediately on installed loop heads or hot-threshold hits.
            let target_limit = if skip { retired + 1 } else { max_instructions };
            match cpu.run_batch_from_hooked(bus, target_limit, watch_pcs, retired, self) {
                BatchHookOutcome::Done(sub) => {
                    retired = sub.instructions;
                    if skip && sub.exit == BatchExit::BudgetExhausted {
                        continue;
                    }
                    self.batch_skip_dispatch_pc = None;
                    return BatchResult {
                        instructions: retired,
                        exit: sub.exit,
                    };
                }
                BatchHookOutcome::WasmDispatch { instructions } => {
                    retired = instructions;
                    continue;
                }
                BatchHookOutcome::WasmObserve { instructions, pc } => {
                    retired = instructions;
                    if Self::cpu_eligible(cpu) {
                        if self.pending_by_entry.contains_key(&pc)
                            || self.pending.len() >= self.config.max_pending
                        {
                            self.mark_profile_covered(pc);
                        } else {
                            self.queue_compile(pc, cpu.cpu_type, cpu.address_mask, bus);
                        }
                    } else {
                        self.reset_profile_hits(pc);
                    }
                    continue;
                }
            }
        }
    }

    #[inline]
    fn cpu_eligible(cpu: &CpuCore) -> bool {
        cpu.can_run_decoded_simple_ops() && !cpu.loop_mode && !(cpu.has_pmmu && cpu.pmmu_enabled)
    }

    fn mark_profile_covered(&mut self, pc: u32) {
        if let Some(slot) = self.profile.get_mut(Self::profile_index(pc))
            && slot.pc == pc
        {
            slot.state = ProfileState::Covered;
            slot.hits = 0;
        }
    }

    fn mark_profile_declined(&mut self, pc: u32) {
        self.ensure_profile();
        let idx = Self::profile_index(pc);
        self.profile[idx] = ProfileSlot {
            pc,
            hits: 0,
            state: ProfileState::Declined,
        };
    }

    fn reset_profile_hits(&mut self, pc: u32) {
        if let Some(slot) = self.profile.get_mut(Self::profile_index(pc))
            && slot.pc == pc
        {
            slot.state = ProfileState::Counting;
            slot.hits = 0;
        }
    }

    fn discard_stale(&mut self, entry_pc: u32) {
        self.stats.stale_discarded += 1;
        self.reset_profile_hits(entry_pc);
    }

    fn record_region_sample(&mut self, entry_pc: u32, completed: u32, stopped: u32) {
        let should_demote = {
            let Some(inst) = self.installed.get_mut(&entry_pc) else {
                return;
            };
            if inst.sample_settled {
                return;
            }
            inst.sample_runs += 1;
            inst.sample_insns += u64::from(completed);
            if stopped == WASM_STOPPED_BAIL {
                inst.sample_bails += 1;
            }
            if inst.sample_runs < DEMOTE_SAMPLE_RUNS {
                return;
            }
            let unprofitable = inst.sample_bails >= DEMOTE_MAX_BAILS
                || inst.sample_insns < u64::from(DEMOTE_SAMPLE_RUNS) * DEMOTE_MIN_AVG_INSNS;
            if !unprofitable {
                inst.sample_settled = true;
            }
            unprofitable
        };
        if should_demote {
            if let Some(old) = self.installed.remove(&entry_pc) {
                self.retired_handles.push(old.handle);
            }
            self.install_order
                .retain(|pc| self.installed.contains_key(pc));
            self.rebuild_installed_filter();
            self.mark_profile_declined(entry_pc);
        }
    }

    fn drop_installed(&mut self, entry_pc: u32) {
        if let Some(old) = self.installed.remove(&entry_pc) {
            self.retired_handles.push(old.handle);
            self.stats.regions_invalidated += 1;
        }
        self.install_order
            .retain(|pc| self.installed.contains_key(pc));
        self.rebuild_installed_filter();
        self.reset_profile_hits(entry_pc);
    }
}

/// Read `bus.code_page_epoch()` returning `0` if absent or reserved (`0` / `u64::MAX`).
#[inline]
fn raw_valid_epoch<B: AddressBus + ?Sized>(bus: &mut B) -> u64 {
    match bus.code_page_epoch() {
        Some(e) if e != 0 && e != u64::MAX => e,
        _ => 0,
    }
}

/// Verify that `bus` exposes a zero-based `TrackedMem` window covering all
/// code bytes of `region` without an overriding `FastMem` window, matching
/// the `AddressBus::code_page_epoch` / `mark_code_page` contract.
fn epoch_window_eligible<B: AddressBus + ?Sized>(region: &WasmRegion, bus: &mut B) -> bool {
    if bus.fast_mem().is_some() {
        return false;
    }
    if bus.fast_mem_regions().iter().any(Option::is_some) {
        return false;
    }
    bus.tracked_mem().is_some_and(|tm| {
        tm.base == 0
            && tm.len >= 4
            && !tm.ptr.is_null()
            && region.code_max_end() <= u64::from(tm.len)
    })
}

/// Notify `bus` of every 4 KiB code page touched by `region`, stopping on the
/// first declined page (`false`).
fn mark_region_code_pages<B: AddressBus + ?Sized>(region: &WasmRegion, bus: &mut B) -> bool {
    for &page in &region.code_pages {
        if !bus.mark_code_page(page) {
            return false;
        }
    }
    true
}

impl WasmBranchHook for WasmJitManager {
    const ACTIVE: bool = true;

    #[inline]
    fn on_loop_head(&mut self, pc: u32) -> WasmHookAction {
        if (pc & 1) != 0 {
            return WasmHookAction::Continue;
        }
        if self.batch_skip_dispatch_pc != Some(pc) && self.has_installed_pc(pc) {
            return WasmHookAction::Dispatch;
        }
        if self.config.hot_threshold == u32::MAX || self.pending.len() >= self.config.max_pending {
            return WasmHookAction::Continue;
        }
        if self.bump_profile_pc(pc) {
            WasmHookAction::Observe
        } else {
            WasmHookAction::Continue
        }
    }

    #[inline]
    fn on_hot_trace(&mut self, pc: u32) -> WasmHookAction {
        if (pc & 1) != 0
            || self.config.hot_threshold == u32::MAX
            || self.pending.len() >= self.config.max_pending
            || self.has_installed_pc(pc)
        {
            return WasmHookAction::Continue;
        }
        if !self.profile.is_empty() {
            let slot = &self.profile[Self::profile_index(pc)];
            if slot.pc == pc && slot.state == ProfileState::Declined {
                return WasmHookAction::Continue;
            }
        }
        if !self.pending_by_entry.is_empty() && self.pending_by_entry.contains_key(&pc) {
            return WasmHookAction::Continue;
        }
        WasmHookAction::Observe
    }
}
