//! Linear-memory ABI shared between Rust and emitted WebAssembly 68k regions.
//!
//! Emitted modules import `"env"."memory"` and receive pointers to two small
//! fixed-layout little-endian structs:
//! - [`WasmCpuState`] (`104` bytes): architectural registers (`D0..D7`, `A0..A7`),
//!   `PC`, `PPC`, `IR`, split CCR flags (`X`, `N`, `not_Z`, `V`, `C`),
//!   `address_mask`, and CPU-family flags.
//! - [`WasmExecCtx`] (`48` bytes): per-invocation instruction budget, direct
//!   RAM window descriptor (`FastMem` or `TrackedMem`), optional page-granular
//!   `tracked_store_filter` pointer, watchpoint sentinel, stop reason, and
//!   expected `code_page_epoch`.

use crate::core::cpu::{CFLAG_SET, CpuCore, NFLAG_SET, VFLAG_SET, XFLAG_SET};
use crate::core::op_cache::is_pre_68020;

/// Bit index in the `i64` returned by imported host memory helpers indicating
/// a fault, observer bail, or code-epoch invalidation.
pub const WASM_FAULT_BIT: u32 = 32;

/// Normal completion: instruction budget exhausted or control exited the region.
pub const WASM_STOPPED_NONE: u32 = 0;

/// Early bail due to a host memory fault, 68000 odd-address alignment error,
/// self-modifying-code epoch change, or fallback request. The caller resumes
/// the interpreter at the updated `state.pc`.
pub const WASM_STOPPED_BAIL: u32 = 1;

/// Execution stopped because the region reached the watch PC configured via
/// [`WasmExecCtx::set_stop_pc`].
pub const WASM_STOPPED_WATCH_PC: u32 = 2;

/// Flag bit in `WasmCpuState::flags` indicating a 68000/68008/68010 CPU that
/// faults on odd-address word/long memory accesses.
pub const WASM_FLAG_PRE_68020: u32 = 1;

/// Page shift (`4096` bytes) used by `tracked_store_filter` and code-page
/// epoch tracking.
pub const WASM_PAGE_SHIFT: u32 = 12;

/// Fixed little-endian transfer struct holding the architectural 68k state
/// accessed by compiled WebAssembly regions.
#[derive(Clone, Debug, PartialEq, Eq)]
#[repr(align(8))]
pub struct WasmCpuState {
    raw: [u8; Self::SIZE],
}

impl WasmCpuState {
    /// Total byte size of [`WasmCpuState`].
    pub const SIZE: usize = 104;
    /// Byte offset of `dar[0..16]` (`D0..D7` at `0..32`, `A0..A7` at `32..64`).
    pub const OFF_DAR: u64 = 0;
    /// Byte offset of `pc` (`u32`).
    pub const OFF_PC: u64 = 64;
    /// Byte offset of `ppc` (`u32`).
    pub const OFF_PPC: u64 = 68;
    /// Byte offset of `ir` (`u32`).
    pub const OFF_IR: u64 = 72;
    /// Byte offset of `x_flag` (`u32`: `0` or [`XFLAG_SET`]).
    pub const OFF_X_FLAG: u64 = 76;
    /// Byte offset of `n_flag` (`u32`: `0` or [`NFLAG_SET`]).
    pub const OFF_N_FLAG: u64 = 80;
    /// Byte offset of `not_z_flag` (`u32`: `0` = Z set, non-zero = Z clear).
    pub const OFF_NOT_Z_FLAG: u64 = 84;
    /// Byte offset of `v_flag` (`u32`: `0` or [`VFLAG_SET`]).
    pub const OFF_V_FLAG: u64 = 88;
    /// Byte offset of `c_flag` (`u32`: `0` or [`CFLAG_SET`]).
    pub const OFF_C_FLAG: u64 = 92;
    /// Byte offset of `address_mask` (`u32`).
    pub const OFF_ADDRESS_MASK: u64 = 96;
    /// Byte offset of CPU-family bit flags (`u32`, e.g. [`WASM_FLAG_PRE_68020`]).
    pub const OFF_FLAGS: u64 = 100;

    /// Create a zeroed [`WasmCpuState`] with `address_mask = u32::MAX` and Z clear.
    pub fn new() -> Self {
        let mut s = Self {
            raw: [0u8; Self::SIZE],
        };
        s.write_u32(Self::OFF_NOT_Z_FLAG, 1);
        s.write_u32(Self::OFF_ADDRESS_MASK, u32::MAX);
        s
    }

    /// Snapshot the architectural registers and CCR flags from `cpu`.
    pub fn from_cpu(cpu: &CpuCore) -> Self {
        let mut s = Self {
            raw: [0u8; Self::SIZE],
        };
        for i in 0..16 {
            s.write_u32(Self::OFF_DAR + (i as u64) * 4, cpu.dar[i]);
        }
        s.write_u32(Self::OFF_PC, cpu.pc);
        s.write_u32(Self::OFF_PPC, cpu.ppc);
        s.write_u32(Self::OFF_IR, cpu.ir);
        s.write_u32(
            Self::OFF_X_FLAG,
            if cpu.x_flag != 0 { XFLAG_SET } else { 0 },
        );
        s.write_u32(
            Self::OFF_N_FLAG,
            if cpu.n_flag != 0 { NFLAG_SET } else { 0 },
        );
        s.write_u32(Self::OFF_NOT_Z_FLAG, cpu.not_z_flag);
        s.write_u32(
            Self::OFF_V_FLAG,
            if cpu.v_flag != 0 { VFLAG_SET } else { 0 },
        );
        s.write_u32(
            Self::OFF_C_FLAG,
            if cpu.c_flag != 0 { CFLAG_SET } else { 0 },
        );
        s.write_u32(Self::OFF_ADDRESS_MASK, cpu.address_mask);
        let flags = if is_pre_68020(cpu.cpu_type) {
            WASM_FLAG_PRE_68020
        } else {
            0
        };
        s.write_u32(Self::OFF_FLAGS, flags);
        s
    }

    /// Write the updated architectural registers and CCR flags back into `cpu`.
    pub fn apply_to_cpu(&self, cpu: &mut CpuCore) {
        for i in 0..16 {
            cpu.dar[i] = self.read_u32(Self::OFF_DAR + (i as u64) * 4);
        }
        cpu.pc = self.read_u32(Self::OFF_PC);
        cpu.ppc = self.read_u32(Self::OFF_PPC);
        cpu.ir = self.read_u32(Self::OFF_IR);
        cpu.x_flag = if self.read_u32(Self::OFF_X_FLAG) != 0 {
            XFLAG_SET
        } else {
            0
        };
        cpu.n_flag = if self.read_u32(Self::OFF_N_FLAG) != 0 {
            NFLAG_SET
        } else {
            0
        };
        cpu.not_z_flag = self.read_u32(Self::OFF_NOT_Z_FLAG);
        cpu.v_flag = if self.read_u32(Self::OFF_V_FLAG) != 0 {
            VFLAG_SET
        } else {
            0
        };
        cpu.c_flag = if self.read_u32(Self::OFF_C_FLAG) != 0 {
            CFLAG_SET
        } else {
            0
        };
    }

    /// Borrow the raw ABI bytes.
    pub fn as_bytes(&self) -> &[u8; Self::SIZE] {
        &self.raw
    }

    /// Mutably borrow the raw ABI bytes.
    pub fn as_bytes_mut(&mut self) -> &mut [u8; Self::SIZE] {
        &mut self.raw
    }

    /// Read `D0..D7` (`index` in `0..8`).
    pub fn d(&self, index: usize) -> u32 {
        debug_assert!(index < 8);
        self.read_u32(Self::OFF_DAR + (index as u64) * 4)
    }

    /// Read `A0..A7` (`index` in `0..8`).
    pub fn a(&self, index: usize) -> u32 {
        debug_assert!(index < 8);
        self.read_u32(Self::OFF_DAR + ((8 + index) as u64) * 4)
    }

    /// Read `PC`.
    pub fn pc(&self) -> u32 {
        self.read_u32(Self::OFF_PC)
    }

    /// Read `PPC`.
    pub fn ppc(&self) -> u32 {
        self.read_u32(Self::OFF_PPC)
    }

    /// Read `IR`.
    pub fn ir(&self) -> u32 {
        self.read_u32(Self::OFF_IR)
    }

    /// Compute the canonical 5-bit CCR (`X N Z V C` in bits `4..=0`).
    pub fn ccr(&self) -> u8 {
        let mut ccr = 0u8;
        if self.read_u32(Self::OFF_X_FLAG) != 0 {
            ccr |= 0x10;
        }
        if self.read_u32(Self::OFF_N_FLAG) != 0 {
            ccr |= 0x08;
        }
        if self.read_u32(Self::OFF_NOT_Z_FLAG) == 0 {
            ccr |= 0x04;
        }
        if self.read_u32(Self::OFF_V_FLAG) != 0 {
            ccr |= 0x02;
        }
        if self.read_u32(Self::OFF_C_FLAG) != 0 {
            ccr |= 0x01;
        }
        ccr
    }

    #[inline]
    fn read_u32(&self, off: u64) -> u32 {
        let i = off as usize;
        u32::from_le_bytes(self.raw[i..i + 4].try_into().unwrap())
    }

    #[inline]
    fn write_u32(&mut self, off: u64, val: u32) {
        let i = off as usize;
        self.raw[i..i + 4].copy_from_slice(&val.to_le_bytes());
    }
}

impl Default for WasmCpuState {
    fn default() -> Self {
        Self::new()
    }
}

/// Per-invocation execution context passed as the second `i32` argument to a
/// compiled WebAssembly region's exported `"run"` function.
#[derive(Clone, Debug, PartialEq, Eq)]
#[repr(align(8))]
pub struct WasmExecCtx {
    raw: [u8; Self::SIZE],
}

impl WasmExecCtx {
    /// Total byte size of [`WasmExecCtx`].
    pub const SIZE: usize = 48;
    /// Byte offset of `budget` (`u32`: max 68k instructions to retire).
    pub const OFF_BUDGET: u64 = 0;
    /// Byte offset of `ram_ptr` (`u32`: linear-memory offset of direct RAM window).
    pub const OFF_RAM_PTR: u64 = 4;
    /// Byte offset of `ram_base` (`u32`: guest base address of direct RAM window).
    pub const OFF_RAM_BASE: u64 = 8;
    /// Byte offset of `ram_len` (`u32`: direct RAM window length; `0` disables direct accesses).
    pub const OFF_RAM_LEN: u64 = 12;
    /// Byte offset of `store_filter_ptr` (`u32`: linear-memory pointer to `tracked_store_filter`
    /// byte array when `ram_base == 0`, or `0` if unused).
    pub const OFF_STORE_FILTER_PTR: u64 = 16;
    /// Byte offset of `ram_readonly` (`u32`: `1` forces all stores through host write helpers).
    pub const OFF_RAM_READONLY: u64 = 20;
    /// Byte offset of `stop_pc` (`u32`: optional watchpoint PC, or `u32::MAX` for none).
    pub const OFF_STOP_PC: u64 = 24;
    /// Byte offset of `stopped` (`u32`: exit reason, see [`WASM_STOPPED_NONE`]).
    pub const OFF_STOPPED: u64 = 28;
    /// Byte offset of `called_memory` (`u32`: set to `1` if any write or host helper ran).
    pub const OFF_CALLED_MEMORY: u64 = 32;
    /// Byte offset of `epoch` (`u64`: expected `code_page_epoch` on entry).
    pub const OFF_EPOCH: u64 = 40;

    /// Construct a new execution context with no direct RAM window enabled.
    pub fn new(budget: u32, epoch: u64) -> Self {
        let mut c = Self {
            raw: [0u8; Self::SIZE],
        };
        c.set_budget(budget);
        c.set_stop_pc(u32::MAX);
        c.set_epoch(epoch);
        c
    }

    /// Borrow the raw ABI bytes.
    pub fn as_bytes(&self) -> &[u8; Self::SIZE] {
        &self.raw
    }

    /// Mutably borrow the raw ABI bytes.
    pub fn as_bytes_mut(&mut self) -> &mut [u8; Self::SIZE] {
        &mut self.raw
    }

    /// Set the instruction budget for this region invocation.
    pub fn set_budget(&mut self, budget: u32) {
        self.write_u32(Self::OFF_BUDGET, budget);
    }

    /// Read the instruction budget.
    pub fn budget(&self) -> u32 {
        self.read_u32(Self::OFF_BUDGET)
    }

    /// Configure a direct-mapped guest RAM window in Wasm linear memory.
    ///
    /// - When `ram_readonly` is `false` and `store_filter_ptr == 0`, both reads
    ///   and writes within `[ram_base, ram_base + ram_len)` access linear memory
    ///   directly (`FastMem` contract).
    /// - When `ram_readonly` is `false` and `store_filter_ptr != 0` (requiring
    ///   `ram_base == 0`), stores check global byte `0` and page byte(s)
    ///   `1 + (addr >> 12)` in `store_filter_ptr`; non-zero bytes route through
    ///   the imported `write_*` host helpers (`TrackedMem` + store filter).
    /// - When `ram_readonly` is `true`, reads use linear memory directly while
    ///   all stores route through `write_*` host helpers.
    pub fn set_direct_ram(
        &mut self,
        ram_ptr: u32,
        ram_base: u32,
        ram_len: u32,
        store_filter_ptr: u32,
        ram_readonly: bool,
    ) {
        self.write_u32(Self::OFF_RAM_PTR, ram_ptr);
        self.write_u32(Self::OFF_RAM_BASE, ram_base);
        self.write_u32(Self::OFF_RAM_LEN, ram_len);
        self.write_u32(
            Self::OFF_STORE_FILTER_PTR,
            if ram_base == 0 { store_filter_ptr } else { 0 },
        );
        self.write_u32(Self::OFF_RAM_READONLY, u32::from(ram_readonly));
    }

    /// Disable direct RAM access so every load and store uses imported host helpers.
    pub fn clear_direct_ram(&mut self) {
        self.set_direct_ram(0, 0, 0, 0, true);
    }

    /// Set an optional stop/watch PC (`u32::MAX` disables).
    pub fn set_stop_pc(&mut self, pc: u32) {
        self.write_u32(Self::OFF_STOP_PC, pc);
    }

    /// Read the exit stop reason ([`WASM_STOPPED_NONE`], [`WASM_STOPPED_BAIL`],
    /// or [`WASM_STOPPED_WATCH_PC`]).
    pub fn stopped(&self) -> u32 {
        self.read_u32(Self::OFF_STOPPED)
    }

    /// Clear `stopped` and `called_memory` before a fresh invocation.
    pub fn reset_run_flags(&mut self) {
        self.write_u32(Self::OFF_STOPPED, WASM_STOPPED_NONE);
        self.write_u32(Self::OFF_CALLED_MEMORY, 0);
    }

    /// Whether the region executed any write or imported host memory helper.
    pub fn called_memory(&self) -> bool {
        self.read_u32(Self::OFF_CALLED_MEMORY) != 0
    }

    /// Set the expected `code_page_epoch`.
    pub fn set_epoch(&mut self, epoch: u64) {
        let i = Self::OFF_EPOCH as usize;
        self.raw[i..i + 8].copy_from_slice(&epoch.to_le_bytes());
    }

    /// Read the expected `code_page_epoch`.
    pub fn epoch(&self) -> u64 {
        let i = Self::OFF_EPOCH as usize;
        u64::from_le_bytes(self.raw[i..i + 8].try_into().unwrap())
    }

    #[inline]
    fn read_u32(&self, off: u64) -> u32 {
        let i = off as usize;
        u32::from_le_bytes(self.raw[i..i + 4].try_into().unwrap())
    }

    #[inline]
    fn write_u32(&mut self, off: u64, val: u32) {
        let i = off as usize;
        self.raw[i..i + 4].copy_from_slice(&val.to_le_bytes());
    }
}

impl Default for WasmExecCtx {
    fn default() -> Self {
        Self::new(0, 0)
    }
}
