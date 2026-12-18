//! WebAssembly code emitter for 68k cyclic [`WasmRegion`]s via `wasm-encoder`.
//!
//! Emits a standalone WebAssembly module importing `"env"."memory"` and seven
//! host helpers (`read_u8`, `read_u16`, `read_u32`, `write_u8`, `write_u16`,
//! `write_u32`, `code_changed`), and exporting `"run": (state: i32, ctx: i32) -> i32`.
//!
//! Live `D0..D7`/`A0..A7` registers and the split CCR flags stay in WebAssembly
//! locals across the entire loop and flush back to [`WasmCpuState`] once on exit.

use wasm_encoder::{
    BlockType, CodeSection, EntityType, ExportKind, ExportSection, Function, FunctionSection,
    ImportSection, Instruction as W, MemArg, MemoryType, Module, TypeSection, ValType,
};

use crate::core::cpu::{CFLAG_SET, NFLAG_SET, VFLAG_SET, XFLAG_SET};
use crate::core::op_cache::is_pre_68020;
use crate::core::types::{CpuType, Size};

use super::abi::{
    WASM_FAULT_BIT, WASM_PAGE_SHIFT, WASM_STOPPED_BAIL, WASM_STOPPED_NONE, WASM_STOPPED_WATCH_PC,
    WasmCpuState, WasmExecCtx,
};
use super::region::{
    AddrAluKind, AluKind, BitKind, ShiftKind, UnaryKind, WasmBlock, WasmEa, WasmInsn, WasmOp,
    WasmRegion, WasmTerm,
};

// Imported host helper function indices.
const FN_READ_U8: u32 = 0;
const FN_READ_U16: u32 = 1;
const FN_READ_U32: u32 = 2;
const FN_WRITE_U8: u32 = 3;
const FN_WRITE_U16: u32 = 4;
const FN_WRITE_U32: u32 = 5;
const FN_CODE_CHANGED: u32 = 6;
const FN_RUN: u32 = 7;

// Parameter local indices.
const L_STATE: u32 = 0;
const L_CTX: u32 = 1;

// Fixed scalar local indices (allocated after params 0..2).
const L_PC: u32 = 2;
const L_PPC: u32 = 3;
const L_IR: u32 = 4;
const L_X: u32 = 5;
const L_N: u32 = 6;
const L_NOT_Z: u32 = 7;
const L_V: u32 = 8;
const L_C: u32 = 9;
const L_RETIRED: u32 = 10;
const L_BUDGET: u32 = 11;
const L_CUR_BLOCK: u32 = 12;
const L_RAM_PTR: u32 = 13;
const L_RAM_BASE: u32 = 14;
const L_RAM_LEN: u32 = 15;
const L_RAM_LIM_W: u32 = 16;
const L_RAM_LIM_L: u32 = 17;
const L_WRAM_LEN: u32 = 18;
const L_WRAM_LIM_W: u32 = 19;
const L_WRAM_LIM_L: u32 = 20;
const L_FILTER_PTR: u32 = 21;
const L_STOP_PC: u32 = 22;
const L_EPOCH_NZ: u32 = 23;
// Scratch i32 locals
const L_EA: u32 = 24;
const L_SRC: u32 = 25;
const L_DST: u32 = 26;
const L_RES: u32 = 27;
const L_T0: u32 = 28;
const L_T1: u32 = 29;
const L_T2: u32 = 30;
const L_T3: u32 = 31;
const L_TMP_AN: u32 = 32;
const L_CHECK_STORE: u32 = 33;
// Fixed i64 locals (allocated right after fixed i32 locals)
const FIXED_I32_COUNT: u32 = 32; // indices 2..=33
const L_T64_R: u32 = 34;
const FIXED_I64_COUNT: u32 = 1; // index 34
const FIRST_REG_LOCAL: u32 = 35;

// Intra-block CCR flag liveness bitmask.
const FL_X: u8 = 1 << 0;
const FL_N: u8 = 1 << 1;
const FL_Z: u8 = 1 << 2;
const FL_V: u8 = 1 << 3;
const FL_C: u8 = 1 << 4;
const FL_NZVC: u8 = FL_N | FL_Z | FL_V | FL_C;
const FL_ALL: u8 = FL_X | FL_N | FL_Z | FL_V | FL_C;

#[inline]
fn cond_read_flags(cond: u8) -> u8 {
    match cond {
        0 | 1 => 0,
        2 | 3 => FL_C | FL_Z,
        4 | 5 => FL_C,
        6 | 7 => FL_Z,
        8 | 9 => FL_V,
        10 | 11 => FL_N,
        12 | 13 => FL_N | FL_V,
        14 | 15 => FL_N | FL_Z | FL_V,
        _ => FL_ALL,
    }
}

/// Returns `(reads, writes, can_bail_before_commit, writes_mem)` for `op`.
fn op_flag_effects(op: WasmOp) -> (u8, u8, bool, bool) {
    match op {
        WasmOp::Nop | WasmOp::Lea { .. } | WasmOp::Exg { .. } => (0, 0, false, false),
        WasmOp::Moveq { .. } | WasmOp::Swap { .. } | WasmOp::Ext { .. } | WasmOp::Extb { .. } => {
            (0, FL_NZVC, false, false)
        }
        WasmOp::Move { src, dst, .. } => {
            let rm = src.is_memory();
            let wm = dst.is_memory();
            (0, FL_NZVC, rm || wm, wm)
        }
        WasmOp::Movea { src, .. } => (0, 0, src.is_memory(), false),
        WasmOp::AddqSubq { dst, .. } => {
            if matches!(dst, WasmEa::AddrReg(_)) {
                (0, 0, false, false)
            } else {
                let m = dst.is_memory();
                (0, FL_ALL, m, m)
            }
        }
        WasmOp::AluToReg { kind, src, .. } => {
            let writes = match kind {
                AluKind::Add | AluKind::Sub => FL_ALL,
                _ => FL_NZVC,
            };
            (0, writes, src.is_memory(), false)
        }
        WasmOp::AluToMem { kind, dst, .. } | WasmOp::AluImm { kind, dst, .. } => {
            let writes = match kind {
                AluKind::Add | AluKind::Sub => FL_ALL,
                _ => FL_NZVC,
            };
            let m = dst.is_memory();
            (0, writes, m, m && kind != AluKind::Cmp)
        }
        WasmOp::AluAddr { kind, src, .. } => {
            let writes = if kind == AddrAluKind::Cmpa {
                FL_NZVC
            } else {
                0
            };
            (0, writes, src.is_memory(), false)
        }
        WasmOp::Unary { kind, dst, .. } => {
            let m = dst.is_memory();
            match kind {
                UnaryKind::Negx => (FL_X | FL_Z, FL_X | FL_N | FL_V | FL_C, m, m),
                UnaryKind::Neg => (0, FL_ALL, m, m),
                UnaryKind::Clr | UnaryKind::Not => (0, FL_NZVC, m, m),
                UnaryKind::Tst => (0, FL_NZVC, m, false),
            }
        }
        WasmOp::MulWord { src, .. } | WasmOp::MulLong { src, .. } => {
            (0, FL_NZVC, src.is_memory(), false)
        }
        WasmOp::DivWord { .. } => (0, FL_NZVC, true, false),
        WasmOp::AddxSubx { is_mem, .. } => {
            (FL_X | FL_Z, FL_X | FL_N | FL_V | FL_C, is_mem, is_mem)
        }
        WasmOp::Cmpm { .. } => (0, FL_NZVC, true, false),
        WasmOp::ShiftReg {
            kind, count_is_reg, ..
        } => {
            let reads = if matches!(kind, ShiftKind::Roxl | ShiftKind::Roxr) {
                FL_X
            } else {
                0
            };
            // Register count may be 0 (leaving X unchanged), and ROL/ROR never modify X.
            let writes = if !count_is_reg && !matches!(kind, ShiftKind::Rol | ShiftKind::Ror) {
                FL_ALL
            } else {
                FL_NZVC
            };
            (reads, writes, false, false)
        }
        WasmOp::ShiftMem { kind, .. } => {
            let reads = if matches!(kind, ShiftKind::Roxl | ShiftKind::Roxr) {
                FL_X
            } else {
                0
            };
            let writes = if matches!(kind, ShiftKind::Rol | ShiftKind::Ror) {
                FL_NZVC
            } else {
                FL_ALL
            };
            (reads, writes, true, true)
        }
        WasmOp::BitOp { kind, dst, .. } => {
            let m = dst.is_memory();
            (0, FL_Z, m, m && kind != BitKind::Btst)
        }
        WasmOp::Scc { cond, dst } => {
            let m = dst.is_memory();
            (cond_read_flags(cond), 0, m, m)
        }
        WasmOp::Pea { .. } | WasmOp::Link { .. } => (0, 0, true, true),
        WasmOp::Unlk { .. } => (0, 0, true, false),
        WasmOp::Movem { to_reg, .. } => (0, 0, true, !to_reg),
    }
}

/// Compute the bitmask of CCR flags that may be observed after each instruction
/// in `insns`. Every block entry/exit and every potential bail point conservatively
/// keeps all flags live so architectural CCR parity holds on every exit path.
fn compute_block_live_flags(insns: &[WasmInsn]) -> Vec<u8> {
    let mut live_after = vec![FL_ALL; insns.len()];
    let mut live = FL_ALL;
    for i in (0..insns.len()).rev() {
        let (reads, writes, bail_before, writes_mem) = op_flag_effects(insns[i].op);
        let after = if writes_mem { FL_ALL } else { live };
        live_after[i] = after;
        live = if bail_before {
            FL_ALL
        } else {
            (after & !writes) | reads
        };
    }
    live_after
}

/// Compute a non-wrapping bounding box `(min_start, span)` covering all code
/// bytes in `region`, if no block wraps `address_mask` and `span + 3 <= address_mask`.
fn compute_code_bbox(region: &WasmRegion) -> Option<(u32, u32)> {
    let mask_u64 = u64::from(region.address_mask);
    let mut min_start = u32::MAX;
    let mut max_end = 0u64;
    let mut any = false;
    for b in &region.blocks {
        if b.code_bytes.is_empty() {
            continue;
        }
        let s = b.start_pc & region.address_mask;
        let e = u64::from(s) + b.code_bytes.len() as u64;
        if e > mask_u64 + 1 {
            return None;
        }
        min_start = min_start.min(s);
        max_end = max_end.max(e);
        any = true;
    }
    if !any {
        return None;
    }
    let span = max_end - u64::from(min_start);
    if span + 3 > mask_u64 {
        return None;
    }
    Some((min_start, span as u32))
}

#[derive(Clone, Copy)]
struct BailCtx {
    pc: u32,
    prior_insns: u32,
    prev_insn: Option<(u32, u16)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UnaryRmw {
    Not,
    Neg,
    Negx,
}

fn mem_arg(offset: u64, align: u32) -> MemArg {
    MemArg {
        offset,
        align,
        target: wasm_encoder::MemArgTarget::Memory(0),
        ordering: None,
    }
}

/// Maps referenced 68k `dar[0..16]` registers to dedicated WebAssembly `i32` locals.
struct RegMap {
    /// Local index for each `dar[0..16]`, or `None` if untouched by the region.
    local: [Option<u32>; 16],
    /// Whether the register is written anywhere in the region (needs flush on exit).
    written: [bool; 16],
    /// Total allocated register locals.
    count: u32,
}

impl RegMap {
    fn from_region(region: &WasmRegion) -> Self {
        let mut read = [false; 16];
        let mut written = [false; 16];

        let mark_ea =
            |ea: WasmEa, is_dst: bool, read: &mut [bool; 16], written: &mut [bool; 16]| match ea {
                WasmEa::DataReg(r) => {
                    if is_dst {
                        written[r as usize] = true;
                        read[r as usize] = true;
                    } else {
                        read[r as usize] = true;
                    }
                }
                WasmEa::AddrReg(r) => {
                    let i = 8 + r as usize;
                    if is_dst {
                        written[i] = true;
                        read[i] = true;
                    } else {
                        read[i] = true;
                    }
                }
                WasmEa::AddrInd(r) | WasmEa::Disp16 { reg: r, .. } => {
                    read[8 + r as usize] = true;
                }
                WasmEa::PostInc(r) | WasmEa::PreDec(r) => {
                    read[8 + r as usize] = true;
                    written[8 + r as usize] = true;
                }
                WasmEa::Index8 { reg, idx_dar, .. } => {
                    read[8 + reg as usize] = true;
                    read[idx_dar as usize] = true;
                }
                WasmEa::PcIndex8 { idx_dar, .. } => {
                    read[idx_dar as usize] = true;
                }
                WasmEa::AbsWord(_)
                | WasmEa::AbsLong(_)
                | WasmEa::PcDisp16 { .. }
                | WasmEa::Immediate(_) => {}
            };

        for b in &region.blocks {
            for insn in &b.insns {
                match insn.op {
                    WasmOp::Nop => {}
                    WasmOp::Moveq { dst, .. } => {
                        written[dst as usize] = true;
                    }
                    WasmOp::Move { src, dst, .. } => {
                        mark_ea(src, false, &mut read, &mut written);
                        mark_ea(dst, true, &mut read, &mut written);
                    }
                    WasmOp::Movea { src, dst, .. } | WasmOp::Lea { src, dst } => {
                        mark_ea(src, false, &mut read, &mut written);
                        written[8 + dst as usize] = true;
                    }
                    WasmOp::AddqSubq { dst, .. }
                    | WasmOp::AluImm { dst, .. }
                    | WasmOp::Unary { dst, .. } => {
                        mark_ea(dst, true, &mut read, &mut written);
                    }
                    WasmOp::AluToReg { src, dst, .. }
                    | WasmOp::MulWord { src, dst, .. }
                    | WasmOp::DivWord { src, dst, .. } => {
                        mark_ea(src, false, &mut read, &mut written);
                        read[dst as usize] = true;
                        written[dst as usize] = true;
                    }
                    WasmOp::MulLong {
                        wide, src, dl, dh, ..
                    } => {
                        mark_ea(src, false, &mut read, &mut written);
                        read[dl as usize] = true;
                        written[dl as usize] = true;
                        if wide {
                            read[dh as usize] = true;
                            written[dh as usize] = true;
                        }
                    }
                    WasmOp::AddxSubx {
                        is_mem,
                        src_reg,
                        dst_reg,
                        ..
                    } => {
                        if is_mem {
                            read[8 + src_reg as usize] = true;
                            written[8 + src_reg as usize] = true;
                            read[8 + dst_reg as usize] = true;
                            written[8 + dst_reg as usize] = true;
                        } else {
                            read[src_reg as usize] = true;
                            read[dst_reg as usize] = true;
                            written[dst_reg as usize] = true;
                        }
                    }
                    WasmOp::Cmpm { src_an, dst_an, .. } => {
                        read[8 + src_an as usize] = true;
                        written[8 + src_an as usize] = true;
                        read[8 + dst_an as usize] = true;
                        written[8 + dst_an as usize] = true;
                    }
                    WasmOp::ShiftMem { dst, .. } | WasmOp::Scc { dst, .. } => {
                        mark_ea(dst, true, &mut read, &mut written);
                    }
                    WasmOp::Pea { src } => {
                        mark_ea(src, false, &mut read, &mut written);
                        read[15] = true;
                        written[15] = true;
                    }
                    WasmOp::Link { reg, .. } | WasmOp::Unlk { reg } => {
                        read[8 + reg as usize] = true;
                        written[8 + reg as usize] = true;
                        read[15] = true;
                        written[15] = true;
                    }
                    WasmOp::Movem {
                        to_reg, ea, mask, ..
                    } => {
                        mark_ea(ea, false, &mut read, &mut written);
                        let is_predec = matches!(ea, WasmEa::PreDec(_));
                        for i in 0..16usize {
                            if (mask & (1u16 << i)) != 0 {
                                let reg_idx = if is_predec { 15 - i } else { i };
                                read[reg_idx] = true;
                                if to_reg {
                                    written[reg_idx] = true;
                                }
                            }
                        }
                    }
                    WasmOp::AluToMem { src_reg, dst, .. } => {
                        read[src_reg as usize] = true;
                        mark_ea(dst, true, &mut read, &mut written);
                    }
                    WasmOp::AluAddr { src, dst, .. } => {
                        mark_ea(src, false, &mut read, &mut written);
                        read[8 + dst as usize] = true;
                        written[8 + dst as usize] = true;
                    }
                    WasmOp::Swap { reg } | WasmOp::Ext { reg, .. } | WasmOp::Extb { reg } => {
                        read[reg as usize] = true;
                        written[reg as usize] = true;
                    }
                    WasmOp::Exg { rx, ry } => {
                        read[rx as usize] = true;
                        written[rx as usize] = true;
                        read[ry as usize] = true;
                        written[ry as usize] = true;
                    }
                    WasmOp::ShiftReg {
                        count_is_reg,
                        count_or_reg,
                        dst,
                        ..
                    } => {
                        if count_is_reg {
                            read[count_or_reg as usize] = true;
                        }
                        read[dst as usize] = true;
                        written[dst as usize] = true;
                    }
                    WasmOp::BitOp {
                        kind,
                        bit_is_reg,
                        bit_src,
                        dst,
                    } => {
                        if bit_is_reg {
                            read[bit_src as usize] = true;
                        }
                        mark_ea(dst, kind != BitKind::Btst, &mut read, &mut written);
                    }
                }
            }
            match b.term {
                WasmTerm::Dbcc { reg, .. } => {
                    read[reg as usize] = true;
                    written[reg as usize] = true;
                }
                WasmTerm::Call { .. } | WasmTerm::Rts { .. } => {
                    read[15] = true;
                    written[15] = true;
                }
                _ => {}
            }
        }

        let mut local = [None; 16];
        let mut count = 0u32;
        for i in 0..16 {
            if read[i] || written[i] {
                local[i] = Some(FIRST_REG_LOCAL + count);
                count += 1;
            }
        }
        Self {
            local,
            written,
            count,
        }
    }

    #[inline]
    fn d(&self, r: u8) -> u32 {
        self.local[r as usize].expect("referenced D register must be mapped")
    }

    #[inline]
    fn a(&self, r: u8) -> u32 {
        self.local[8 + r as usize].expect("referenced A register must be mapped")
    }

    #[inline]
    fn dar(&self, idx: u8) -> u32 {
        self.local[idx as usize].expect("referenced DAR register must be mapped")
    }
}

/// Compile a cyclic [`WasmRegion`] into a standalone WebAssembly binary module.
pub fn compile_region(region: &WasmRegion) -> Option<Vec<u8>> {
    if region.blocks.is_empty() || !region.has_cycle {
        return None;
    }

    let regs = RegMap::from_region(region);
    let mut module = Module::new();

    // Type section:
    // 0: (i32, i32) -> i64        (read_u8/u16/u32)
    // 1: (i32, i32, i32) -> i64   (write_u8/u16/u32)
    // 2: (i32) -> i32             (code_changed)
    // 3: (i32, i32) -> i32        (run)
    let mut types = TypeSection::new();
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I64]);
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I64]);
    types.ty().function([ValType::I32], [ValType::I32]);
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    module.section(&types);

    // Import section: shared linear memory + host bus helpers.
    let mut imports = ImportSection::new();
    imports.import(
        "env",
        "memory",
        MemoryType {
            minimum: 1,
            maximum: None,
            memory64: false,
            shared: false,
            page_size_log2: None,
        },
    );
    imports.import("env", "read_u8", EntityType::Function(0));
    imports.import("env", "read_u16", EntityType::Function(0));
    imports.import("env", "read_u32", EntityType::Function(0));
    imports.import("env", "write_u8", EntityType::Function(1));
    imports.import("env", "write_u16", EntityType::Function(1));
    imports.import("env", "write_u32", EntityType::Function(1));
    imports.import("env", "code_changed", EntityType::Function(2));
    module.section(&imports);

    // Function section: one exported function `run`.
    let mut funcs = FunctionSection::new();
    funcs.function(3);
    module.section(&funcs);

    // Export section.
    let mut exports = ExportSection::new();
    exports.export("run", ExportKind::Func, FN_RUN);
    module.section(&exports);

    // Code section.
    let mut f = Function::new([
        (FIXED_I32_COUNT, ValType::I32),
        (FIXED_I64_COUNT, ValType::I64),
        (regs.count, ValType::I32),
    ]);

    let mut return_pcs: Vec<(u32, usize)> = Vec::new();
    for b in &region.blocks {
        if let WasmTerm::Call { return_pc, .. } = b.term
            && let Some(idx) = region.block_index(return_pc)
            && !return_pcs.iter().any(|&(pc, _)| pc == return_pc)
        {
            return_pcs.push((return_pc, idx));
        }
    }

    let mut emitter = Emitter {
        f: &mut f,
        regs: &regs,
        region,
        pre_020: is_pre_68020(region.cpu_type),
        address_mask: region.address_mask,
        code_bbox: compute_code_bbox(region),
        return_pcs,
        depth: 0,
    };
    emitter.emit_function();

    let mut codes = CodeSection::new();
    codes.function(&f);
    module.section(&codes);

    Some(module.finish())
}

struct Emitter<'a> {
    f: &'a mut Function,
    regs: &'a RegMap,
    region: &'a WasmRegion,
    pre_020: bool,
    address_mask: u32,
    code_bbox: Option<(u32, u32)>,
    return_pcs: Vec<(u32, usize)>,
    /// Current structured-control nesting depth relative to the outer `$exit`
    /// block (`depth == 0` means `br 0` targets `$exit`).
    depth: u32,
}

impl<'a> Emitter<'a> {
    fn emit_function(&mut self) {
        // --- Prologue: load architectural state & exec context into locals ---
        for i in 0..16 {
            if let Some(loc) = self.regs.local[i] {
                self.f.instruction(&W::LocalGet(L_STATE));
                self.f.instruction(&W::I32Load(mem_arg(
                    WasmCpuState::OFF_DAR + (i as u64) * 4,
                    2,
                )));
                self.f.instruction(&W::LocalSet(loc));
            }
        }
        self.load_state_u32(WasmCpuState::OFF_PC, L_PC);
        self.load_state_u32(WasmCpuState::OFF_PPC, L_PPC);
        self.load_state_u32(WasmCpuState::OFF_IR, L_IR);
        self.load_state_u32(WasmCpuState::OFF_X_FLAG, L_X);
        self.load_state_u32(WasmCpuState::OFF_N_FLAG, L_N);
        self.load_state_u32(WasmCpuState::OFF_NOT_Z_FLAG, L_NOT_Z);
        self.load_state_u32(WasmCpuState::OFF_V_FLAG, L_V);
        self.load_state_u32(WasmCpuState::OFF_C_FLAG, L_C);

        self.load_ctx_u32(WasmExecCtx::OFF_BUDGET, L_BUDGET);
        self.load_ctx_u32(WasmExecCtx::OFF_RAM_PTR, L_RAM_PTR);
        self.load_ctx_u32(WasmExecCtx::OFF_RAM_BASE, L_RAM_BASE);
        self.load_ctx_u32(WasmExecCtx::OFF_RAM_LEN, L_RAM_LEN);
        self.load_ctx_u32(WasmExecCtx::OFF_STORE_FILTER_PTR, L_FILTER_PTR);
        self.load_ctx_u32(WasmExecCtx::OFF_RAM_READONLY, L_T0);
        self.load_ctx_u32(WasmExecCtx::OFF_STOP_PC, L_STOP_PC);

        // Precompute exclusive upper bounds for Word (bytes=2) and Long (bytes=4)
        // direct-window offsets so every memory bounds check is a single `L_T1 <u lim`.
        // L_RAM_LIM_W = (L_RAM_LEN >= 2) ? (L_RAM_LEN - 1) : 0
        self.f.instruction(&W::LocalGet(L_RAM_LEN));
        self.f.instruction(&W::I32Const(1));
        self.f.instruction(&W::I32Sub);
        self.f.instruction(&W::I32Const(0));
        self.f.instruction(&W::LocalGet(L_RAM_LEN));
        self.f.instruction(&W::I32Const(2));
        self.f.instruction(&W::I32GeU);
        self.f.instruction(&W::Select);
        self.f.instruction(&W::LocalSet(L_RAM_LIM_W));

        // L_RAM_LIM_L = (L_RAM_LEN >= 4) ? (L_RAM_LEN - 3) : 0
        self.f.instruction(&W::LocalGet(L_RAM_LEN));
        self.f.instruction(&W::I32Const(3));
        self.f.instruction(&W::I32Sub);
        self.f.instruction(&W::I32Const(0));
        self.f.instruction(&W::LocalGet(L_RAM_LEN));
        self.f.instruction(&W::I32Const(4));
        self.f.instruction(&W::I32GeU);
        self.f.instruction(&W::Select);
        self.f.instruction(&W::LocalSet(L_RAM_LIM_L));

        // Writable limits stay 0 (Wasm zero-init) when `ram_readonly != 0`.
        self.f.instruction(&W::LocalGet(L_T0));
        self.f.instruction(&W::I32Eqz);
        self.f.instruction(&W::If(BlockType::Empty));
        self.f.instruction(&W::LocalGet(L_RAM_LEN));
        self.f.instruction(&W::LocalSet(L_WRAM_LEN));
        self.f.instruction(&W::LocalGet(L_RAM_LIM_W));
        self.f.instruction(&W::LocalSet(L_WRAM_LIM_W));
        self.f.instruction(&W::LocalGet(L_RAM_LIM_L));
        self.f.instruction(&W::LocalSet(L_WRAM_LIM_L));
        self.f.instruction(&W::End);

        // epoch_nz = ctx.epoch != 0
        self.f.instruction(&W::LocalGet(L_CTX));
        self.f
            .instruction(&W::I64Load(mem_arg(WasmExecCtx::OFF_EPOCH, 3)));
        self.f.instruction(&W::I64Const(0));
        self.f.instruction(&W::I64Ne);
        self.f.instruction(&W::LocalSet(L_EPOCH_NZ));

        // Clear ctx.stopped = WASM_STOPPED_NONE (L_RETIRED and L_CUR_BLOCK start at 0).
        self.store_ctx_const(WasmExecCtx::OFF_STOPPED, WASM_STOPPED_NONE);

        // --- Outer $exit block ---
        self.f.instruction(&W::Block(BlockType::Empty));
        self.depth = 0; // br 0 -> $exit

        // --- Dispatch loop ($dispatch is at depth 1 from inside the loop) ---
        self.f.instruction(&W::Loop(BlockType::Empty));
        self.depth = 1; // br 0 -> $dispatch, br 1 -> $exit

        // Watchpoint check: all block PCs are even while the disabled sentinel is
        // `u32::MAX` (odd), so a single equality check suffices.
        self.f.instruction(&W::LocalGet(L_PC));
        self.f.instruction(&W::LocalGet(L_STOP_PC));
        self.f.instruction(&W::I32Eq);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.store_ctx_const(WasmExecCtx::OFF_STOPPED, WASM_STOPPED_WATCH_PC);
        self.br_exit();
        self.f.instruction(&W::End);
        self.depth -= 1;

        let n = self.region.blocks.len();
        if n == 1 {
            self.emit_block(0);
        } else {
            // Standard Wasm nested-block br_table dispatcher over blocks 0..n.
            for _ in 0..n {
                self.f.instruction(&W::Block(BlockType::Empty));
                self.depth += 1;
            }
            self.f.instruction(&W::LocalGet(L_CUR_BLOCK));
            let targets: Vec<u32> = (0..n as u32).collect();
            self.f.instruction(&W::BrTable(targets.into(), 0));
            for b_idx in 0..n {
                self.f.instruction(&W::End);
                self.depth -= 1;
                self.emit_block(b_idx);
            }
        }

        // End $dispatch loop (unreachable fallback if a block didn't branch)
        self.f.instruction(&W::Br(self.depth)); // br $exit
        self.f.instruction(&W::End); // end $dispatch
        self.depth = 0;
        self.f.instruction(&W::End); // end $exit

        // --- Epilogue: flush modified architectural state back to WasmCpuState ---
        for i in 0..16 {
            if self.regs.written[i]
                && let Some(loc) = self.regs.local[i]
            {
                self.f.instruction(&W::LocalGet(L_STATE));
                self.f.instruction(&W::LocalGet(loc));
                self.f.instruction(&W::I32Store(mem_arg(
                    WasmCpuState::OFF_DAR + (i as u64) * 4,
                    2,
                )));
            }
        }
        self.store_state_u32(WasmCpuState::OFF_PC, L_PC);
        self.store_state_u32(WasmCpuState::OFF_PPC, L_PPC);
        self.store_state_u32(WasmCpuState::OFF_IR, L_IR);
        self.store_state_u32(WasmCpuState::OFF_X_FLAG, L_X);
        self.store_state_u32(WasmCpuState::OFF_N_FLAG, L_N);
        self.store_state_u32(WasmCpuState::OFF_NOT_Z_FLAG, L_NOT_Z);
        self.store_state_u32(WasmCpuState::OFF_V_FLAG, L_V);
        self.store_state_u32(WasmCpuState::OFF_C_FLAG, L_C);

        self.f.instruction(&W::LocalGet(L_RETIRED));
        self.f.instruction(&W::End);
    }

    #[inline]
    fn br_exit(&mut self) {
        self.f.instruction(&W::Br(self.depth));
    }

    #[inline]
    fn br_dispatch(&mut self) {
        self.f.instruction(&W::Br(self.depth - 1));
    }

    fn load_state_u32(&mut self, off: u64, dst: u32) {
        self.f.instruction(&W::LocalGet(L_STATE));
        self.f.instruction(&W::I32Load(mem_arg(off, 2)));
        self.f.instruction(&W::LocalSet(dst));
    }

    fn store_state_u32(&mut self, off: u64, src: u32) {
        self.f.instruction(&W::LocalGet(L_STATE));
        self.f.instruction(&W::LocalGet(src));
        self.f.instruction(&W::I32Store(mem_arg(off, 2)));
    }

    fn load_ctx_u32(&mut self, off: u64, dst: u32) {
        self.f.instruction(&W::LocalGet(L_CTX));
        self.f.instruction(&W::I32Load(mem_arg(off, 2)));
        self.f.instruction(&W::LocalSet(dst));
    }

    fn store_ctx_const(&mut self, off: u64, val: u32) {
        self.f.instruction(&W::LocalGet(L_CTX));
        self.f.instruction(&W::I32Const(val as i32));
        self.f.instruction(&W::I32Store(mem_arg(off, 2)));
    }

    fn emit_bail(&mut self, bail: BailCtx) {
        if bail.prior_insns > 0 {
            if let Some((prev_pc, prev_op)) = bail.prev_insn {
                self.f.instruction(&W::I32Const(prev_pc as i32));
                self.f.instruction(&W::LocalSet(L_PPC));
                self.f.instruction(&W::I32Const(prev_op as i32));
                self.f.instruction(&W::LocalSet(L_IR));
            }
            self.f.instruction(&W::LocalGet(L_RETIRED));
            self.f.instruction(&W::I32Const(bail.prior_insns as i32));
            self.f.instruction(&W::I32Add);
            self.f.instruction(&W::LocalSet(L_RETIRED));
        }
        self.f.instruction(&W::I32Const(bail.pc as i32));
        self.f.instruction(&W::LocalSet(L_PC));
        self.store_ctx_const(WasmExecCtx::OFF_STOPPED, WASM_STOPPED_BAIL);
        self.br_exit();
    }

    fn emit_block(&mut self, b_idx: usize) {
        let block: WasmBlock = self.region.blocks[b_idx].clone();
        let needed = block.retired_insns();
        let live_flags = compute_block_live_flags(&block.insns);

        // Whole-block budget check: if fewer than `needed` instructions remain,
        // exit cleanly at `block.start_pc` so the host finishes any tail.
        // Uses `budget - retired < needed` to avoid u32 overflow on large budgets.
        self.f.instruction(&W::LocalGet(L_BUDGET));
        self.f.instruction(&W::LocalGet(L_RETIRED));
        self.f.instruction(&W::I32Sub);
        self.f.instruction(&W::I32Const(needed as i32));
        self.f.instruction(&W::I32LtU);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.f.instruction(&W::I32Const(block.start_pc as i32));
        self.f.instruction(&W::LocalSet(L_PC));
        self.br_exit();
        self.f.instruction(&W::End);
        self.depth -= 1;

        for (idx, &insn) in block.insns.iter().enumerate() {
            let bail = BailCtx {
                pc: insn.pc,
                prior_insns: idx as u32,
                prev_insn: if idx > 0 {
                    let prev = block.insns[idx - 1];
                    Some((prev.pc, prev.opcode))
                } else {
                    None
                },
            };
            self.emit_insn(insn, bail, (idx + 1) as u32, live_flags[idx]);
        }

        self.emit_term(block.term, &block);
    }

    fn emit_insn(&mut self, insn: WasmInsn, bail: BailCtx, committed_in_block: u32, live: u8) {
        let mut did_mem_write = false;

        match insn.op {
            WasmOp::Nop => {}

            WasmOp::Moveq { dst, imm } => {
                let val = imm as i32 as u32;
                self.f.instruction(&W::I32Const(val as i32));
                self.f.instruction(&W::LocalSet(self.regs.d(dst)));
                if (live & FL_NZVC) != 0 {
                    self.emit_set_logic_flags_masked(self.regs.d(dst), Size::Long, live);
                }
            }

            WasmOp::Move { size, src, dst } => {
                // 68k MOVE evaluates and reads `src` completely before `dst`.
                if src.is_memory() && dst.is_memory() {
                    // Mem-to-mem MOVE may trigger `begin_memory_copy`/`end_memory_copy`
                    // whenever direct FastMem/clean-TrackedMem copy does not apply.
                    // Pre-check window/filter/alignment on `src` and read directly from
                    // linear memory BEFORE touching the bus so a bail on `src` or `dst`
                    // never double-reads MMIO/observed memory or skips copy callbacks.
                    did_mem_write = self.emit_move_mem_to_mem(size, src, dst, bail);
                } else {
                    let src_mod = self.emit_read_ea_staged(src, size, bail, L_SRC);
                    // Save old An in L_T3 in case dst bails before write.
                    let src_an = src_mod.map(|(an, _)| an);
                    if let Some((an, new_an_loc)) = src_mod {
                        self.f.instruction(&W::LocalGet(self.regs.a(an)));
                        self.f.instruction(&W::LocalSet(L_T3));
                        self.f.instruction(&W::LocalGet(new_an_loc));
                        self.f.instruction(&W::LocalSet(self.regs.a(an)));
                    }
                    did_mem_write =
                        self.emit_write_ea_with_restore(dst, size, bail, L_SRC, src_an, false);
                }
                // Set N/Z from L_SRC (already masked to size), V=0, C=0, X unchanged.
                if (live & FL_NZVC) != 0 {
                    self.emit_set_logic_flags_masked(L_SRC, size, live);
                }
            }

            WasmOp::Movea { size, src, dst } => {
                let src_mod = self.emit_read_ea_staged(src, size, bail, L_SRC);
                if let Some((an, new_an_loc)) = src_mod {
                    self.f.instruction(&W::LocalGet(new_an_loc));
                    self.f.instruction(&W::LocalSet(self.regs.a(an)));
                }
                self.f.instruction(&W::LocalGet(L_SRC));
                if size == Size::Word {
                    self.f.instruction(&W::I32Extend16S);
                }
                self.f.instruction(&W::LocalSet(self.regs.a(dst)));
            }

            WasmOp::Lea { src, dst } => {
                self.emit_compute_ea_addr(src, Size::Long);
                self.f.instruction(&W::LocalSet(self.regs.a(dst)));
            }

            WasmOp::AddqSubq {
                is_sub,
                size,
                imm,
                dst,
            } => {
                if let WasmEa::AddrReg(an) = dst {
                    // ADDQ/SUBQ to An always operates on all 32 bits with NO CCR update.
                    self.f.instruction(&W::LocalGet(self.regs.a(an)));
                    self.f.instruction(&W::I32Const(imm as i32));
                    if is_sub {
                        self.f.instruction(&W::I32Sub);
                    } else {
                        self.f.instruction(&W::I32Add);
                    }
                    self.f.instruction(&W::LocalSet(self.regs.a(an)));
                } else {
                    let kind = if is_sub { AluKind::Sub } else { AluKind::Add };
                    self.f.instruction(&W::I32Const(imm as i32));
                    self.f.instruction(&W::LocalSet(L_SRC));
                    did_mem_write = self.emit_rmw_alu(kind, size, L_SRC, dst, bail, live);
                }
            }

            WasmOp::AluToReg {
                kind,
                size,
                src,
                dst,
            } => {
                let src_mod = self.emit_read_ea_staged(src, size, bail, L_SRC);
                if let Some((an, new_an_loc)) = src_mod {
                    self.f.instruction(&W::LocalGet(new_an_loc));
                    self.f.instruction(&W::LocalSet(self.regs.a(an)));
                }
                self.f.instruction(&W::LocalGet(self.regs.d(dst)));
                self.emit_mask_size(size);
                self.f.instruction(&W::LocalSet(L_DST));
                self.emit_alu_compute_and_flags(kind, size, L_DST, L_SRC, L_RES, live);
                if kind != AluKind::Cmp {
                    self.emit_write_data_reg_sized(dst, size, L_RES);
                }
            }

            WasmOp::AluToMem {
                kind,
                size,
                src_reg,
                dst,
            } => {
                self.f.instruction(&W::LocalGet(self.regs.d(src_reg)));
                self.emit_mask_size(size);
                self.f.instruction(&W::LocalSet(L_SRC));
                did_mem_write = self.emit_rmw_alu(kind, size, L_SRC, dst, bail, live);
            }

            WasmOp::AluAddr {
                kind,
                size,
                src,
                dst,
            } => {
                let src_mod = self.emit_read_ea_staged(src, size, bail, L_SRC);
                if let Some((an, new_an_loc)) = src_mod {
                    self.f.instruction(&W::LocalGet(new_an_loc));
                    self.f.instruction(&W::LocalSet(self.regs.a(an)));
                }
                if size == Size::Word {
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32Extend16S);
                    self.f.instruction(&W::LocalSet(L_SRC));
                }
                match kind {
                    AddrAluKind::Adda => {
                        self.f.instruction(&W::LocalGet(self.regs.a(dst)));
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32Add);
                        self.f.instruction(&W::LocalSet(self.regs.a(dst)));
                    }
                    AddrAluKind::Suba => {
                        self.f.instruction(&W::LocalGet(self.regs.a(dst)));
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32Sub);
                        self.f.instruction(&W::LocalSet(self.regs.a(dst)));
                    }
                    AddrAluKind::Cmpa => {
                        if (live & FL_NZVC) != 0 {
                            self.f.instruction(&W::LocalGet(self.regs.a(dst)));
                            self.f.instruction(&W::LocalSet(L_DST));
                            self.emit_alu_compute_and_flags(
                                AluKind::Cmp,
                                Size::Long,
                                L_DST,
                                L_SRC,
                                L_RES,
                                live,
                            );
                        }
                    }
                }
            }

            WasmOp::AluImm {
                kind,
                size,
                imm,
                dst,
            } => {
                self.f.instruction(&W::I32Const(imm as i32));
                self.f.instruction(&W::LocalSet(L_SRC));
                did_mem_write = self.emit_rmw_alu(kind, size, L_SRC, dst, bail, live);
            }

            WasmOp::Unary { kind, size, dst } => match kind {
                UnaryKind::Clr => {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_RES));
                    did_mem_write =
                        self.emit_write_ea_with_restore(dst, size, bail, L_RES, None, false);
                    if (live & FL_N) != 0 {
                        self.f.instruction(&W::I32Const(0));
                        self.f.instruction(&W::LocalSet(L_N));
                    }
                    if (live & FL_Z) != 0 {
                        self.f.instruction(&W::I32Const(0));
                        self.f.instruction(&W::LocalSet(L_NOT_Z));
                    }
                    if (live & FL_V) != 0 {
                        self.f.instruction(&W::I32Const(0));
                        self.f.instruction(&W::LocalSet(L_V));
                    }
                    if (live & FL_C) != 0 {
                        self.f.instruction(&W::I32Const(0));
                        self.f.instruction(&W::LocalSet(L_C));
                    }
                }
                UnaryKind::Tst => {
                    let dst_mod = self.emit_read_ea_staged(dst, size, bail, L_DST);
                    if let Some((an, new_an_loc)) = dst_mod {
                        self.f.instruction(&W::LocalGet(new_an_loc));
                        self.f.instruction(&W::LocalSet(self.regs.a(an)));
                    }
                    if (live & FL_NZVC) != 0 {
                        self.emit_set_logic_flags_masked(L_DST, size, live);
                    }
                }
                UnaryKind::Not => {
                    did_mem_write = self.emit_rmw_unary(UnaryRmw::Not, size, dst, bail, live);
                }
                UnaryKind::Neg => {
                    did_mem_write = self.emit_rmw_unary(UnaryRmw::Neg, size, dst, bail, live);
                }
                UnaryKind::Negx => {
                    did_mem_write = self.emit_rmw_unary(UnaryRmw::Negx, size, dst, bail, live);
                }
            },

            WasmOp::Swap { reg } => {
                let rloc = self.regs.d(reg);
                self.f.instruction(&W::LocalGet(rloc));
                self.f.instruction(&W::I32Const(16));
                self.f.instruction(&W::I32Rotr);
                self.f.instruction(&W::LocalSet(rloc));
                if (live & FL_NZVC) != 0 {
                    self.emit_set_logic_flags_masked(rloc, Size::Long, live);
                }
            }

            WasmOp::Ext { reg, to_long } => {
                let rloc = self.regs.d(reg);
                if to_long {
                    self.f.instruction(&W::LocalGet(rloc));
                    self.f.instruction(&W::I32Extend16S);
                    self.f.instruction(&W::LocalSet(rloc));
                    if (live & FL_NZVC) != 0 {
                        self.emit_set_logic_flags_masked(rloc, Size::Long, live);
                    }
                } else {
                    self.f.instruction(&W::LocalGet(rloc));
                    self.f.instruction(&W::I32Extend8S);
                    self.f.instruction(&W::I32Const(0xFFFF));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::LocalSet(L_RES));
                    self.emit_write_data_reg_sized(reg, Size::Word, L_RES);
                    if (live & FL_NZVC) != 0 {
                        self.emit_set_logic_flags_masked(L_RES, Size::Word, live);
                    }
                }
            }

            WasmOp::Extb { reg } => {
                let rloc = self.regs.d(reg);
                self.f.instruction(&W::LocalGet(rloc));
                self.f.instruction(&W::I32Extend8S);
                self.f.instruction(&W::LocalSet(rloc));
                if (live & FL_NZVC) != 0 {
                    self.emit_set_logic_flags_masked(rloc, Size::Long, live);
                }
            }

            WasmOp::Exg { rx, ry } => {
                let lx = self.regs.dar(rx);
                let ly = self.regs.dar(ry);
                self.f.instruction(&W::LocalGet(lx));
                self.f.instruction(&W::LocalSet(L_T0));
                self.f.instruction(&W::LocalGet(ly));
                self.f.instruction(&W::LocalSet(lx));
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::LocalSet(ly));
            }

            WasmOp::MulWord { signed, src, dst } => {
                let src_mod = self.emit_read_ea_staged(src, Size::Word, bail, L_SRC);
                if let Some((an, new_an_loc)) = src_mod {
                    self.f.instruction(&W::LocalGet(new_an_loc));
                    self.f.instruction(&W::LocalSet(self.regs.a(an)));
                }
                let dloc = self.regs.d(dst);
                if signed {
                    self.f.instruction(&W::LocalGet(dloc));
                    self.f.instruction(&W::I32Extend16S);
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32Extend16S);
                    self.f.instruction(&W::I32Mul);
                } else {
                    self.f.instruction(&W::LocalGet(dloc));
                    self.f.instruction(&W::I32Const(0xFFFF));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32Mul);
                }
                self.f.instruction(&W::LocalSet(dloc));
                if (live & FL_NZVC) != 0 {
                    self.emit_set_logic_flags_masked(dloc, Size::Long, live);
                }
            }

            WasmOp::DivWord { signed, src, dst } => {
                self.emit_div_word(signed, src, dst, bail, live);
            }

            WasmOp::MulLong {
                signed,
                wide,
                src,
                dl,
                dh,
            } => {
                self.emit_mul_long(signed, wide, src, dl, dh, bail, live);
            }

            WasmOp::AddxSubx {
                is_sub,
                size,
                is_mem,
                src_reg,
                dst_reg,
            } => {
                did_mem_write =
                    self.emit_addx_subx(is_sub, size, is_mem, src_reg, dst_reg, bail, live);
            }

            WasmOp::Cmpm {
                size,
                src_an,
                dst_an,
            } => {
                let src_mod = self.emit_read_ea_staged(WasmEa::PostInc(src_an), size, bail, L_SRC);
                // Save old `src_an` in `L_T3` before committing so a bail on `dst_an` restores it.
                if let Some((an, new_an_loc)) = src_mod {
                    self.f.instruction(&W::LocalGet(self.regs.a(an)));
                    self.f.instruction(&W::LocalSet(L_T3));
                    self.f.instruction(&W::LocalGet(new_an_loc));
                    self.f.instruction(&W::LocalSet(self.regs.a(an)));
                }
                let dst_staged = self.emit_stage_ea(WasmEa::PostInc(dst_an), size);
                self.emit_mem_read(L_EA, size, bail, L_DST, Some(src_an));
                if let Some((an, new_an_loc)) = dst_staged {
                    self.f.instruction(&W::LocalGet(new_an_loc));
                    self.f.instruction(&W::LocalSet(self.regs.a(an)));
                }
                self.emit_alu_compute_and_flags(AluKind::Cmp, size, L_DST, L_SRC, L_RES, live);
            }

            WasmOp::ShiftReg {
                kind,
                size,
                count_is_reg,
                count_or_reg,
                dst,
            } => {
                self.emit_shift_reg(kind, size, count_is_reg, count_or_reg, dst, live);
            }

            WasmOp::ShiftMem { kind, dst } => {
                did_mem_write = self.emit_shift_mem(kind, dst, bail, live);
            }

            WasmOp::BitOp {
                kind,
                bit_is_reg,
                bit_src,
                dst,
            } => {
                did_mem_write = self.emit_bit_op(kind, bit_is_reg, bit_src, dst, bail, live);
            }

            WasmOp::Scc { cond, dst } => {
                self.emit_eval_cond(cond);
                self.f.instruction(&W::LocalSet(L_T0));
                self.f.instruction(&W::I32Const(0xFF));
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::Select);
                self.f.instruction(&W::LocalSet(L_RES));
                did_mem_write =
                    self.emit_write_ea_with_restore(dst, Size::Byte, bail, L_RES, None, false);
            }

            WasmOp::Pea { src } => {
                self.emit_compute_ea_addr(src, Size::Long);
                self.f.instruction(&W::LocalSet(L_SRC));
                let staged = self.emit_stage_ea(WasmEa::PreDec(7), Size::Long);
                self.emit_mem_write(L_EA, Size::Long, L_SRC, bail, None, false);
                if let Some((an, new_an_loc)) = staged {
                    self.f.instruction(&W::LocalGet(new_an_loc));
                    self.f.instruction(&W::LocalSet(self.regs.a(an)));
                }
                did_mem_write = true;
            }

            WasmOp::Link { reg, disp } => {
                let fp = self.regs.a(reg);
                let sp = self.regs.a(7);
                self.f.instruction(&W::LocalGet(fp));
                self.f.instruction(&W::LocalSet(L_SRC));
                let _ = self.emit_stage_ea(WasmEa::PreDec(7), Size::Long);
                self.emit_mem_write(L_EA, Size::Long, L_SRC, bail, None, false);
                // Commit: An = new_sp (L_TMP_AN), A7 = new_sp + disp
                self.f.instruction(&W::LocalGet(L_TMP_AN));
                self.f.instruction(&W::LocalSet(fp));
                self.f.instruction(&W::LocalGet(L_TMP_AN));
                if disp != 0 {
                    self.f.instruction(&W::I32Const(disp));
                    self.f.instruction(&W::I32Add);
                }
                self.f.instruction(&W::LocalSet(sp));
                did_mem_write = true;
            }

            WasmOp::Unlk { reg } => {
                let fp = self.regs.a(reg);
                let sp = self.regs.a(7);
                self.f.instruction(&W::LocalGet(fp));
                self.f.instruction(&W::LocalSet(L_EA));
                self.emit_mem_read(L_EA, Size::Long, bail, L_SRC, None);
                self.f.instruction(&W::LocalGet(L_EA));
                self.f.instruction(&W::I32Const(4));
                self.f.instruction(&W::I32Add);
                self.f.instruction(&W::LocalSet(sp));
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::LocalSet(fp));
            }

            WasmOp::Movem {
                to_reg,
                size,
                ea,
                mask,
            } => {
                did_mem_write = self.emit_movem(to_reg, size, ea, mask, bail);
            }
        }

        // After any memory store, check if a tracked code page was modified
        // (only calls `code_changed` when `ctx.epoch != 0` and a store hit a
        // host helper or ran without a store filter).
        if did_mem_write {
            self.emit_post_write_smc_check(insn, committed_in_block);
        }
    }

    fn emit_post_write_smc_check(&mut self, insn: WasmInsn, committed_in_block: u32) {
        self.emit_post_write_smc_check_at(
            insn.pc,
            insn.opcode,
            insn.pc.wrapping_add(insn.len),
            committed_in_block,
        );
    }

    fn emit_post_write_smc_check_at(
        &mut self,
        ppc: u32,
        opcode: u16,
        next_pc: u32,
        committed_in_block: u32,
    ) {
        // With no epoch the store already computed the overlap locally.
        self.f.instruction(&W::LocalGet(L_CHECK_STORE));
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.f.instruction(&W::LocalGet(L_EPOCH_NZ));
        self.f.instruction(&W::If(BlockType::Result(ValType::I32)));
        self.f.instruction(&W::LocalGet(L_CTX));
        self.f.instruction(&W::Call(FN_CODE_CHANGED));
        self.f.instruction(&W::Else);
        self.f.instruction(&W::I32Const(1));
        self.f.instruction(&W::End);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.f.instruction(&W::I32Const(ppc as i32));
        self.f.instruction(&W::LocalSet(L_PPC));
        self.f.instruction(&W::I32Const(opcode as i32));
        self.f.instruction(&W::LocalSet(L_IR));
        self.f.instruction(&W::I32Const(next_pc as i32));
        self.f.instruction(&W::LocalSet(L_PC));
        self.f.instruction(&W::LocalGet(L_RETIRED));
        self.f.instruction(&W::I32Const(committed_in_block as i32));
        self.f.instruction(&W::I32Add);
        self.f.instruction(&W::LocalSet(L_RETIRED));
        self.store_ctx_const(WasmExecCtx::OFF_STOPPED, WASM_STOPPED_BAIL);
        self.br_exit();
        self.f.instruction(&W::End);
        self.depth -= 1;
        self.f.instruction(&W::End);
        self.depth -= 1;
    }

    /// Emit `target_pc` transition (either internal loop dispatch or region exit).
    fn emit_jump_to(&mut self, target_pc: u32) {
        self.f.instruction(&W::I32Const(target_pc as i32));
        self.f.instruction(&W::LocalSet(L_PC));
        if let Some(next_idx) = self.region.block_index(target_pc) {
            if self.region.blocks.len() > 1 {
                self.f.instruction(&W::I32Const(next_idx as i32));
                self.f.instruction(&W::LocalSet(L_CUR_BLOCK));
            }
            self.br_dispatch();
        } else {
            self.br_exit();
        }
    }

    fn emit_term(&mut self, term: WasmTerm, block: &WasmBlock) {
        let total = block.retired_insns();
        match term {
            WasmTerm::Fallthrough { next_pc } => {
                if let Some(last) = block.insns.last() {
                    self.f.instruction(&W::I32Const(last.pc as i32));
                    self.f.instruction(&W::LocalSet(L_PPC));
                    self.f.instruction(&W::I32Const(last.opcode as i32));
                    self.f.instruction(&W::LocalSet(L_IR));
                    self.f.instruction(&W::LocalGet(L_RETIRED));
                    self.f.instruction(&W::I32Const(total as i32));
                    self.f.instruction(&W::I32Add);
                    self.f.instruction(&W::LocalSet(L_RETIRED));
                }
                self.emit_jump_to(next_pc);
            }
            WasmTerm::Branch {
                pc,
                opcode,
                target_pc,
            } => {
                self.f.instruction(&W::I32Const(pc as i32));
                self.f.instruction(&W::LocalSet(L_PPC));
                self.f.instruction(&W::I32Const(opcode as i32));
                self.f.instruction(&W::LocalSet(L_IR));
                self.f.instruction(&W::LocalGet(L_RETIRED));
                self.f.instruction(&W::I32Const(total as i32));
                self.f.instruction(&W::I32Add);
                self.f.instruction(&W::LocalSet(L_RETIRED));
                self.emit_jump_to(target_pc);
            }
            WasmTerm::CondBranch {
                pc,
                opcode,
                cond,
                target_pc,
                fallthrough_pc,
            } => {
                self.f.instruction(&W::I32Const(pc as i32));
                self.f.instruction(&W::LocalSet(L_PPC));
                self.f.instruction(&W::I32Const(opcode as i32));
                self.f.instruction(&W::LocalSet(L_IR));
                self.f.instruction(&W::LocalGet(L_RETIRED));
                self.f.instruction(&W::I32Const(total as i32));
                self.f.instruction(&W::I32Add);
                self.f.instruction(&W::LocalSet(L_RETIRED));

                self.emit_eval_cond(cond);
                self.f.instruction(&W::If(BlockType::Empty));
                self.depth += 1;
                self.emit_jump_to(target_pc);
                self.f.instruction(&W::Else);
                self.emit_jump_to(fallthrough_pc);
                self.f.instruction(&W::End);
                self.depth -= 1;
            }
            WasmTerm::Dbcc {
                pc,
                opcode,
                cond,
                reg,
                target_pc,
                fallthrough_pc,
            } => {
                self.f.instruction(&W::I32Const(pc as i32));
                self.f.instruction(&W::LocalSet(L_PPC));
                self.f.instruction(&W::I32Const(opcode as i32));
                self.f.instruction(&W::LocalSet(L_IR));
                self.f.instruction(&W::LocalGet(L_RETIRED));
                self.f.instruction(&W::I32Const(total as i32));
                self.f.instruction(&W::I32Add);
                self.f.instruction(&W::LocalSet(L_RETIRED));

                let dloc = self.regs.d(reg);
                if cond == 1 {
                    // DBRA / DBF: condition is always false -> always decrement low 16 bits.
                    self.emit_dbcc_decrement_and_branch(dloc, target_pc, fallthrough_pc);
                } else if cond == 0 {
                    // DBT: condition is always true -> fallthrough without decrementing.
                    self.emit_jump_to(fallthrough_pc);
                } else {
                    self.emit_eval_cond(cond);
                    self.f.instruction(&W::If(BlockType::Empty));
                    self.depth += 1;
                    self.emit_jump_to(fallthrough_pc);
                    self.f.instruction(&W::Else);
                    self.emit_dbcc_decrement_and_branch(dloc, target_pc, fallthrough_pc);
                    self.f.instruction(&W::End);
                    self.depth -= 1;
                }
            }
            WasmTerm::Call {
                pc,
                opcode,
                target_pc,
                return_pc,
            } => {
                let term_bail = BailCtx {
                    pc,
                    prior_insns: block.insns.len() as u32,
                    prev_insn: block.insns.last().map(|i| (i.pc, i.opcode)),
                };
                self.f.instruction(&W::I32Const(return_pc as i32));
                self.f.instruction(&W::LocalSet(L_SRC));
                let staged = self.emit_stage_ea(WasmEa::PreDec(7), Size::Long);
                self.emit_mem_write(L_EA, Size::Long, L_SRC, term_bail, None, false);
                if let Some((an, new_an_loc)) = staged {
                    self.f.instruction(&W::LocalGet(new_an_loc));
                    self.f.instruction(&W::LocalSet(self.regs.a(an)));
                }
                self.emit_post_write_smc_check_at(pc, opcode, target_pc, total);
                self.f.instruction(&W::I32Const(pc as i32));
                self.f.instruction(&W::LocalSet(L_PPC));
                self.f.instruction(&W::I32Const(opcode as i32));
                self.f.instruction(&W::LocalSet(L_IR));
                self.f.instruction(&W::LocalGet(L_RETIRED));
                self.f.instruction(&W::I32Const(total as i32));
                self.f.instruction(&W::I32Add);
                self.f.instruction(&W::LocalSet(L_RETIRED));
                self.emit_jump_to(target_pc);
            }
            WasmTerm::Rts { pc, opcode } => {
                let term_bail = BailCtx {
                    pc,
                    prior_insns: block.insns.len() as u32,
                    prev_insn: block.insns.last().map(|i| (i.pc, i.opcode)),
                };
                let sp = self.regs.a(7);
                self.f.instruction(&W::LocalGet(sp));
                self.f.instruction(&W::LocalSet(L_EA));
                self.emit_mem_read(L_EA, Size::Long, term_bail, L_SRC, None);
                if self.pre_020 {
                    // 68000/68010 RTS faults on an odd return address during prefetch.
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32Const(1));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::If(BlockType::Empty));
                    self.depth += 1;
                    self.emit_bail(term_bail);
                    self.f.instruction(&W::End);
                    self.depth -= 1;
                }
                self.f.instruction(&W::LocalGet(L_EA));
                self.f.instruction(&W::I32Const(4));
                self.f.instruction(&W::I32Add);
                self.f.instruction(&W::LocalSet(sp));
                self.f.instruction(&W::I32Const(pc as i32));
                self.f.instruction(&W::LocalSet(L_PPC));
                self.f.instruction(&W::I32Const(opcode as i32));
                self.f.instruction(&W::LocalSet(L_IR));
                self.f.instruction(&W::LocalGet(L_RETIRED));
                self.f.instruction(&W::I32Const(total as i32));
                self.f.instruction(&W::I32Add);
                self.f.instruction(&W::LocalSet(L_RETIRED));
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::LocalSet(L_PC));

                let return_pcs = self.return_pcs.clone();
                for (ret_pc, b_idx) in return_pcs {
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32Const(ret_pc as i32));
                    self.f.instruction(&W::I32Eq);
                    self.f.instruction(&W::If(BlockType::Empty));
                    self.depth += 1;
                    if self.region.blocks.len() > 1 {
                        self.f.instruction(&W::I32Const(b_idx as i32));
                        self.f.instruction(&W::LocalSet(L_CUR_BLOCK));
                    }
                    self.br_dispatch();
                    self.f.instruction(&W::End);
                    self.depth -= 1;
                }
                self.br_exit();
            }
        }
    }

    fn emit_dbcc_decrement_and_branch(&mut self, dloc: u32, target_pc: u32, fallthrough_pc: u32) {
        // new_lo = ((dloc - 1) & 0xFFFF)
        self.f.instruction(&W::LocalGet(dloc));
        self.f.instruction(&W::I32Const(1));
        self.f.instruction(&W::I32Sub);
        self.f.instruction(&W::I32Const(0xFFFF));
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::LocalTee(L_T0));
        // dloc = (dloc & 0xFFFF0000) | new_lo
        self.f.instruction(&W::LocalGet(dloc));
        self.f.instruction(&W::I32Const(-65536)); // 0xFFFF_0000
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::I32Or);
        self.f.instruction(&W::LocalSet(dloc));

        // Branch to target_pc if new_lo != 0xFFFF
        self.f.instruction(&W::LocalGet(L_T0));
        self.f.instruction(&W::I32Const(0xFFFF));
        self.f.instruction(&W::I32Ne);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.emit_jump_to(target_pc);
        self.f.instruction(&W::Else);
        self.emit_jump_to(fallthrough_pc);
        self.f.instruction(&W::End);
        self.depth -= 1;
    }

    /// Push `1` (true) or `0` (false) on the Wasm stack for 68k condition `cond`.
    fn emit_eval_cond(&mut self, cond: u8) {
        match cond {
            0 => {
                self.f.instruction(&W::I32Const(1));
            }
            1 => {
                self.f.instruction(&W::I32Const(0));
            }
            // HI: !C && !Z
            2 => {
                self.f.instruction(&W::LocalGet(L_C));
                self.f.instruction(&W::I32Eqz);
                self.f.instruction(&W::LocalGet(L_NOT_Z));
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::I32Ne);
                self.f.instruction(&W::I32And);
            }
            // LS: C || Z
            3 => {
                self.f.instruction(&W::LocalGet(L_C));
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::I32Ne);
                self.f.instruction(&W::LocalGet(L_NOT_Z));
                self.f.instruction(&W::I32Eqz);
                self.f.instruction(&W::I32Or);
            }
            // CC: !C
            4 => {
                self.f.instruction(&W::LocalGet(L_C));
                self.f.instruction(&W::I32Eqz);
            }
            // CS: C
            5 => {
                self.f.instruction(&W::LocalGet(L_C));
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::I32Ne);
            }
            // NE: not_z != 0
            6 => {
                self.f.instruction(&W::LocalGet(L_NOT_Z));
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::I32Ne);
            }
            // EQ: not_z == 0
            7 => {
                self.f.instruction(&W::LocalGet(L_NOT_Z));
                self.f.instruction(&W::I32Eqz);
            }
            // VC: !V
            8 => {
                self.f.instruction(&W::LocalGet(L_V));
                self.f.instruction(&W::I32Eqz);
            }
            // VS: V
            9 => {
                self.f.instruction(&W::LocalGet(L_V));
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::I32Ne);
            }
            // PL: !N
            10 => {
                self.f.instruction(&W::LocalGet(L_N));
                self.f.instruction(&W::I32Eqz);
            }
            // MI: N
            11 => {
                self.f.instruction(&W::LocalGet(L_N));
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::I32Ne);
            }
            // GE: N == V (both normalized to 0 or 0x80)
            12 => {
                self.f.instruction(&W::LocalGet(L_N));
                self.f.instruction(&W::LocalGet(L_V));
                self.f.instruction(&W::I32Eq);
            }
            // LT: N != V
            13 => {
                self.f.instruction(&W::LocalGet(L_N));
                self.f.instruction(&W::LocalGet(L_V));
                self.f.instruction(&W::I32Ne);
            }
            // GT: (N == V) && (not_z != 0)
            14 => {
                self.f.instruction(&W::LocalGet(L_N));
                self.f.instruction(&W::LocalGet(L_V));
                self.f.instruction(&W::I32Eq);
                self.f.instruction(&W::LocalGet(L_NOT_Z));
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::I32Ne);
                self.f.instruction(&W::I32And);
            }
            // LE: (N != V) || (not_z == 0)
            15 => {
                self.f.instruction(&W::LocalGet(L_N));
                self.f.instruction(&W::LocalGet(L_V));
                self.f.instruction(&W::I32Ne);
                self.f.instruction(&W::LocalGet(L_NOT_Z));
                self.f.instruction(&W::I32Eqz);
                self.f.instruction(&W::I32Or);
            }
            _ => unreachable!("68k cond is 4 bits"),
        }
    }

    /// Byte step for `(An)+` / `-(An)`: `A7` with `Size::Byte` steps by 2.
    fn ea_step(reg: u8, size: Size) -> i32 {
        match size {
            Size::Byte => {
                if reg == 7 {
                    2
                } else {
                    1
                }
            }
            Size::Word => 2,
            Size::Long => 4,
        }
    }

    /// Compute the effective address of a non-incrementing memory EA and push it on the stack.
    fn emit_compute_ea_addr(&mut self, ea: WasmEa, _size: Size) {
        match ea {
            WasmEa::AddrInd(r) => {
                self.f.instruction(&W::LocalGet(self.regs.a(r)));
            }
            WasmEa::Disp16 { reg, disp } => {
                self.f.instruction(&W::LocalGet(self.regs.a(reg)));
                if disp != 0 {
                    self.f.instruction(&W::I32Const(disp as i32));
                    self.f.instruction(&W::I32Add);
                }
            }
            WasmEa::Index8 {
                reg,
                idx_dar,
                idx_long,
                scale,
                disp,
            } => {
                self.f.instruction(&W::LocalGet(self.regs.a(reg)));
                self.f.instruction(&W::LocalGet(self.regs.dar(idx_dar)));
                if !idx_long {
                    self.f.instruction(&W::I32Extend16S);
                }
                if scale != 0 {
                    self.f.instruction(&W::I32Const(scale as i32));
                    self.f.instruction(&W::I32Shl);
                }
                self.f.instruction(&W::I32Add);
                if disp != 0 {
                    self.f.instruction(&W::I32Const(disp as i32));
                    self.f.instruction(&W::I32Add);
                }
            }
            WasmEa::AbsWord(w) => {
                self.f.instruction(&W::I32Const(w as i32));
            }
            WasmEa::AbsLong(l) => {
                self.f.instruction(&W::I32Const(l as i32));
            }
            WasmEa::PcDisp16 { addr } => {
                self.f.instruction(&W::I32Const(addr as i32));
            }
            WasmEa::PcIndex8 {
                base_pc,
                idx_dar,
                idx_long,
                scale,
                disp,
            } => {
                self.f
                    .instruction(&W::I32Const(base_pc.wrapping_add(disp as i32 as u32) as i32));
                self.f.instruction(&W::LocalGet(self.regs.dar(idx_dar)));
                if !idx_long {
                    self.f.instruction(&W::I32Extend16S);
                }
                if scale != 0 {
                    self.f.instruction(&W::I32Const(scale as i32));
                    self.f.instruction(&W::I32Shl);
                }
                self.f.instruction(&W::I32Add);
            }
            _ => unreachable!("non-address EA passed to emit_compute_ea_addr"),
        }
    }

    /// Stage a memory EA into `L_EA` without modifying `An` yet; returns
    /// `Some((an_reg, L_TMP_AN))` if `(An)+` or `-(An)` must update `An` on commit.
    fn emit_stage_ea(&mut self, ea: WasmEa, size: Size) -> Option<(u8, u32)> {
        match ea {
            WasmEa::PostInc(r) => {
                let aloc = self.regs.a(r);
                self.f.instruction(&W::LocalGet(aloc));
                self.f.instruction(&W::LocalTee(L_EA));
                self.f.instruction(&W::I32Const(Self::ea_step(r, size)));
                self.f.instruction(&W::I32Add);
                self.f.instruction(&W::LocalSet(L_TMP_AN));
                Some((r, L_TMP_AN))
            }
            WasmEa::PreDec(r) => {
                let aloc = self.regs.a(r);
                self.f.instruction(&W::LocalGet(aloc));
                self.f.instruction(&W::I32Const(Self::ea_step(r, size)));
                self.f.instruction(&W::I32Sub);
                self.f.instruction(&W::LocalTee(L_EA));
                self.f.instruction(&W::LocalSet(L_TMP_AN));
                Some((r, L_TMP_AN))
            }
            _ => {
                self.emit_compute_ea_addr(ea, size);
                self.f.instruction(&W::LocalSet(L_EA));
                None
            }
        }
    }

    /// Read an operand from `ea` into `out_local`, returning an optional staged
    /// `(An, new_an_local)` update that the caller commits once any bail is past.
    fn emit_read_ea_staged(
        &mut self,
        ea: WasmEa,
        size: Size,
        bail: BailCtx,
        out_local: u32,
    ) -> Option<(u8, u32)> {
        match ea {
            WasmEa::DataReg(r) => {
                self.f.instruction(&W::LocalGet(self.regs.d(r)));
                self.emit_mask_size(size);
                self.f.instruction(&W::LocalSet(out_local));
                None
            }
            WasmEa::AddrReg(r) => {
                self.f.instruction(&W::LocalGet(self.regs.a(r)));
                self.emit_mask_size(size);
                self.f.instruction(&W::LocalSet(out_local));
                None
            }
            WasmEa::Immediate(imm) => {
                self.f.instruction(&W::I32Const((imm & size.mask()) as i32));
                self.f.instruction(&W::LocalSet(out_local));
                None
            }
            _ => {
                let staged = self.emit_stage_ea(ea, size);
                self.emit_mem_read(L_EA, size, bail, out_local, None);
                staged
            }
        }
    }

    #[inline]
    fn ram_read_lim_local(size: Size) -> u32 {
        match size {
            Size::Byte => L_RAM_LEN,
            Size::Word => L_RAM_LIM_W,
            Size::Long => L_RAM_LIM_L,
        }
    }

    #[inline]
    fn ram_write_lim_local(size: Size) -> u32 {
        match size {
            Size::Byte => L_WRAM_LEN,
            Size::Word => L_WRAM_LIM_W,
            Size::Long => L_WRAM_LIM_L,
        }
    }

    /// Emit a memory-to-memory `MOVE.<size> <src>, <dst>` without ever invoking
    /// a bus helper before knowing both `src` and `dst` can complete directly
    /// in side-effect-free linear memory (clean `FastMem` or `TrackedMem` with
    /// zero store-filter bytes over global byte 0 and all touched `src`/`dst`
    /// pages). Any non-direct case bails cleanly at `bail.pc` with zero bus reads or
    /// writes so the Rust interpreter executes the exact single-read +
    /// `begin_memory_copy` / `write_*` / `end_memory_copy` sequence.
    fn emit_move_mem_to_mem(
        &mut self,
        size: Size,
        src: WasmEa,
        dst: WasmEa,
        bail: BailCtx,
    ) -> bool {
        let bytes = size.bytes();
        let wram_lim = Self::ram_write_lim_local(size);
        // Fast bail if direct writable RAM is disabled (helpers-only / readonly / too small).
        self.f.instruction(&W::LocalGet(wram_lim));
        self.f.instruction(&W::I32Eqz);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.emit_bail(bail);
        self.f.instruction(&W::End);
        self.depth -= 1;

        // Stage `src` into `L_EA` without modifying `src` `An` yet.
        let src_mod = self.emit_stage_ea(src, size);

        // Masked source address in `L_T0`.
        self.f.instruction(&W::LocalGet(L_EA));
        if self.address_mask != u32::MAX {
            self.f.instruction(&W::I32Const(self.address_mask as i32));
            self.f.instruction(&W::I32And);
        }
        self.f.instruction(&W::LocalSet(L_T0));

        // 68000 odd-address alignment check on `src` before any state mutation.
        if self.pre_020 && size != Size::Byte {
            self.f.instruction(&W::LocalGet(L_T0));
            self.f.instruction(&W::I32Const(1));
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::If(BlockType::Empty));
            self.depth += 1;
            self.emit_bail(bail);
            self.f.instruction(&W::End);
            self.depth -= 1;
        }

        // Check `src` lies inside `[ram_base, ram_base + ram_len - bytes]`.
        self.f.instruction(&W::LocalGet(L_T0));
        self.f.instruction(&W::LocalGet(L_RAM_BASE));
        self.f.instruction(&W::I32Sub);
        self.f.instruction(&W::LocalTee(L_T1));
        self.f.instruction(&W::LocalGet(wram_lim));
        self.f.instruction(&W::I32GeU);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.emit_bail(bail);
        self.f.instruction(&W::End);
        self.depth -= 1;

        // If `store_filter_ptr != 0`, check global byte 0 and `src` page(s)
        // BEFORE reading so filtered source copies bail with zero bus accesses.
        self.f.instruction(&W::LocalGet(L_FILTER_PTR));
        self.f.instruction(&W::I32Const(0));
        self.f.instruction(&W::I32Ne);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.f.instruction(&W::LocalGet(L_FILTER_PTR));
        self.f.instruction(&W::I32Load8U(mem_arg(0, 0)));
        self.f.instruction(&W::LocalGet(L_FILTER_PTR));
        self.f.instruction(&W::LocalGet(L_T0));
        self.f.instruction(&W::I32Const(WASM_PAGE_SHIFT as i32));
        self.f.instruction(&W::I32ShrU);
        self.f.instruction(&W::I32Add);
        self.f.instruction(&W::I32Load8U(mem_arg(1, 0)));
        self.f.instruction(&W::I32Or);
        if bytes > 1 {
            self.f.instruction(&W::LocalGet(L_FILTER_PTR));
            self.f.instruction(&W::LocalGet(L_T0));
            self.f.instruction(&W::I32Const((bytes - 1) as i32));
            self.f.instruction(&W::I32Add);
            self.f.instruction(&W::I32Const(WASM_PAGE_SHIFT as i32));
            self.f.instruction(&W::I32ShrU);
            self.f.instruction(&W::I32Add);
            self.f.instruction(&W::I32Load8U(mem_arg(1, 0)));
            self.f.instruction(&W::I32Or);
        }
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.emit_bail(bail);
        self.f.instruction(&W::End);
        self.depth -= 1;
        self.f.instruction(&W::End);
        self.depth -= 1;

        // Side-effect-free direct linear-memory load from `ram_ptr + L_T1`.
        self.f.instruction(&W::LocalGet(L_RAM_PTR));
        self.f.instruction(&W::LocalGet(L_T1));
        self.f.instruction(&W::I32Add);
        match size {
            Size::Byte => {
                self.f.instruction(&W::I32Load8U(mem_arg(0, 0)));
            }
            Size::Word => {
                self.f.instruction(&W::I32Load16U(mem_arg(0, 0)));
                self.emit_bswap16();
            }
            Size::Long => {
                self.f.instruction(&W::I32Load(mem_arg(0, 0)));
                self.emit_bswap32();
            }
        }
        self.f.instruction(&W::LocalSet(L_SRC));

        // Commit staged `src` An update (saving old value in `L_T3` for restore on `dst` bail).
        let src_an = src_mod.map(|(an, _)| an);
        if let Some((an, new_an_loc)) = src_mod {
            self.f.instruction(&W::LocalGet(self.regs.a(an)));
            self.f.instruction(&W::LocalSet(L_T3));
            self.f.instruction(&W::LocalGet(new_an_loc));
            self.f.instruction(&W::LocalSet(self.regs.a(an)));
        }

        // Write to `dst`; if `dst` cannot take the direct linear-memory fast path
        // (out-of-window, filtered, or 68000 misaligned), restore `src_an` and bail!
        self.emit_write_ea_with_restore(dst, size, bail, L_SRC, src_an, true)
    }

    /// Write `val_local` into `dst`. If `restore_an` is `Some(an)`, restores
    /// `A[an] = L_T3` before bailing on alignment/write fault. If `bail_on_slow`
    /// is `true` (mem-to-mem `MOVE`), any non-direct store bails cleanly at `bail.pc`
    /// rather than calling `write_*` so `begin_memory_copy` / `end_memory_copy`
    /// stay exact. Returns `true` if `dst` is a memory EA.
    fn emit_write_ea_with_restore(
        &mut self,
        dst: WasmEa,
        size: Size,
        bail: BailCtx,
        val_local: u32,
        restore_an: Option<u8>,
        bail_on_slow: bool,
    ) -> bool {
        match dst {
            WasmEa::DataReg(r) => {
                self.emit_write_data_reg_sized(r, size, val_local);
                false
            }
            WasmEa::AddrReg(r) => {
                self.f.instruction(&W::LocalGet(val_local));
                if size == Size::Word {
                    self.f.instruction(&W::I32Extend16S);
                }
                self.f.instruction(&W::LocalSet(self.regs.a(r)));
                false
            }
            _ => {
                let staged = self.emit_stage_ea(dst, size);
                self.emit_mem_write(L_EA, size, val_local, bail, restore_an, bail_on_slow);
                if let Some((an, new_an_loc)) = staged {
                    self.f.instruction(&W::LocalGet(new_an_loc));
                    self.f.instruction(&W::LocalSet(self.regs.a(an)));
                }
                true
            }
        }
    }

    /// Emit read-modify-write binary ALU (`dst = dst op src_local`) or `CMP` on `dst`.
    /// `src_local` must already be masked to `size`. Returns `true` if a memory store was performed.
    fn emit_rmw_alu(
        &mut self,
        kind: AluKind,
        size: Size,
        src_local: u32,
        dst: WasmEa,
        bail: BailCtx,
        live: u8,
    ) -> bool {
        match dst {
            WasmEa::DataReg(r) => {
                self.f.instruction(&W::LocalGet(self.regs.d(r)));
                self.emit_mask_size(size);
                self.f.instruction(&W::LocalSet(L_DST));
                self.emit_alu_compute_and_flags(kind, size, L_DST, src_local, L_RES, live);
                if kind != AluKind::Cmp {
                    self.emit_write_data_reg_sized(r, size, L_RES);
                }
                false
            }
            _ => {
                let staged = self.emit_stage_ea(dst, size);
                self.emit_mem_read(L_EA, size, bail, L_DST, None);
                if kind == AluKind::Cmp {
                    if let Some((an, new_an_loc)) = staged {
                        self.f.instruction(&W::LocalGet(new_an_loc));
                        self.f.instruction(&W::LocalSet(self.regs.a(an)));
                    }
                    self.emit_alu_compute_and_flags(kind, size, L_DST, src_local, L_RES, live);
                    false
                } else {
                    // Compute value, write to L_EA, then set flags and commit An.
                    self.emit_alu_compute_value_only(kind, size, L_DST, src_local, L_RES);
                    self.emit_mem_write(L_EA, size, L_RES, bail, None, false);
                    self.emit_alu_set_flags_from_operands(
                        kind, size, L_DST, src_local, L_RES, live,
                    );
                    if let Some((an, new_an_loc)) = staged {
                        self.f.instruction(&W::LocalGet(new_an_loc));
                        self.f.instruction(&W::LocalSet(self.regs.a(an)));
                    }
                    true
                }
            }
        }
    }

    fn emit_rmw_unary(
        &mut self,
        kind: UnaryRmw,
        size: Size,
        dst: WasmEa,
        bail: BailCtx,
        live: u8,
    ) -> bool {
        match dst {
            WasmEa::DataReg(r) => {
                self.f.instruction(&W::LocalGet(self.regs.d(r)));
                self.emit_mask_size(size);
                self.f.instruction(&W::LocalSet(L_SRC));
                match kind {
                    UnaryRmw::Neg => {
                        self.f.instruction(&W::I32Const(0));
                        self.f.instruction(&W::LocalSet(L_DST));
                        self.emit_alu_compute_and_flags(
                            AluKind::Sub,
                            size,
                            L_DST,
                            L_SRC,
                            L_RES,
                            live,
                        );
                    }
                    UnaryRmw::Negx => {
                        self.f.instruction(&W::I32Const(0));
                        self.f.instruction(&W::LocalSet(L_DST));
                        self.emit_addx_subx_core(true, size, L_DST, L_SRC, L_RES, live);
                    }
                    UnaryRmw::Not => {
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32Const(-1));
                        self.f.instruction(&W::I32Xor);
                        self.emit_mask_size(size);
                        self.f.instruction(&W::LocalSet(L_RES));
                        if (live & FL_NZVC) != 0 {
                            self.emit_set_logic_flags_masked(L_RES, size, live);
                        }
                    }
                }
                self.emit_write_data_reg_sized(r, size, L_RES);
                false
            }
            _ => {
                let staged = self.emit_stage_ea(dst, size);
                self.emit_mem_read(L_EA, size, bail, L_SRC, None);
                match kind {
                    UnaryRmw::Neg => {
                        self.f.instruction(&W::I32Const(0));
                        self.f.instruction(&W::LocalSet(L_DST));
                        self.emit_alu_compute_value_only(AluKind::Sub, size, L_DST, L_SRC, L_RES);
                        self.emit_mem_write(L_EA, size, L_RES, bail, None, false);
                        self.emit_alu_set_flags_from_operands(
                            AluKind::Sub,
                            size,
                            L_DST,
                            L_SRC,
                            L_RES,
                            live,
                        );
                    }
                    UnaryRmw::Negx => {
                        self.f.instruction(&W::I32Const(0));
                        self.f.instruction(&W::LocalSet(L_DST));
                        self.emit_addx_subx_value_only(true, size, L_DST, L_SRC, L_RES);
                        self.emit_mem_write(L_EA, size, L_RES, bail, None, false);
                        self.emit_addx_subx_flags(true, size, L_DST, L_SRC, L_RES, live);
                    }
                    UnaryRmw::Not => {
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32Const(-1));
                        self.f.instruction(&W::I32Xor);
                        self.emit_mask_size(size);
                        self.f.instruction(&W::LocalSet(L_RES));
                        self.emit_mem_write(L_EA, size, L_RES, bail, None, false);
                        if (live & FL_NZVC) != 0 {
                            self.emit_set_logic_flags_masked(L_RES, size, live);
                        }
                    }
                }
                if let Some((an, new_an_loc)) = staged {
                    self.f.instruction(&W::LocalGet(new_an_loc));
                    self.f.instruction(&W::LocalSet(self.regs.a(an)));
                }
                true
            }
        }
    }

    /// Mask the top of stack to `size` (`Byte` -> `& 0xFF`, `Word` -> `& 0xFFFF`).
    fn emit_mask_size(&mut self, size: Size) {
        match size {
            Size::Byte => {
                self.f.instruction(&W::I32Const(0xFF));
                self.f.instruction(&W::I32And);
            }
            Size::Word => {
                self.f.instruction(&W::I32Const(0xFFFF));
                self.f.instruction(&W::I32And);
            }
            Size::Long => {}
        }
    }

    /// Write low `size` bits of `val_local` into `D[reg]`, preserving upper bits.
    fn emit_write_data_reg_sized(&mut self, reg: u8, size: Size, val_local: u32) {
        let dloc = self.regs.d(reg);
        match size {
            Size::Byte => {
                self.f.instruction(&W::LocalGet(dloc));
                self.f.instruction(&W::I32Const(-256)); // 0xFFFF_FF00
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::LocalGet(val_local));
                self.f.instruction(&W::I32Const(0xFF));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::I32Or);
                self.f.instruction(&W::LocalSet(dloc));
            }
            Size::Word => {
                self.f.instruction(&W::LocalGet(dloc));
                self.f.instruction(&W::I32Const(-65536)); // 0xFFFF_0000
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::LocalGet(val_local));
                self.f.instruction(&W::I32Const(0xFFFF));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::I32Or);
                self.f.instruction(&W::LocalSet(dloc));
            }
            Size::Long => {
                self.f.instruction(&W::LocalGet(val_local));
                self.f.instruction(&W::LocalSet(dloc));
            }
        }
    }

    /// Emit direct-or-helper guest memory read from `addr_local` into `out_local`.
    fn emit_mem_read(
        &mut self,
        addr_local: u32,
        size: Size,
        bail: BailCtx,
        out_local: u32,
        restore_an: Option<u8>,
    ) {
        let ram_lim = Self::ram_read_lim_local(size);
        // Masked guest address in L_T0
        self.f.instruction(&W::LocalGet(addr_local));
        if self.address_mask != u32::MAX {
            self.f.instruction(&W::I32Const(self.address_mask as i32));
            self.f.instruction(&W::I32And);
        }
        self.f.instruction(&W::LocalSet(L_T0));

        // 68000 odd-address alignment check for Word/Long -> bail before mutating state.
        if self.pre_020 && size != Size::Byte {
            self.f.instruction(&W::LocalGet(L_T0));
            self.f.instruction(&W::I32Const(1));
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::If(BlockType::Empty));
            self.depth += 1;
            if let Some(an) = restore_an {
                self.f.instruction(&W::LocalGet(L_T3));
                self.f.instruction(&W::LocalSet(self.regs.a(an)));
            }
            self.emit_bail(bail);
            self.f.instruction(&W::End);
            self.depth -= 1;
        }

        // Direct RAM fast path: L_T1 = L_T0 - ram_base; if L_T1 <u ram_lim
        self.f.instruction(&W::LocalGet(L_T0));
        self.f.instruction(&W::LocalGet(L_RAM_BASE));
        self.f.instruction(&W::I32Sub);
        self.f.instruction(&W::LocalTee(L_T1));
        self.f.instruction(&W::LocalGet(ram_lim));
        self.f.instruction(&W::I32LtU);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        // Direct linear-memory load at ram_ptr + L_T1 (big-endian swap)
        self.f.instruction(&W::LocalGet(L_RAM_PTR));
        self.f.instruction(&W::LocalGet(L_T1));
        self.f.instruction(&W::I32Add);
        match size {
            Size::Byte => {
                self.f.instruction(&W::I32Load8U(mem_arg(0, 0)));
            }
            Size::Word => {
                self.f.instruction(&W::I32Load16U(mem_arg(0, 0)));
                self.emit_bswap16();
            }
            Size::Long => {
                self.f.instruction(&W::I32Load(mem_arg(0, 0)));
                self.emit_bswap32();
            }
        }
        self.f.instruction(&W::LocalSet(out_local));
        self.f.instruction(&W::Else);
        // Slow path: call imported host read helper
        self.store_ctx_const(WasmExecCtx::OFF_CALLED_MEMORY, 1);
        self.f.instruction(&W::LocalGet(L_CTX));
        self.f.instruction(&W::LocalGet(L_T0));
        let helper = match size {
            Size::Byte => FN_READ_U8,
            Size::Word => FN_READ_U16,
            Size::Long => FN_READ_U32,
        };
        self.f.instruction(&W::Call(helper));
        self.f.instruction(&W::LocalTee(L_T64_R));
        self.f.instruction(&W::I64Const(WASM_FAULT_BIT as i64));
        self.f.instruction(&W::I64ShrU);
        self.f.instruction(&W::I32WrapI64);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        if let Some(an) = restore_an {
            self.f.instruction(&W::LocalGet(L_T3));
            self.f.instruction(&W::LocalSet(self.regs.a(an)));
        }
        self.emit_bail(bail);
        self.f.instruction(&W::End);
        self.depth -= 1;
        self.f.instruction(&W::LocalGet(L_T64_R));
        self.f.instruction(&W::I32WrapI64);
        self.emit_mask_size(size);
        self.f.instruction(&W::LocalSet(out_local));
        self.f.instruction(&W::End);
        self.depth -= 1;
    }

    /// Emit direct-or-helper guest memory write of `val_local` to `addr_local`.
    /// Checks 68000 alignment, direct-window bounds, `ram_readonly`, and
    /// `tracked_store_filter` (global byte 0 + every touched 4 KiB page byte).
    /// When `bail_on_slow` is `true` (mem-to-mem `MOVE`), any non-direct store
    /// bails cleanly at `bail.pc` (restoring `restore_an`) so the interpreter handles
    /// `begin_memory_copy` / `end_memory_copy` without bypassing callbacks.
    fn emit_mem_write(
        &mut self,
        addr_local: u32,
        size: Size,
        val_local: u32,
        bail: BailCtx,
        restore_an: Option<u8>,
        bail_on_slow: bool,
    ) {
        let bytes = size.bytes();
        let wram_lim = Self::ram_write_lim_local(size);
        self.f.instruction(&W::I32Const(0));
        self.f.instruction(&W::LocalSet(L_CHECK_STORE));

        // Masked guest address in L_T0
        self.f.instruction(&W::LocalGet(addr_local));
        if self.address_mask != u32::MAX {
            self.f.instruction(&W::I32Const(self.address_mask as i32));
            self.f.instruction(&W::I32And);
        }
        self.f.instruction(&W::LocalSet(L_T0));

        // 68000 odd-address alignment check for Word/Long -> bail before mutating state.
        if self.pre_020 && size != Size::Byte {
            self.f.instruction(&W::LocalGet(L_T0));
            self.f.instruction(&W::I32Const(1));
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::If(BlockType::Empty));
            self.depth += 1;
            if let Some(an) = restore_an {
                self.f.instruction(&W::LocalGet(L_T3));
                self.f.instruction(&W::LocalSet(self.regs.a(an)));
            }
            self.emit_bail(bail);
            self.f.instruction(&W::End);
            self.depth -= 1;
        }

        // L_T1 = L_T0 - ram_base; L_T2 = (L_T1 <u wram_lim)
        self.f.instruction(&W::LocalGet(L_T0));
        self.f.instruction(&W::LocalGet(L_RAM_BASE));
        self.f.instruction(&W::I32Sub);
        self.f.instruction(&W::LocalTee(L_T1));
        self.f.instruction(&W::LocalGet(wram_lim));
        self.f.instruction(&W::I32LtU);
        self.f.instruction(&W::LocalSet(L_T2));

        // If `can_direct_store && store_filter_ptr != 0`, check filter bytes:
        // byte 0 (global) | dst page byte(s) == 0
        self.f.instruction(&W::LocalGet(L_T2));
        self.f.instruction(&W::LocalGet(L_FILTER_PTR));
        self.f.instruction(&W::I32Const(0));
        self.f.instruction(&W::I32Ne);
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        // Global filter byte 0
        self.f.instruction(&W::LocalGet(L_FILTER_PTR));
        self.f.instruction(&W::I32Load8U(mem_arg(0, 0)));
        // First dst page byte: filter[1 + (L_T0 >> 12)]
        self.f.instruction(&W::LocalGet(L_FILTER_PTR));
        self.f.instruction(&W::LocalGet(L_T0));
        self.f.instruction(&W::I32Const(WASM_PAGE_SHIFT as i32));
        self.f.instruction(&W::I32ShrU);
        self.f.instruction(&W::I32Add);
        self.f.instruction(&W::I32Load8U(mem_arg(1, 0)));
        self.f.instruction(&W::I32Or);
        if bytes > 1 {
            // Last dst page byte: filter[1 + ((L_T0 + bytes - 1) >> 12)]
            self.f.instruction(&W::LocalGet(L_FILTER_PTR));
            self.f.instruction(&W::LocalGet(L_T0));
            self.f.instruction(&W::I32Const((bytes - 1) as i32));
            self.f.instruction(&W::I32Add);
            self.f.instruction(&W::I32Const(WASM_PAGE_SHIFT as i32));
            self.f.instruction(&W::I32ShrU);
            self.f.instruction(&W::I32Add);
            self.f.instruction(&W::I32Load8U(mem_arg(1, 0)));
            self.f.instruction(&W::I32Or);
        }
        self.f.instruction(&W::I32Eqz);
        self.f.instruction(&W::LocalSet(L_T2));
        self.f.instruction(&W::End);
        self.depth -= 1;

        self.f.instruction(&W::LocalGet(L_T2));
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        // Direct linear-memory store at ram_ptr + L_T1
        self.f.instruction(&W::LocalGet(L_RAM_PTR));
        self.f.instruction(&W::LocalGet(L_T1));
        self.f.instruction(&W::I32Add);
        self.f.instruction(&W::LocalGet(val_local));
        match size {
            Size::Byte => {
                self.f.instruction(&W::I32Store8(mem_arg(0, 0)));
            }
            Size::Word => {
                self.emit_bswap16();
                self.f.instruction(&W::I32Store16(mem_arg(0, 0)));
            }
            Size::Long => {
                self.emit_bswap32();
                self.f.instruction(&W::I32Store(mem_arg(0, 0)));
            }
        }
        // If no store filter is active while epoch tracking is enabled, flag
        // `L_CHECK_STORE` + `called_memory` so post-write SMC check runs.
        self.f.instruction(&W::LocalGet(L_FILTER_PTR));
        self.f.instruction(&W::I32Eqz);
        self.f.instruction(&W::LocalGet(L_EPOCH_NZ));
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.f.instruction(&W::I32Const(1));
        self.f.instruction(&W::LocalSet(L_CHECK_STORE));
        self.store_ctx_const(WasmExecCtx::OFF_CALLED_MEMORY, 1);
        self.f.instruction(&W::End);
        self.depth -= 1;

        self.f.instruction(&W::Else);
        if bail_on_slow {
            // Mem-to-mem MOVE that cannot complete directly in linear memory:
            // bail cleanly at `bail.pc` (restoring any staged `src` An) so the
            // interpreter executes the single bus read + copy notifications.
            if let Some(an) = restore_an {
                self.f.instruction(&W::LocalGet(L_T3));
                self.f.instruction(&W::LocalSet(self.regs.a(an)));
            }
            self.emit_bail(bail);
        } else {
            // Slow path: call imported host write helper
            self.f.instruction(&W::I32Const(1));
            self.f.instruction(&W::LocalSet(L_CHECK_STORE));
            self.store_ctx_const(WasmExecCtx::OFF_CALLED_MEMORY, 1);
            self.f.instruction(&W::LocalGet(L_CTX));
            self.f.instruction(&W::LocalGet(L_T0));
            self.f.instruction(&W::LocalGet(val_local));
            self.emit_mask_size(size);
            let helper = match size {
                Size::Byte => FN_WRITE_U8,
                Size::Word => FN_WRITE_U16,
                Size::Long => FN_WRITE_U32,
            };
            self.f.instruction(&W::Call(helper));
            self.f.instruction(&W::I64Const(WASM_FAULT_BIT as i64));
            self.f.instruction(&W::I64ShrU);
            self.f.instruction(&W::I32WrapI64);
            self.f.instruction(&W::If(BlockType::Empty));
            self.depth += 1;
            if let Some(an) = restore_an {
                self.f.instruction(&W::LocalGet(L_T3));
                self.f.instruction(&W::LocalSet(self.regs.a(an)));
            }
            self.emit_bail(bail);
            self.f.instruction(&W::End);
            self.depth -= 1;
        }
        self.f.instruction(&W::End);
        self.depth -= 1;

        // Without page tracking, a store overlaps a block iff its start is
        // in [block_start - (width - 1), block_end). Use the precomputed
        // region bounding box as a 3-op fast filter before scanning blocks.
        self.f.instruction(&W::LocalGet(L_EPOCH_NZ));
        self.f.instruction(&W::I32Eqz);
        self.f.instruction(&W::If(BlockType::Empty));
        self.emit_smc_overlap_span(bytes);
        self.f.instruction(&W::End);
    }

    /// Compute whether the store `[L_T0, L_T0 + span_bytes)` overlaps any block
    /// in `self.region.blocks`, writing `0`/`1` into `L_CHECK_STORE`.
    fn emit_smc_overlap_span(&mut self, span_bytes: u32) {
        let extra = span_bytes - 1;
        let bbox_usable = self
            .code_bbox
            .filter(|&(_, span)| u64::from(span) + u64::from(extra) <= u64::from(self.address_mask));
        if let Some((min_start, span)) = bbox_usable {
            let lo = min_start.wrapping_sub(extra) & self.address_mask;
            let bbox_span = span + extra;
            self.f.instruction(&W::LocalGet(L_T0));
            if lo != 0 {
                self.f.instruction(&W::I32Const(lo as i32));
                self.f.instruction(&W::I32Sub);
            }
            if self.address_mask != u32::MAX {
                self.f.instruction(&W::I32Const(self.address_mask as i32));
                self.f.instruction(&W::I32And);
            }
            self.f.instruction(&W::I32Const(bbox_span as i32));
            self.f.instruction(&W::I32LtU);
            if self.region.blocks.len() == 1 {
                self.f.instruction(&W::LocalSet(L_CHECK_STORE));
            } else {
                self.f.instruction(&W::If(BlockType::Empty));
                self.f.instruction(&W::I32Const(0));
                for block in &self.region.blocks {
                    let b_lo = block.start_pc.wrapping_sub(extra) & self.address_mask;
                    self.f.instruction(&W::LocalGet(L_T0));
                    if b_lo != 0 {
                        self.f.instruction(&W::I32Const(b_lo as i32));
                        self.f.instruction(&W::I32Sub);
                    }
                    if self.address_mask != u32::MAX {
                        self.f.instruction(&W::I32Const(self.address_mask as i32));
                        self.f.instruction(&W::I32And);
                    }
                    self.f.instruction(&W::I32Const(
                        (block.code_bytes.len() as u32 + extra) as i32,
                    ));
                    self.f.instruction(&W::I32LtU);
                    self.f.instruction(&W::I32Or);
                }
                self.f.instruction(&W::LocalSet(L_CHECK_STORE));
                self.f.instruction(&W::Else);
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_CHECK_STORE));
                self.f.instruction(&W::End);
            }
        } else {
            self.f.instruction(&W::I32Const(0));
            for block in &self.region.blocks {
                self.f.instruction(&W::LocalGet(L_T0));
                self.f
                    .instruction(&W::I32Const(block.start_pc.wrapping_sub(extra) as i32));
                self.f.instruction(&W::I32Sub);
                if self.address_mask != u32::MAX {
                    self.f.instruction(&W::I32Const(self.address_mask as i32));
                    self.f.instruction(&W::I32And);
                }
                self.f.instruction(&W::I32Const(
                    (block.code_bytes.len() as u32 + extra) as i32,
                ));
                self.f.instruction(&W::I32LtU);
                self.f.instruction(&W::I32Or);
            }
            self.f.instruction(&W::LocalSet(L_CHECK_STORE));
        }
    }

    /// Byte-swap the low 16 bits of the `i32` on top of stack (`L_T1` is free
    /// right after `ram_ptr + L_T1` is pushed).
    fn emit_bswap16(&mut self) {
        self.f.instruction(&W::LocalTee(L_T1));
        self.f.instruction(&W::I32Const(8));
        self.f.instruction(&W::I32ShrU);
        self.f.instruction(&W::I32Const(0xFF));
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::LocalGet(L_T1));
        self.f.instruction(&W::I32Const(0xFF));
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::I32Const(8));
        self.f.instruction(&W::I32Shl);
        self.f.instruction(&W::I32Or);
    }

    fn emit_bswap32(&mut self) {
        // (rotl(x, 8) & 0x00FF_00FF) | (rotr(x, 8) & 0xFF00_FF00)
        self.f.instruction(&W::LocalTee(L_T1));
        self.f.instruction(&W::I32Const(8));
        self.f.instruction(&W::I32Rotl);
        self.f.instruction(&W::I32Const(0x00FF_00FF));
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::LocalGet(L_T1));
        self.f.instruction(&W::I32Const(8));
        self.f.instruction(&W::I32Rotr);
        self.f.instruction(&W::I32Const(0xFF00_FF00u32 as i32));
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::I32Or);
    }

    /// Set `N` and `not_Z` from `val_local` (already masked to `size`), clear `V` and `C`,
    /// leave `X` untouched — omitting any flag not present in `live`.
    fn emit_set_logic_flags_masked(&mut self, val_local: u32, size: Size, live: u8) {
        self.emit_set_nz_masked(val_local, size, live);
        if (live & FL_V) != 0 {
            self.f.instruction(&W::I32Const(0));
            self.f.instruction(&W::LocalSet(L_V));
        }
        if (live & FL_C) != 0 {
            self.f.instruction(&W::I32Const(0));
            self.f.instruction(&W::LocalSet(L_C));
        }
    }

    /// Place bit `size.bits() - 1` of the `i32` on top of stack onto bit 7 (`0x80`).
    fn emit_extract_msb_to_bit7(&mut self, size: Size) {
        match size {
            Size::Byte => {}
            Size::Word => {
                self.f.instruction(&W::I32Const(8));
                self.f.instruction(&W::I32ShrU);
            }
            Size::Long => {
                self.f.instruction(&W::I32Const(24));
                self.f.instruction(&W::I32ShrU);
            }
        }
        self.f.instruction(&W::I32Const(0x80));
        self.f.instruction(&W::I32And);
    }

    /// Set `N` (`0` or `0x80`) and `not_Z` from `val_local` (already masked to `size`),
    /// omitting any flag not present in `live`.
    fn emit_set_nz_masked(&mut self, val_local: u32, size: Size, live: u8) {
        if (live & FL_Z) != 0 {
            self.f.instruction(&W::LocalGet(val_local));
            self.f.instruction(&W::LocalSet(L_NOT_Z));
        }
        if (live & FL_N) != 0 {
            self.f.instruction(&W::LocalGet(val_local));
            self.emit_extract_msb_to_bit7(size);
            self.f.instruction(&W::LocalSet(L_N));
        }
    }

    /// Compute `out_local = (dst_local op src_local) & mask`.
    /// Both `dst_local` and `src_local` must already be masked to `size`.
    fn emit_alu_compute_value_only(
        &mut self,
        kind: AluKind,
        size: Size,
        dst_local: u32,
        src_local: u32,
        out_local: u32,
    ) {
        self.f.instruction(&W::LocalGet(dst_local));
        self.f.instruction(&W::LocalGet(src_local));
        match kind {
            AluKind::Add => self.f.instruction(&W::I32Add),
            AluKind::Sub | AluKind::Cmp => self.f.instruction(&W::I32Sub),
            AluKind::And => self.f.instruction(&W::I32And),
            AluKind::Or => self.f.instruction(&W::I32Or),
            AluKind::Eor => self.f.instruction(&W::I32Xor),
        };
        if matches!(kind, AluKind::Add | AluKind::Sub | AluKind::Cmp) {
            self.emit_mask_size(size);
        }
        self.f.instruction(&W::LocalSet(out_local));
    }

    /// Emit pure-`i32` CCR flag updates for a binary ALU operation where
    /// `dst_local`, `src_local`, and `res_local` are already masked to `size`.
    fn emit_alu_set_flags_from_operands(
        &mut self,
        kind: AluKind,
        size: Size,
        dst_local: u32,
        src_local: u32,
        res_local: u32,
        live: u8,
    ) {
        match kind {
            AluKind::And | AluKind::Or | AluKind::Eor => {
                if (live & FL_NZVC) != 0 {
                    self.emit_set_logic_flags_masked(res_local, size, live);
                }
            }
            AluKind::Add => {
                let need_c = (live & FL_C) != 0;
                let need_x = (live & FL_X) != 0;
                if need_c || need_x {
                    match size {
                        Size::Byte => {
                            // d, s in 0..=0xFF -> carry is directly at bit 8 (0x100)
                            self.f.instruction(&W::LocalGet(dst_local));
                            self.f.instruction(&W::LocalGet(src_local));
                            self.f.instruction(&W::I32Add);
                            self.f.instruction(&W::I32Const(0x100));
                            self.f.instruction(&W::I32And);
                        }
                        Size::Word => {
                            // d, s in 0..=0xFFFF -> carry at bit 16 -> (>> 8) & 0x100
                            self.f.instruction(&W::LocalGet(dst_local));
                            self.f.instruction(&W::LocalGet(src_local));
                            self.f.instruction(&W::I32Add);
                            self.f.instruction(&W::I32Const(8));
                            self.f.instruction(&W::I32ShrU);
                            self.f.instruction(&W::I32Const(0x100));
                            self.f.instruction(&W::I32And);
                        }
                        Size::Long => {
                            // Unsigned 32-bit wrap carry iff (d + s) <u d
                            self.f.instruction(&W::LocalGet(res_local));
                            self.f.instruction(&W::LocalGet(dst_local));
                            self.f.instruction(&W::I32LtU);
                            self.f.instruction(&W::I32Const(8));
                            self.f.instruction(&W::I32Shl);
                        }
                    }
                    if need_c && need_x {
                        self.f.instruction(&W::LocalTee(L_C));
                        self.f.instruction(&W::LocalSet(L_X));
                    } else if need_c {
                        self.f.instruction(&W::LocalSet(L_C));
                    } else {
                        self.f.instruction(&W::LocalSet(L_X));
                    }
                }

                if (live & FL_V) != 0 {
                    // V = (((d ^ r) & (s ^ r)) >> (bits - 8)) & 0x80
                    self.f.instruction(&W::LocalGet(dst_local));
                    self.f.instruction(&W::LocalGet(res_local));
                    self.f.instruction(&W::I32Xor);
                    self.f.instruction(&W::LocalGet(src_local));
                    self.f.instruction(&W::LocalGet(res_local));
                    self.f.instruction(&W::I32Xor);
                    self.f.instruction(&W::I32And);
                    self.emit_extract_msb_to_bit7(size);
                    self.f.instruction(&W::LocalSet(L_V));
                }

                self.emit_set_nz_masked(res_local, size, live);
            }
            AluKind::Sub | AluKind::Cmp => {
                let need_c = (live & FL_C) != 0;
                let need_x = kind == AluKind::Sub && (live & FL_X) != 0;
                if need_c || need_x {
                    // Borrow: d <u s -> C = 0x100 (and X = C for SUB, unchanged for CMP)
                    self.f.instruction(&W::LocalGet(dst_local));
                    self.f.instruction(&W::LocalGet(src_local));
                    self.f.instruction(&W::I32LtU);
                    self.f.instruction(&W::I32Const(8));
                    self.f.instruction(&W::I32Shl);
                    if need_c && need_x {
                        self.f.instruction(&W::LocalTee(L_C));
                        self.f.instruction(&W::LocalSet(L_X));
                    } else if need_c {
                        self.f.instruction(&W::LocalSet(L_C));
                    } else {
                        self.f.instruction(&W::LocalSet(L_X));
                    }
                }

                if (live & FL_V) != 0 {
                    // V = (((d ^ s) & (d ^ r)) >> (bits - 8)) & 0x80
                    self.f.instruction(&W::LocalGet(dst_local));
                    self.f.instruction(&W::LocalGet(src_local));
                    self.f.instruction(&W::I32Xor);
                    self.f.instruction(&W::LocalGet(dst_local));
                    self.f.instruction(&W::LocalGet(res_local));
                    self.f.instruction(&W::I32Xor);
                    self.f.instruction(&W::I32And);
                    self.emit_extract_msb_to_bit7(size);
                    self.f.instruction(&W::LocalSet(L_V));
                }

                self.emit_set_nz_masked(res_local, size, live);
            }
        }
    }

    fn emit_alu_compute_and_flags(
        &mut self,
        kind: AluKind,
        size: Size,
        dst_local: u32,
        src_local: u32,
        res_local: u32,
        live: u8,
    ) {
        if kind != AluKind::Cmp || (live & (FL_Z | FL_N | FL_V)) != 0 {
            self.emit_alu_compute_value_only(kind, size, dst_local, src_local, res_local);
        }
        self.emit_alu_set_flags_from_operands(kind, size, dst_local, src_local, res_local, live);
    }

    fn emit_shift_reg(
        &mut self,
        kind: ShiftKind,
        size: Size,
        count_is_reg: bool,
        count_or_reg: u8,
        dst: u8,
        live: u8,
    ) {
        if matches!(kind, ShiftKind::Roxl | ShiftKind::Roxr) {
            self.emit_rox_reg(
                kind == ShiftKind::Roxl,
                size,
                count_is_reg,
                count_or_reg,
                dst,
                live,
            );
            return;
        }
        if !count_is_reg {
            self.emit_shift_reg_imm(kind, size, count_or_reg as u32, dst, live);
            return;
        }
        let bits = size.bits() as i32;
        let mask = size.mask() as i32;

        // L_SRC = D[dst] & mask
        self.f.instruction(&W::LocalGet(self.regs.d(dst)));
        self.emit_mask_size(size);
        self.f.instruction(&W::LocalSet(L_SRC));

        // L_T0 = shift count (mod 64)
        self.f.instruction(&W::LocalGet(self.regs.d(count_or_reg)));
        self.f.instruction(&W::I32Const(63));
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::LocalSet(L_T0));

        // If count == 0: C=0, V=0, N/Z from L_SRC, X unchanged, value unchanged.
        self.f.instruction(&W::LocalGet(L_T0));
        self.f.instruction(&W::I32Eqz);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        if (live & FL_NZVC) != 0 {
            self.emit_set_logic_flags_masked(L_SRC, size, live);
        }
        self.f.instruction(&W::Else);

        match kind {
            ShiftKind::Lsl => {
                // If cnt > bits -> res = 0, c = x = 0
                // Else -> last_bit = (src >> (bits - cnt)) & 1; res = (cnt == bits) ? 0 : (src << cnt) & mask
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::I32Const(bits));
                self.f.instruction(&W::I32GtU);
                self.f.instruction(&W::If(BlockType::Empty));
                self.depth += 1;
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_RES));
                if (live & FL_C) != 0 {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_C));
                }
                if (live & FL_X) != 0 {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_X));
                }
                self.f.instruction(&W::Else);
                if (live & (FL_C | FL_X)) != 0 {
                    // last_bit = (src >> (bits - cnt)) & 1
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32Const(bits));
                    self.f.instruction(&W::LocalGet(L_T0));
                    self.f.instruction(&W::I32Sub);
                    self.f.instruction(&W::I32ShrU);
                    self.f.instruction(&W::I32Const(1));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::I32Const(8));
                    self.f.instruction(&W::I32Shl);
                    self.emit_store_cx(live);
                }
                // res = (cnt == bits) ? 0 : ((src << cnt) & mask)
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::I32Const(bits));
                self.f.instruction(&W::I32Eq);
                self.f.instruction(&W::If(BlockType::Empty));
                self.depth += 1;
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_RES));
                self.f.instruction(&W::Else);
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::I32Shl);
                self.emit_mask_size(size);
                self.f.instruction(&W::LocalSet(L_RES));
                self.f.instruction(&W::End);
                self.depth -= 1;
                self.f.instruction(&W::End);
                self.depth -= 1;

                if (live & FL_V) != 0 {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_V));
                }
                self.emit_set_nz_masked(L_RES, size, live);
                self.emit_write_data_reg_sized(dst, size, L_RES);
            }

            ShiftKind::Asl => {
                // Same result and C/X as LSL, plus exact O(1) V-flag check:
                // - if cnt >= bits: V = (src != 0)
                // - if 1 <= cnt < bits: top_mask = mask ^ ((1 << (bits - 1 - cnt)) - 1);
                //   V = ((src & top_mask) != 0) && ((src & top_mask) != top_mask)
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::I32Const(bits));
                self.f.instruction(&W::I32GeU);
                self.f.instruction(&W::If(BlockType::Empty));
                self.depth += 1;
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_RES));
                if (live & (FL_C | FL_X)) != 0 {
                    // C = X = (cnt == bits) ? ((src & 1) << 8) : 0
                    self.f.instruction(&W::LocalGet(L_T0));
                    self.f.instruction(&W::I32Const(bits));
                    self.f.instruction(&W::I32Eq);
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32Const(1));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::I32Const(8));
                    self.f.instruction(&W::I32Shl);
                    self.emit_store_cx(live);
                }
                if (live & FL_V) != 0 {
                    // V = (src != 0) ? 0x80 : 0
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::I32Ne);
                    self.f.instruction(&W::I32Const(7));
                    self.f.instruction(&W::I32Shl);
                    self.f.instruction(&W::LocalSet(L_V));
                }
                self.f.instruction(&W::Else);
                // 1 <= cnt < bits
                if (live & (FL_C | FL_X)) != 0 {
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32Const(bits));
                    self.f.instruction(&W::LocalGet(L_T0));
                    self.f.instruction(&W::I32Sub);
                    self.f.instruction(&W::I32ShrU);
                    self.f.instruction(&W::I32Const(1));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::I32Const(8));
                    self.f.instruction(&W::I32Shl);
                    self.emit_store_cx(live);
                }

                if (live & FL_V) != 0 {
                    // top_mask = mask ^ ((1 << (bits - 1 - cnt)) - 1) in L_T1
                    self.f.instruction(&W::I32Const(mask));
                    self.f.instruction(&W::I32Const(1));
                    self.f.instruction(&W::I32Const(bits - 1));
                    self.f.instruction(&W::LocalGet(L_T0));
                    self.f.instruction(&W::I32Sub);
                    self.f.instruction(&W::I32Shl);
                    self.f.instruction(&W::I32Const(1));
                    self.f.instruction(&W::I32Sub);
                    self.f.instruction(&W::I32Xor);
                    self.f.instruction(&W::LocalTee(L_T1));
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::LocalTee(L_T2));
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::I32Ne);
                    self.f.instruction(&W::LocalGet(L_T2));
                    self.f.instruction(&W::LocalGet(L_T1));
                    self.f.instruction(&W::I32Ne);
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::I32Const(7));
                    self.f.instruction(&W::I32Shl);
                    self.f.instruction(&W::LocalSet(L_V));
                }

                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::I32Shl);
                self.emit_mask_size(size);
                self.f.instruction(&W::LocalSet(L_RES));
                self.f.instruction(&W::End);
                self.depth -= 1;

                self.emit_set_nz_masked(L_RES, size, live);
                self.emit_write_data_reg_sized(dst, size, L_RES);
            }

            ShiftKind::Lsr => {
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::I32Const(bits));
                self.f.instruction(&W::I32GtU);
                self.f.instruction(&W::If(BlockType::Empty));
                self.depth += 1;
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_RES));
                if (live & FL_C) != 0 {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_C));
                }
                if (live & FL_X) != 0 {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_X));
                }
                self.f.instruction(&W::Else);
                if (live & (FL_C | FL_X)) != 0 {
                    // last_bit = (src >> (cnt - 1)) & 1
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::LocalGet(L_T0));
                    self.f.instruction(&W::I32Const(1));
                    self.f.instruction(&W::I32Sub);
                    self.f.instruction(&W::I32ShrU);
                    self.f.instruction(&W::I32Const(1));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::I32Const(8));
                    self.f.instruction(&W::I32Shl);
                    self.emit_store_cx(live);
                }
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::I32Const(bits));
                self.f.instruction(&W::I32Eq);
                self.f.instruction(&W::If(BlockType::Empty));
                self.depth += 1;
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_RES));
                self.f.instruction(&W::Else);
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::I32ShrU);
                self.f.instruction(&W::LocalSet(L_RES));
                self.f.instruction(&W::End);
                self.depth -= 1;
                self.f.instruction(&W::End);
                self.depth -= 1;

                if (live & FL_V) != 0 {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_V));
                }
                self.emit_set_nz_masked(L_RES, size, live);
                self.emit_write_data_reg_sized(dst, size, L_RES);
            }

            ShiftKind::Asr => {
                // Sign-extend L_SRC to 32-bit in L_T1
                self.f.instruction(&W::LocalGet(L_SRC));
                match size {
                    Size::Byte => {
                        self.f.instruction(&W::I32Extend8S);
                    }
                    Size::Word => {
                        self.f.instruction(&W::I32Extend16S);
                    }
                    Size::Long => {}
                }
                self.f.instruction(&W::LocalSet(L_T1));

                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::I32Const(bits));
                self.f.instruction(&W::I32GeU);
                self.f.instruction(&W::If(BlockType::Empty));
                self.depth += 1;
                // sign bit = (L_T1 >> 31) & 1
                self.f.instruction(&W::LocalGet(L_T1));
                self.f.instruction(&W::I32Const(31));
                self.f.instruction(&W::I32ShrS); // 0 or -1
                self.emit_mask_size(size);
                self.f.instruction(&W::LocalSet(L_RES));
                if (live & (FL_C | FL_X)) != 0 {
                    self.f.instruction(&W::LocalGet(L_T1));
                    self.f.instruction(&W::I32Const(31));
                    self.f.instruction(&W::I32ShrU);
                    self.f.instruction(&W::I32Const(8));
                    self.f.instruction(&W::I32Shl);
                    self.emit_store_cx(live);
                }
                self.f.instruction(&W::Else);
                // 1 <= cnt < bits
                if (live & (FL_C | FL_X)) != 0 {
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::LocalGet(L_T0));
                    self.f.instruction(&W::I32Const(1));
                    self.f.instruction(&W::I32Sub);
                    self.f.instruction(&W::I32ShrU);
                    self.f.instruction(&W::I32Const(1));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::I32Const(8));
                    self.f.instruction(&W::I32Shl);
                    self.emit_store_cx(live);
                }
                self.f.instruction(&W::LocalGet(L_T1));
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::I32ShrS);
                self.emit_mask_size(size);
                self.f.instruction(&W::LocalSet(L_RES));
                self.f.instruction(&W::End);
                self.depth -= 1;

                if (live & FL_V) != 0 {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_V));
                }
                self.emit_set_nz_masked(L_RES, size, live);
                self.emit_write_data_reg_sized(dst, size, L_RES);
            }

            ShiftKind::Rol | ShiftKind::Ror => {
                // r = cnt & (bits - 1) in L_T1
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::I32Const(bits - 1));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::LocalTee(L_T1));
                self.f.instruction(&W::I32Eqz);
                self.f.instruction(&W::If(BlockType::Empty));
                self.depth += 1;
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::LocalSet(L_RES));
                self.f.instruction(&W::Else);
                if size == Size::Long {
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::LocalGet(L_T1));
                    if kind == ShiftKind::Rol {
                        self.f.instruction(&W::I32Rotl);
                    } else {
                        self.f.instruction(&W::I32Rotr);
                    }
                    self.f.instruction(&W::LocalSet(L_RES));
                } else {
                    if kind == ShiftKind::Rol {
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::LocalGet(L_T1));
                        self.f.instruction(&W::I32Shl);
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32Const(bits));
                        self.f.instruction(&W::LocalGet(L_T1));
                        self.f.instruction(&W::I32Sub);
                        self.f.instruction(&W::I32ShrU);
                        self.f.instruction(&W::I32Or);
                    } else {
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::LocalGet(L_T1));
                        self.f.instruction(&W::I32ShrU);
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32Const(bits));
                        self.f.instruction(&W::LocalGet(L_T1));
                        self.f.instruction(&W::I32Sub);
                        self.f.instruction(&W::I32Shl);
                        self.f.instruction(&W::I32Or);
                    }
                    self.emit_mask_size(size);
                    self.f.instruction(&W::LocalSet(L_RES));
                }
                self.f.instruction(&W::End);
                self.depth -= 1;

                // ROL sets C from bit 0 of res; ROR sets C from MSB of res; X unchanged, V = 0.
                if (live & FL_C) != 0 {
                    self.f.instruction(&W::LocalGet(L_RES));
                    if kind == ShiftKind::Ror {
                        self.f.instruction(&W::I32Const(bits - 1));
                        self.f.instruction(&W::I32ShrU);
                    }
                    self.f.instruction(&W::I32Const(1));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::I32Const(8));
                    self.f.instruction(&W::I32Shl);
                    self.f.instruction(&W::LocalSet(L_C));
                }
                if (live & FL_V) != 0 {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_V));
                }
                self.emit_set_nz_masked(L_RES, size, live);
                self.emit_write_data_reg_sized(dst, size, L_RES);
            }
            ShiftKind::Roxl | ShiftKind::Roxr => unreachable!("handled by emit_rox_reg"),
        }

        self.f.instruction(&W::End);
        self.depth -= 1;
    }

    /// Store the `0` or `0x100` carry value on top of stack into `L_C` and/or `L_X`
    /// according to `live` (caller guarantees `(live & (FL_C | FL_X)) != 0`).
    fn emit_store_cx(&mut self, live: u8) {
        let need_c = (live & FL_C) != 0;
        let need_x = (live & FL_X) != 0;
        if need_c && need_x {
            self.f.instruction(&W::LocalTee(L_C));
            self.f.instruction(&W::LocalSet(L_X));
        } else if need_c {
            self.f.instruction(&W::LocalSet(L_C));
        } else {
            self.f.instruction(&W::LocalSet(L_X));
        }
    }

    /// Branchless compile-time-specialized immediate shift/rotate (`cnt` in `1..=8`).
    fn emit_shift_reg_imm(&mut self, kind: ShiftKind, size: Size, cnt: u32, dst: u8, live: u8) {
        debug_assert!((1..=8).contains(&cnt));
        let bits = u32::from(size.bits());
        let mask = size.mask();
        let dloc = self.regs.d(dst);

        // L_SRC = D[dst] & mask
        self.f.instruction(&W::LocalGet(dloc));
        self.emit_mask_size(size);
        self.f.instruction(&W::LocalSet(L_SRC));

        match kind {
            ShiftKind::Lsl => {
                if (live & (FL_C | FL_X)) != 0 {
                    self.f.instruction(&W::LocalGet(L_SRC));
                    if bits > cnt {
                        self.f.instruction(&W::I32Const((bits - cnt) as i32));
                        self.f.instruction(&W::I32ShrU);
                    }
                    self.f.instruction(&W::I32Const(1));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::I32Const(8));
                    self.f.instruction(&W::I32Shl);
                    self.emit_store_cx(live);
                }
                if cnt == bits {
                    self.f.instruction(&W::I32Const(0));
                } else {
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32Const(cnt as i32));
                    self.f.instruction(&W::I32Shl);
                    self.emit_mask_size(size);
                }
                self.f.instruction(&W::LocalSet(L_RES));
                if (live & FL_V) != 0 {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_V));
                }
                self.emit_set_nz_masked(L_RES, size, live);
                self.emit_write_data_reg_sized(dst, size, L_RES);
            }

            ShiftKind::Asl => {
                if (live & (FL_C | FL_X)) != 0 {
                    self.f.instruction(&W::LocalGet(L_SRC));
                    if bits > cnt {
                        self.f.instruction(&W::I32Const((bits - cnt) as i32));
                        self.f.instruction(&W::I32ShrU);
                    }
                    self.f.instruction(&W::I32Const(1));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::I32Const(8));
                    self.f.instruction(&W::I32Shl);
                    self.emit_store_cx(live);
                }
                if (live & FL_V) != 0 {
                    if cnt == bits {
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32Const(0));
                        self.f.instruction(&W::I32Ne);
                        self.f.instruction(&W::I32Const(7));
                        self.f.instruction(&W::I32Shl);
                        self.f.instruction(&W::LocalSet(L_V));
                    } else {
                        let top_mask = mask ^ ((1u32 << (bits - 1 - cnt)) - 1);
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32Const(top_mask as i32));
                        self.f.instruction(&W::I32And);
                        self.f.instruction(&W::LocalTee(L_T2));
                        self.f.instruction(&W::I32Const(0));
                        self.f.instruction(&W::I32Ne);
                        self.f.instruction(&W::LocalGet(L_T2));
                        self.f.instruction(&W::I32Const(top_mask as i32));
                        self.f.instruction(&W::I32Ne);
                        self.f.instruction(&W::I32And);
                        self.f.instruction(&W::I32Const(7));
                        self.f.instruction(&W::I32Shl);
                        self.f.instruction(&W::LocalSet(L_V));
                    }
                }
                if cnt == bits {
                    self.f.instruction(&W::I32Const(0));
                } else {
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32Const(cnt as i32));
                    self.f.instruction(&W::I32Shl);
                    self.emit_mask_size(size);
                }
                self.f.instruction(&W::LocalSet(L_RES));
                self.emit_set_nz_masked(L_RES, size, live);
                self.emit_write_data_reg_sized(dst, size, L_RES);
            }

            ShiftKind::Lsr => {
                if (live & (FL_C | FL_X)) != 0 {
                    self.f.instruction(&W::LocalGet(L_SRC));
                    if cnt > 1 {
                        self.f.instruction(&W::I32Const((cnt - 1) as i32));
                        self.f.instruction(&W::I32ShrU);
                    }
                    self.f.instruction(&W::I32Const(1));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::I32Const(8));
                    self.f.instruction(&W::I32Shl);
                    self.emit_store_cx(live);
                }
                if cnt == bits {
                    self.f.instruction(&W::I32Const(0));
                } else {
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32Const(cnt as i32));
                    self.f.instruction(&W::I32ShrU);
                }
                self.f.instruction(&W::LocalSet(L_RES));
                if (live & FL_V) != 0 {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_V));
                }
                self.emit_set_nz_masked(L_RES, size, live);
                self.emit_write_data_reg_sized(dst, size, L_RES);
            }

            ShiftKind::Asr => {
                self.f.instruction(&W::LocalGet(L_SRC));
                match size {
                    Size::Byte => {
                        self.f.instruction(&W::I32Extend8S);
                    }
                    Size::Word => {
                        self.f.instruction(&W::I32Extend16S);
                    }
                    Size::Long => {}
                }
                self.f.instruction(&W::LocalSet(L_T1));

                if (live & (FL_C | FL_X)) != 0 {
                    if cnt == bits {
                        self.f.instruction(&W::LocalGet(L_T1));
                        self.f.instruction(&W::I32Const(31));
                        self.f.instruction(&W::I32ShrU);
                        self.f.instruction(&W::I32Const(8));
                        self.f.instruction(&W::I32Shl);
                        self.emit_store_cx(live);
                    } else {
                        self.f.instruction(&W::LocalGet(L_SRC));
                        if cnt > 1 {
                            self.f.instruction(&W::I32Const((cnt - 1) as i32));
                            self.f.instruction(&W::I32ShrU);
                        }
                        self.f.instruction(&W::I32Const(1));
                        self.f.instruction(&W::I32And);
                        self.f.instruction(&W::I32Const(8));
                        self.f.instruction(&W::I32Shl);
                        self.emit_store_cx(live);
                    }
                }
                self.f.instruction(&W::LocalGet(L_T1));
                self.f
                    .instruction(&W::I32Const(if cnt == bits { 31 } else { cnt as i32 }));
                self.f.instruction(&W::I32ShrS);
                self.emit_mask_size(size);
                self.f.instruction(&W::LocalSet(L_RES));
                if (live & FL_V) != 0 {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_V));
                }
                self.emit_set_nz_masked(L_RES, size, live);
                self.emit_write_data_reg_sized(dst, size, L_RES);
            }

            ShiftKind::Rol | ShiftKind::Ror => {
                let r = cnt & (bits - 1);
                if r == 0 {
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::LocalSet(L_RES));
                } else if size == Size::Long {
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32Const(r as i32));
                    if kind == ShiftKind::Rol {
                        self.f.instruction(&W::I32Rotl);
                    } else {
                        self.f.instruction(&W::I32Rotr);
                    }
                    self.f.instruction(&W::LocalSet(L_RES));
                } else {
                    if kind == ShiftKind::Rol {
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32Const(r as i32));
                        self.f.instruction(&W::I32Shl);
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32Const((bits - r) as i32));
                        self.f.instruction(&W::I32ShrU);
                        self.f.instruction(&W::I32Or);
                    } else {
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32Const(r as i32));
                        self.f.instruction(&W::I32ShrU);
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32Const((bits - r) as i32));
                        self.f.instruction(&W::I32Shl);
                        self.f.instruction(&W::I32Or);
                    }
                    self.emit_mask_size(size);
                    self.f.instruction(&W::LocalSet(L_RES));
                }
                if (live & FL_C) != 0 {
                    self.f.instruction(&W::LocalGet(L_RES));
                    if kind == ShiftKind::Ror {
                        self.f.instruction(&W::I32Const((bits - 1) as i32));
                        self.f.instruction(&W::I32ShrU);
                    }
                    self.f.instruction(&W::I32Const(1));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::I32Const(8));
                    self.f.instruction(&W::I32Shl);
                    self.f.instruction(&W::LocalSet(L_C));
                }
                if (live & FL_V) != 0 {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_V));
                }
                self.emit_set_nz_masked(L_RES, size, live);
                self.emit_write_data_reg_sized(dst, size, L_RES);
            }
            ShiftKind::Roxl | ShiftKind::Roxr => unreachable!("handled by emit_rox_reg"),
        }
    }

    /// Emit `ROXL` / `ROXR` register shift/rotate in O(1) using `i64` arithmetic.
    /// When `steps = (cnt & 63) % (bits + 1) == 0`, `C` mirrors `X`, `X` is unchanged,
    /// `V = 0`, and `N`/`Z` reflect `src`.
    fn emit_rox_reg(
        &mut self,
        is_left: bool,
        size: Size,
        count_is_reg: bool,
        count_or_reg: u8,
        dst: u8,
        live: u8,
    ) {
        let bits = u32::from(size.bits());
        let ring = bits + 1;
        let dloc = self.regs.d(dst);

        self.f.instruction(&W::LocalGet(dloc));
        self.emit_mask_size(size);
        self.f.instruction(&W::LocalSet(L_SRC));

        // L_T1 = steps = (cnt & 63) % (bits + 1)
        if count_is_reg {
            self.f.instruction(&W::LocalGet(self.regs.d(count_or_reg)));
            self.f.instruction(&W::I32Const(63));
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::I32Const(ring as i32));
            self.f.instruction(&W::I32RemU);
            self.f.instruction(&W::LocalTee(L_T1));
            self.f.instruction(&W::I32Eqz);
            self.f.instruction(&W::If(BlockType::Empty));
            self.depth += 1;
            if (live & FL_C) != 0 {
                self.f.instruction(&W::LocalGet(L_X));
                self.f.instruction(&W::LocalSet(L_C));
            }
            if (live & FL_V) != 0 {
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_V));
            }
            self.emit_set_nz_masked(L_SRC, size, live);
            self.f.instruction(&W::Else);
            self.emit_rox_nonzero_steps(is_left, size, bits, L_T1, live);
            self.emit_write_data_reg_sized(dst, size, L_RES);
            self.f.instruction(&W::End);
            self.depth -= 1;
        } else {
            // Immediate count is 1..=8, and ring is 9/17/33, so steps == count in 1..=8 (never 0!).
            self.f.instruction(&W::I32Const(count_or_reg as i32));
            self.f.instruction(&W::LocalSet(L_T1));
            self.emit_rox_nonzero_steps(is_left, size, bits, L_T1, live);
            self.emit_write_data_reg_sized(dst, size, L_RES);
        }
    }

    /// Emit `ROXL`/`ROXR` for `1 <= steps <= bits` (`steps` in `steps_local`, masked `src` in `L_SRC`).
    /// Produces masked result in `L_RES` and updates `C`/`X`/`V`/`N`/`Z` per `live`.
    fn emit_rox_nonzero_steps(
        &mut self,
        is_left: bool,
        size: Size,
        bits: u32,
        steps_local: u32,
        live: u8,
    ) {
        // L_T2 = x_in = (L_X >> 8) & 1
        self.f.instruction(&W::LocalGet(L_X));
        self.f.instruction(&W::I32Const(8));
        self.f.instruction(&W::I32ShrU);
        self.f.instruction(&W::I32Const(1));
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::LocalSet(L_T2));

        // Use i64 so shifts by `bits` (including 32) never wrap modulo 32.
        if is_left {
            // res = ((u64(src) << s) | (u64(x_in) << (s - 1)) | (u64(src) >> (bits + 1 - s))) & mask
            self.f.instruction(&W::LocalGet(L_SRC));
            self.f.instruction(&W::I64ExtendI32U);
            self.f.instruction(&W::LocalGet(steps_local));
            self.f.instruction(&W::I64ExtendI32U);
            self.f.instruction(&W::I64Shl);

            self.f.instruction(&W::LocalGet(L_T2));
            self.f.instruction(&W::I64ExtendI32U);
            self.f.instruction(&W::LocalGet(steps_local));
            self.f.instruction(&W::I32Const(1));
            self.f.instruction(&W::I32Sub);
            self.f.instruction(&W::I64ExtendI32U);
            self.f.instruction(&W::I64Shl);
            self.f.instruction(&W::I64Or);

            self.f.instruction(&W::LocalGet(L_SRC));
            self.f.instruction(&W::I64ExtendI32U);
            self.f.instruction(&W::I32Const((bits + 1) as i32));
            self.f.instruction(&W::LocalGet(steps_local));
            self.f.instruction(&W::I32Sub);
            self.f.instruction(&W::I64ExtendI32U);
            self.f.instruction(&W::I64ShrU);
            self.f.instruction(&W::I64Or);

            self.f.instruction(&W::I32WrapI64);
            self.emit_mask_size(size);
            self.f.instruction(&W::LocalSet(L_RES));

            if (live & (FL_C | FL_X)) != 0 {
                // new_x = (src >> (bits - s)) & 1
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::I32Const(bits as i32));
                self.f.instruction(&W::LocalGet(steps_local));
                self.f.instruction(&W::I32Sub);
                self.f.instruction(&W::I32ShrU);
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::I32Const(8));
                self.f.instruction(&W::I32Shl);
                self.emit_store_cx(live);
            }
        } else {
            // res = ((u64(src) >> s) | (u64(x_in) << (bits - s)) | (u64(src) << (bits + 1 - s))) & mask
            self.f.instruction(&W::LocalGet(L_SRC));
            self.f.instruction(&W::I64ExtendI32U);
            self.f.instruction(&W::LocalGet(steps_local));
            self.f.instruction(&W::I64ExtendI32U);
            self.f.instruction(&W::I64ShrU);

            self.f.instruction(&W::LocalGet(L_T2));
            self.f.instruction(&W::I64ExtendI32U);
            self.f.instruction(&W::I32Const(bits as i32));
            self.f.instruction(&W::LocalGet(steps_local));
            self.f.instruction(&W::I32Sub);
            self.f.instruction(&W::I64ExtendI32U);
            self.f.instruction(&W::I64Shl);
            self.f.instruction(&W::I64Or);

            self.f.instruction(&W::LocalGet(L_SRC));
            self.f.instruction(&W::I64ExtendI32U);
            self.f.instruction(&W::I32Const((bits + 1) as i32));
            self.f.instruction(&W::LocalGet(steps_local));
            self.f.instruction(&W::I32Sub);
            self.f.instruction(&W::I64ExtendI32U);
            self.f.instruction(&W::I64Shl);
            self.f.instruction(&W::I64Or);

            self.f.instruction(&W::I32WrapI64);
            self.emit_mask_size(size);
            self.f.instruction(&W::LocalSet(L_RES));

            if (live & (FL_C | FL_X)) != 0 {
                // new_x = (src >> (s - 1)) & 1
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::LocalGet(steps_local));
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32Sub);
                self.f.instruction(&W::I32ShrU);
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::I32Const(8));
                self.f.instruction(&W::I32Shl);
                self.emit_store_cx(live);
            }
        }
        if (live & FL_V) != 0 {
            self.f.instruction(&W::I32Const(0));
            self.f.instruction(&W::LocalSet(L_V));
        }
        self.emit_set_nz_masked(L_RES, size, live);
    }

    /// Emit 1-bit Word memory shift/rotate (`ASL/ASR/LSL/LSR/ROXL/ROXR/ROL/ROR <ea>`).
    fn emit_shift_mem(&mut self, kind: ShiftKind, dst: WasmEa, bail: BailCtx, live: u8) -> bool {
        let staged = self.emit_stage_ea(dst, Size::Word);
        self.emit_mem_read(L_EA, Size::Word, bail, L_SRC, None);

        // Compute shifted 16-bit result into L_RES BEFORE writing memory (so a write
        // fault never leaves mutated CCR flags).
        match kind {
            ShiftKind::Asl | ShiftKind::Lsl => {
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32Shl);
                self.f.instruction(&W::I32Const(0xFFFF));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::LocalSet(L_RES));
            }
            ShiftKind::Lsr => {
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32ShrU);
                self.f.instruction(&W::LocalSet(L_RES));
            }
            ShiftKind::Asr => {
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::I32Extend16S);
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32ShrS);
                self.f.instruction(&W::I32Const(0xFFFF));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::LocalSet(L_RES));
            }
            ShiftKind::Rol => {
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32Shl);
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::I32Const(15));
                self.f.instruction(&W::I32ShrU);
                self.f.instruction(&W::I32Or);
                self.f.instruction(&W::I32Const(0xFFFF));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::LocalSet(L_RES));
            }
            ShiftKind::Ror => {
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32ShrU);
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::I32Const(15));
                self.f.instruction(&W::I32Shl);
                self.f.instruction(&W::I32Or);
                self.f.instruction(&W::I32Const(0xFFFF));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::LocalSet(L_RES));
            }
            ShiftKind::Roxl => {
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32Shl);
                self.f.instruction(&W::LocalGet(L_X));
                self.f.instruction(&W::I32Const(8));
                self.f.instruction(&W::I32ShrU);
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::I32Or);
                self.f.instruction(&W::I32Const(0xFFFF));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::LocalSet(L_RES));
            }
            ShiftKind::Roxr => {
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32ShrU);
                self.f.instruction(&W::LocalGet(L_X));
                self.f.instruction(&W::I32Const(8));
                self.f.instruction(&W::I32ShrU);
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::I32Const(15));
                self.f.instruction(&W::I32Shl);
                self.f.instruction(&W::I32Or);
                self.f.instruction(&W::LocalSet(L_RES));
            }
        }

        self.emit_mem_write(L_EA, Size::Word, L_RES, bail, None, false);

        // Now update CCR flags from original L_SRC and result L_RES.
        let is_left = matches!(
            kind,
            ShiftKind::Asl | ShiftKind::Lsl | ShiftKind::Rol | ShiftKind::Roxl
        );
        let sets_x = !matches!(kind, ShiftKind::Rol | ShiftKind::Ror);
        let cx_mask = if sets_x { FL_C | FL_X } else { FL_C };
        if (live & cx_mask) != 0 {
            self.f.instruction(&W::LocalGet(L_SRC));
            if is_left {
                self.f.instruction(&W::I32Const(15));
                self.f.instruction(&W::I32ShrU);
            }
            self.f.instruction(&W::I32Const(1));
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::I32Const(8));
            self.f.instruction(&W::I32Shl);
            if sets_x {
                self.emit_store_cx(live);
            } else {
                self.f.instruction(&W::LocalSet(L_C));
            }
        }
        if (live & FL_V) != 0 {
            if kind == ShiftKind::Asl {
                // V = ((src ^ res) >> 8) & 0x80 (sign bit changed on 1-bit shift)
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::LocalGet(L_RES));
                self.f.instruction(&W::I32Xor);
                self.emit_extract_msb_to_bit7(Size::Word);
                self.f.instruction(&W::LocalSet(L_V));
            } else {
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_V));
            }
        }
        self.emit_set_nz_masked(L_RES, Size::Word, live);
        if let Some((an, new_an_loc)) = staged {
            self.f.instruction(&W::LocalGet(new_an_loc));
            self.f.instruction(&W::LocalSet(self.regs.a(an)));
        }
        true
    }

    /// Emit `DIVU.W` / `DIVS.W <src>, Dn`. Bails on divide-by-zero (and on pre-68020
    /// overflow so model-specific N/Z quirks stay on the interpreter).
    fn emit_div_word(&mut self, signed: bool, src: WasmEa, dst: u8, bail: BailCtx, live: u8) {
        let src_mod = self.emit_read_ea_staged(src, Size::Word, bail, L_SRC);
        // Zero divisor: bail cleanly before committing staged `An` so the
        // interpreter takes the exact zero-divide exception.
        self.f.instruction(&W::LocalGet(L_SRC));
        self.f.instruction(&W::I32Eqz);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.emit_bail(bail);
        self.f.instruction(&W::End);
        self.depth -= 1;

        let dloc = self.regs.d(dst);
        if !signed {
            // Unsigned: q = d /u s, r = d %u s; overflow iff q >= 0x10000
            self.f.instruction(&W::LocalGet(dloc));
            self.f.instruction(&W::LocalGet(L_SRC));
            self.f.instruction(&W::I32DivU);
            self.f.instruction(&W::LocalTee(L_RES));
            self.f.instruction(&W::I32Const(0x10000));
            self.f.instruction(&W::I32GeU);
            self.f.instruction(&W::If(BlockType::Empty));
            self.depth += 1;
            if self.pre_020 {
                self.emit_bail(bail);
            } else {
                if let Some((an, new_an_loc)) = src_mod {
                    self.f.instruction(&W::LocalGet(new_an_loc));
                    self.f.instruction(&W::LocalSet(self.regs.a(an)));
                }
                if (live & FL_V) != 0 {
                    self.f.instruction(&W::I32Const(VFLAG_SET as i32));
                    self.f.instruction(&W::LocalSet(L_V));
                }
                if (live & FL_C) != 0 {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_C));
                }
            }
            self.f.instruction(&W::Else);
            if let Some((an, new_an_loc)) = src_mod {
                self.f.instruction(&W::LocalGet(new_an_loc));
                self.f.instruction(&W::LocalSet(self.regs.a(an)));
            }
            // D[dst] = ((d %u s) << 16) | q
            self.f.instruction(&W::LocalGet(dloc));
            self.f.instruction(&W::LocalGet(L_SRC));
            self.f.instruction(&W::I32RemU);
            self.f.instruction(&W::I32Const(16));
            self.f.instruction(&W::I32Shl);
            self.f.instruction(&W::LocalGet(L_RES));
            self.f.instruction(&W::I32Or);
            self.f.instruction(&W::LocalSet(dloc));
            if (live & FL_NZVC) != 0 {
                self.emit_set_logic_flags_masked(L_RES, Size::Word, live);
            }
            self.f.instruction(&W::End);
            self.depth -= 1;
        } else {
            // Signed: s = i16(L_SRC) as i32 in L_T0
            self.f.instruction(&W::LocalGet(L_SRC));
            self.f.instruction(&W::I32Extend16S);
            self.f.instruction(&W::LocalSet(L_T0));

            // Guard `i32::MIN / -1` (which would trap in Wasm `i32.div_s`) -> overflow!
            self.f.instruction(&W::LocalGet(dloc));
            self.f.instruction(&W::I32Const(i32::MIN));
            self.f.instruction(&W::I32Eq);
            self.f.instruction(&W::LocalGet(L_T0));
            self.f.instruction(&W::I32Const(-1));
            self.f.instruction(&W::I32Eq);
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::If(BlockType::Empty));
            self.depth += 1;
            if self.pre_020 {
                self.emit_bail(bail);
            } else {
                if let Some((an, new_an_loc)) = src_mod {
                    self.f.instruction(&W::LocalGet(new_an_loc));
                    self.f.instruction(&W::LocalSet(self.regs.a(an)));
                }
                if (live & FL_V) != 0 {
                    self.f.instruction(&W::I32Const(VFLAG_SET as i32));
                    self.f.instruction(&W::LocalSet(L_V));
                }
                if (live & FL_C) != 0 {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_C));
                }
            }
            self.f.instruction(&W::Else);
            self.f.instruction(&W::LocalGet(dloc));
            self.f.instruction(&W::LocalGet(L_T0));
            self.f.instruction(&W::I32DivS);
            self.f.instruction(&W::LocalTee(L_T1));
            // Overflow iff q not in -32768..=32767 <=> (q + 32768) >=u 65536
            self.f.instruction(&W::I32Const(32768));
            self.f.instruction(&W::I32Add);
            self.f.instruction(&W::I32Const(65536));
            self.f.instruction(&W::I32GeU);
            self.f.instruction(&W::If(BlockType::Empty));
            self.depth += 1;
            if self.pre_020 {
                self.emit_bail(bail);
            } else {
                if let Some((an, new_an_loc)) = src_mod {
                    self.f.instruction(&W::LocalGet(new_an_loc));
                    self.f.instruction(&W::LocalSet(self.regs.a(an)));
                }
                if (live & FL_V) != 0 {
                    self.f.instruction(&W::I32Const(VFLAG_SET as i32));
                    self.f.instruction(&W::LocalSet(L_V));
                }
                if (live & FL_C) != 0 {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_C));
                }
            }
            self.f.instruction(&W::Else);
            if let Some((an, new_an_loc)) = src_mod {
                self.f.instruction(&W::LocalGet(new_an_loc));
                self.f.instruction(&W::LocalSet(self.regs.a(an)));
            }
            // L_RES = q & 0xFFFF
            self.f.instruction(&W::LocalGet(L_T1));
            self.f.instruction(&W::I32Const(0xFFFF));
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::LocalSet(L_RES));
            // D[dst] = ((d %s s) << 16) | L_RES
            self.f.instruction(&W::LocalGet(dloc));
            self.f.instruction(&W::LocalGet(L_T0));
            self.f.instruction(&W::I32RemS);
            self.f.instruction(&W::I32Const(16));
            self.f.instruction(&W::I32Shl);
            self.f.instruction(&W::LocalGet(L_RES));
            self.f.instruction(&W::I32Or);
            self.f.instruction(&W::LocalSet(dloc));
            if (live & FL_NZVC) != 0 {
                self.emit_set_logic_flags_masked(L_RES, Size::Word, live);
            }
            self.f.instruction(&W::End);
            self.depth -= 1;
            self.f.instruction(&W::End);
            self.depth -= 1;
        }
    }

    /// Emit 68020+ `MULU.L` / `MULS.L <src>, [Dh:]Dl`.
    #[allow(clippy::too_many_arguments)]
    fn emit_mul_long(
        &mut self,
        signed: bool,
        wide: bool,
        src: WasmEa,
        dl: u8,
        dh: u8,
        bail: BailCtx,
        live: u8,
    ) {
        let src_mod = self.emit_read_ea_staged(src, Size::Long, bail, L_SRC);
        if let Some((an, new_an_loc)) = src_mod {
            self.f.instruction(&W::LocalGet(new_an_loc));
            self.f.instruction(&W::LocalSet(self.regs.a(an)));
        }
        let dl_loc = self.regs.d(dl);
        self.f.instruction(&W::LocalGet(dl_loc));
        if signed {
            self.f.instruction(&W::I64ExtendI32S);
            self.f.instruction(&W::LocalGet(L_SRC));
            self.f.instruction(&W::I64ExtendI32S);
        } else {
            self.f.instruction(&W::I64ExtendI32U);
            self.f.instruction(&W::LocalGet(L_SRC));
            self.f.instruction(&W::I64ExtendI32U);
        }
        self.f.instruction(&W::I64Mul);
        self.f.instruction(&W::LocalTee(L_T64_R));
        self.f.instruction(&W::I32WrapI64);
        self.f.instruction(&W::LocalSet(L_RES)); // lo
        self.f.instruction(&W::LocalGet(L_T64_R));
        self.f.instruction(&W::I64Const(32));
        self.f.instruction(&W::I64ShrU);
        self.f.instruction(&W::I32WrapI64);
        self.f.instruction(&W::LocalSet(L_T0)); // hi

        if wide {
            let dh_loc = self.regs.d(dh);
            let hi_first = matches!(
                self.region.cpu_type,
                CpuType::M68EC040 | CpuType::M68LC040 | CpuType::M68040 | CpuType::M68060
            );
            if hi_first {
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::LocalSet(dh_loc));
                self.f.instruction(&W::LocalGet(L_RES));
                self.f.instruction(&W::LocalSet(dl_loc));
            } else {
                self.f.instruction(&W::LocalGet(L_RES));
                self.f.instruction(&W::LocalSet(dl_loc));
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::LocalSet(dh_loc));
            }
            if (live & FL_Z) != 0 {
                self.f.instruction(&W::LocalGet(L_RES));
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::I32Or);
                self.f.instruction(&W::LocalSet(L_NOT_Z));
            }
            if (live & FL_N) != 0 {
                self.f.instruction(&W::LocalGet(L_T0));
                self.emit_extract_msb_to_bit7(Size::Long);
                self.f.instruction(&W::LocalSet(L_N));
            }
            if (live & FL_V) != 0 {
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_V));
            }
            if (live & FL_C) != 0 {
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_C));
            }
        } else {
            self.f.instruction(&W::LocalGet(L_RES));
            self.f.instruction(&W::LocalSet(dl_loc));
            self.emit_set_nz_masked(L_RES, Size::Long, live);
            if (live & FL_V) != 0 {
                if signed {
                    // V = (hi != (lo >>s 31)) << 7
                    self.f.instruction(&W::LocalGet(L_T0));
                    self.f.instruction(&W::LocalGet(L_RES));
                    self.f.instruction(&W::I32Const(31));
                    self.f.instruction(&W::I32ShrS);
                    self.f.instruction(&W::I32Ne);
                } else {
                    self.f.instruction(&W::LocalGet(L_T0));
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::I32Ne);
                }
                self.f.instruction(&W::I32Const(7));
                self.f.instruction(&W::I32Shl);
                self.f.instruction(&W::LocalSet(L_V));
            }
            if (live & FL_C) != 0 {
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_C));
            }
        }
    }

    /// Emit `ADDX` / `SUBX` value only (inputs masked to `size`, output masked in `out_local`).
    fn emit_addx_subx_value_only(
        &mut self,
        is_sub: bool,
        size: Size,
        dst_local: u32,
        src_local: u32,
        out_local: u32,
    ) {
        self.f.instruction(&W::LocalGet(dst_local));
        self.f.instruction(&W::LocalGet(src_local));
        if is_sub {
            self.f.instruction(&W::I32Sub);
            self.f.instruction(&W::LocalGet(L_X));
            self.f.instruction(&W::I32Const(8));
            self.f.instruction(&W::I32ShrU);
            self.f.instruction(&W::I32Const(1));
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::I32Sub);
        } else {
            self.f.instruction(&W::I32Add);
            self.f.instruction(&W::LocalGet(L_X));
            self.f.instruction(&W::I32Const(8));
            self.f.instruction(&W::I32ShrU);
            self.f.instruction(&W::I32Const(1));
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::I32Add);
        }
        self.emit_mask_size(size);
        self.f.instruction(&W::LocalSet(out_local));
    }

    /// Emit `ADDX` / `SUBX` / `NEGX` CCR flags (inputs & result already masked to `size`).
    fn emit_addx_subx_flags(
        &mut self,
        is_sub: bool,
        size: Size,
        dst_local: u32,
        src_local: u32,
        res_local: u32,
        live: u8,
    ) {
        if (live & (FL_C | FL_X)) != 0 {
            // Use u64 arithmetic so `src == u32::MAX && X == 1` never wraps.
            if is_sub {
                // borrow = (u64(src) + u64(x)) > u64(dst)
                self.f.instruction(&W::LocalGet(src_local));
                self.f.instruction(&W::I64ExtendI32U);
                self.f.instruction(&W::LocalGet(L_X));
                self.f.instruction(&W::I32Const(8));
                self.f.instruction(&W::I32ShrU);
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::I64ExtendI32U);
                self.f.instruction(&W::I64Add);
                self.f.instruction(&W::LocalGet(dst_local));
                self.f.instruction(&W::I64ExtendI32U);
                self.f.instruction(&W::I64GtU);
            } else {
                // carry = (u64(dst) + u64(src) + u64(x)) > u64(mask)
                self.f.instruction(&W::LocalGet(dst_local));
                self.f.instruction(&W::I64ExtendI32U);
                self.f.instruction(&W::LocalGet(src_local));
                self.f.instruction(&W::I64ExtendI32U);
                self.f.instruction(&W::I64Add);
                self.f.instruction(&W::LocalGet(L_X));
                self.f.instruction(&W::I32Const(8));
                self.f.instruction(&W::I32ShrU);
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::I64ExtendI32U);
                self.f.instruction(&W::I64Add);
                self.f.instruction(&W::I64Const(i64::from(size.mask())));
                self.f.instruction(&W::I64GtU);
            }
            self.f.instruction(&W::I32Const(8));
            self.f.instruction(&W::I32Shl);
            self.emit_store_cx(live);
        }
        if (live & FL_V) != 0 {
            if is_sub {
                // V = ((src ^ dst) & (res ^ dst)) >> (bits - 8) & 0x80
                self.f.instruction(&W::LocalGet(src_local));
                self.f.instruction(&W::LocalGet(dst_local));
                self.f.instruction(&W::I32Xor);
                self.f.instruction(&W::LocalGet(res_local));
                self.f.instruction(&W::LocalGet(dst_local));
                self.f.instruction(&W::I32Xor);
            } else {
                // V = ((src ^ res) & (dst ^ res)) >> (bits - 8) & 0x80
                self.f.instruction(&W::LocalGet(src_local));
                self.f.instruction(&W::LocalGet(res_local));
                self.f.instruction(&W::I32Xor);
                self.f.instruction(&W::LocalGet(dst_local));
                self.f.instruction(&W::LocalGet(res_local));
                self.f.instruction(&W::I32Xor);
            }
            self.f.instruction(&W::I32And);
            self.emit_extract_msb_to_bit7(size);
            self.f.instruction(&W::LocalSet(L_V));
        }
        if (live & FL_N) != 0 {
            self.f.instruction(&W::LocalGet(res_local));
            self.emit_extract_msb_to_bit7(size);
            self.f.instruction(&W::LocalSet(L_N));
        }
        if (live & FL_Z) != 0 {
            // Z is only cleared (never set): `not_z |= res`
            self.f.instruction(&W::LocalGet(L_NOT_Z));
            self.f.instruction(&W::LocalGet(res_local));
            self.f.instruction(&W::I32Or);
            self.f.instruction(&W::LocalSet(L_NOT_Z));
        }
    }

    fn emit_addx_subx_core(
        &mut self,
        is_sub: bool,
        size: Size,
        dst_local: u32,
        src_local: u32,
        res_local: u32,
        live: u8,
    ) {
        self.emit_addx_subx_value_only(is_sub, size, dst_local, src_local, res_local);
        self.emit_addx_subx_flags(is_sub, size, dst_local, src_local, res_local, live);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_addx_subx(
        &mut self,
        is_sub: bool,
        size: Size,
        is_mem: bool,
        src_reg: u8,
        dst_reg: u8,
        bail: BailCtx,
        live: u8,
    ) -> bool {
        if !is_mem {
            self.f.instruction(&W::LocalGet(self.regs.d(src_reg)));
            self.emit_mask_size(size);
            self.f.instruction(&W::LocalSet(L_SRC));
            self.f.instruction(&W::LocalGet(self.regs.d(dst_reg)));
            self.emit_mask_size(size);
            self.f.instruction(&W::LocalSet(L_DST));
            self.emit_addx_subx_core(is_sub, size, L_DST, L_SRC, L_RES, live);
            self.emit_write_data_reg_sized(dst_reg, size, L_RES);
            false
        } else {
            let src_mod = self.emit_read_ea_staged(WasmEa::PreDec(src_reg), size, bail, L_SRC);
            if let Some((an, new_an_loc)) = src_mod {
                self.f.instruction(&W::LocalGet(self.regs.a(an)));
                self.f.instruction(&W::LocalSet(L_T3));
                self.f.instruction(&W::LocalGet(new_an_loc));
                self.f.instruction(&W::LocalSet(self.regs.a(an)));
            }
            let dst_staged = self.emit_stage_ea(WasmEa::PreDec(dst_reg), size);
            self.emit_mem_read(L_EA, size, bail, L_DST, Some(src_reg));
            self.emit_addx_subx_value_only(is_sub, size, L_DST, L_SRC, L_RES);
            self.emit_mem_write(L_EA, size, L_RES, bail, Some(src_reg), false);
            self.emit_addx_subx_flags(is_sub, size, L_DST, L_SRC, L_RES, live);
            if let Some((an, new_an_loc)) = dst_staged {
                self.f.instruction(&W::LocalGet(new_an_loc));
                self.f.instruction(&W::LocalSet(self.regs.a(an)));
            }
            true
        }
    }

    /// Emit `MOVEM.W` / `MOVEM.L` via a direct-RAM fast path. Any transfer that
    /// falls outside clean direct linear memory (out of window, readonly, filtered
    /// page, epoch-without-filter, or 68000 odd address) bails cleanly BEFORE
    /// mutating any register or memory byte so the interpreter runs it verbatim.
    fn emit_movem(
        &mut self,
        to_reg: bool,
        size: Size,
        ea: WasmEa,
        mask: u16,
        bail: BailCtx,
    ) -> bool {
        let is_predec = matches!(ea, WasmEa::PreDec(_));
        let elem_bytes = size.bytes();
        let mut reg_list: Vec<usize> = Vec::with_capacity(16);
        for i in 0..16usize {
            if (mask & (1u16 << i)) != 0 {
                reg_list.push(if is_predec { 15 - i } else { i });
            }
        }
        let count = reg_list.len() as u32;
        let total_bytes = count * elem_bytes;

        if !to_reg {
            self.f.instruction(&W::I32Const(0));
            self.f.instruction(&W::LocalSet(L_CHECK_STORE));
        }

        // Compute lowest byte address of the contiguous transfer into L_EA,
        // and staged updated An (if PreDec/PostInc) into L_TMP_AN.
        let update_an: Option<u8> = match ea {
            WasmEa::PreDec(r) => {
                self.f.instruction(&W::LocalGet(self.regs.a(r)));
                self.f.instruction(&W::I32Const(total_bytes as i32));
                self.f.instruction(&W::I32Sub);
                self.f.instruction(&W::LocalTee(L_EA));
                self.f.instruction(&W::LocalSet(L_TMP_AN));
                Some(r)
            }
            WasmEa::PostInc(r) => {
                self.f.instruction(&W::LocalGet(self.regs.a(r)));
                self.f.instruction(&W::LocalTee(L_EA));
                self.f.instruction(&W::I32Const(total_bytes as i32));
                self.f.instruction(&W::I32Add);
                self.f.instruction(&W::LocalSet(L_TMP_AN));
                Some(r)
            }
            _ => {
                self.emit_compute_ea_addr(ea, size);
                self.f.instruction(&W::LocalSet(L_EA));
                None
            }
        };

        // Masked start address in L_T0.
        self.f.instruction(&W::LocalGet(L_EA));
        if self.address_mask != u32::MAX {
            self.f.instruction(&W::I32Const(self.address_mask as i32));
            self.f.instruction(&W::I32And);
        }
        self.f.instruction(&W::LocalSet(L_T0));

        // 68000 odd-address alignment check before touching state.
        if self.pre_020 {
            self.f.instruction(&W::LocalGet(L_T0));
            self.f.instruction(&W::I32Const(1));
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::If(BlockType::Empty));
            self.depth += 1;
            self.emit_bail(bail);
            self.f.instruction(&W::End);
            self.depth -= 1;
        }

        // Require the entire `[L_T0, L_T0 + total_bytes)` span to lie inside the
        // direct RAM window (writable for stores).
        let lim_local = if to_reg { L_RAM_LEN } else { L_WRAM_LEN };
        self.f.instruction(&W::LocalGet(L_T0));
        self.f.instruction(&W::LocalGet(L_RAM_BASE));
        self.f.instruction(&W::I32Sub);
        self.f.instruction(&W::LocalSet(L_T1));

        self.f.instruction(&W::LocalGet(lim_local));
        self.f.instruction(&W::I32Const(total_bytes as i32));
        self.f.instruction(&W::I32LtU);
        self.f.instruction(&W::LocalGet(L_T1));
        self.f.instruction(&W::LocalGet(lim_local));
        self.f.instruction(&W::I32Const(total_bytes as i32));
        self.f.instruction(&W::I32Sub);
        self.f.instruction(&W::I32GtU);
        self.f.instruction(&W::I32Or);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.emit_bail(bail);
        self.f.instruction(&W::End);
        self.depth -= 1;

        if !to_reg {
            // For stores with epoch tracking or an active store filter, require
            // clean direct RAM (global byte 0 | start page | end page == 0) and
            // bail cleanly BEFORE mutating any register or memory byte otherwise.
            // This guarantees zero partial/duplicate writes if a bus write or
            // observer would fault mid-MOVEM.
            self.f.instruction(&W::LocalGet(L_FILTER_PTR));
            self.f.instruction(&W::I32Const(0));
            self.f.instruction(&W::I32Ne);
            self.f.instruction(&W::If(BlockType::Empty));
            self.depth += 1;
            self.f.instruction(&W::LocalGet(L_FILTER_PTR));
            self.f.instruction(&W::I32Load8U(mem_arg(0, 0)));
            self.f.instruction(&W::LocalGet(L_FILTER_PTR));
            self.f.instruction(&W::LocalGet(L_T0));
            self.f.instruction(&W::I32Const(WASM_PAGE_SHIFT as i32));
            self.f.instruction(&W::I32ShrU);
            self.f.instruction(&W::I32Add);
            self.f.instruction(&W::I32Load8U(mem_arg(1, 0)));
            self.f.instruction(&W::I32Or);
            self.f.instruction(&W::LocalGet(L_FILTER_PTR));
            self.f.instruction(&W::LocalGet(L_T0));
            self.f.instruction(&W::I32Const((total_bytes - 1) as i32));
            self.f.instruction(&W::I32Add);
            self.f.instruction(&W::I32Const(WASM_PAGE_SHIFT as i32));
            self.f.instruction(&W::I32ShrU);
            self.f.instruction(&W::I32Add);
            self.f.instruction(&W::I32Load8U(mem_arg(1, 0)));
            self.f.instruction(&W::I32Or);
            self.f.instruction(&W::If(BlockType::Empty));
            self.depth += 1;
            self.emit_bail(bail);
            self.f.instruction(&W::End);
            self.depth -= 1;
            self.f.instruction(&W::Else);
            self.f.instruction(&W::LocalGet(L_EPOCH_NZ));
            self.f.instruction(&W::If(BlockType::Empty));
            self.depth += 1;
            self.emit_bail(bail);
            self.f.instruction(&W::End);
            self.depth -= 1;
            self.f.instruction(&W::End);
            self.depth -= 1;

            // Direct linear-memory stores at L_T2 = ram_ptr + L_T1.
            self.f.instruction(&W::LocalGet(L_RAM_PTR));
            self.f.instruction(&W::LocalGet(L_T1));
            self.f.instruction(&W::I32Add);
            self.f.instruction(&W::LocalSet(L_T2));
            for (k, &reg_idx) in reg_list.iter().enumerate() {
                let slot_idx = if is_predec {
                    (count as usize - 1) - k
                } else {
                    k
                };
                let off = (slot_idx as u64) * u64::from(elem_bytes);
                let rloc = self.regs.dar(reg_idx as u8);
                self.f.instruction(&W::LocalGet(L_T2));
                self.f.instruction(&W::LocalGet(rloc));
                match size {
                    Size::Word => {
                        self.emit_bswap16();
                        self.f.instruction(&W::I32Store16(mem_arg(off, 0)));
                    }
                    Size::Long => {
                        self.emit_bswap32();
                        self.f.instruction(&W::I32Store(mem_arg(off, 0)));
                    }
                    Size::Byte => unreachable!("MOVEM is Word or Long"),
                }
            }

            if let Some(r) = update_an {
                self.f.instruction(&W::LocalGet(L_TMP_AN));
                self.f.instruction(&W::LocalSet(self.regs.a(r)));
            }

            // Without page tracking, check if `[L_T0, L_T0 + total_bytes)` overlapped code.
            self.f.instruction(&W::LocalGet(L_EPOCH_NZ));
            self.f.instruction(&W::I32Eqz);
            self.f.instruction(&W::If(BlockType::Empty));
            self.emit_smc_overlap_span(total_bytes);
            self.f.instruction(&W::End);
            return true;
        }

        // Memory-to-register direct linear-memory loads at L_T2 = ram_ptr + L_T1.
        self.f.instruction(&W::LocalGet(L_RAM_PTR));
        self.f.instruction(&W::LocalGet(L_T1));
        self.f.instruction(&W::I32Add);
        self.f.instruction(&W::LocalSet(L_T2));

        for (k, &reg_idx) in reg_list.iter().enumerate() {
            let slot_idx = if is_predec {
                (count as usize - 1) - k
            } else {
                k
            };
            let off = (slot_idx as u64) * u64::from(elem_bytes);
            let rloc = self.regs.dar(reg_idx as u8);
            self.f.instruction(&W::LocalGet(L_T2));
            match size {
                Size::Word => {
                    self.f.instruction(&W::I32Load16U(mem_arg(off, 0)));
                    self.emit_bswap16();
                    self.f.instruction(&W::I32Extend16S);
                }
                Size::Long => {
                    self.f.instruction(&W::I32Load(mem_arg(off, 0)));
                    self.emit_bswap32();
                }
                Size::Byte => unreachable!("MOVEM is Word or Long"),
            }
            self.f.instruction(&W::LocalSet(rloc));
        }

        if let Some(r) = update_an {
            self.f.instruction(&W::LocalGet(L_TMP_AN));
            self.f.instruction(&W::LocalSet(self.regs.a(r)));
        }

        false
    }

    fn emit_bit_op(
        &mut self,
        kind: BitKind,
        bit_is_reg: bool,
        bit_src: u8,
        dst: WasmEa,
        bail: BailCtx,
        live: u8,
    ) -> bool {
        // Compute bit mask in L_SRC: (1 << (bit_num & (31 for Dn, 7 for mem)))
        let bit_mask_mod = if matches!(dst, WasmEa::DataReg(_)) {
            31
        } else {
            7
        };
        if bit_is_reg {
            self.f.instruction(&W::I32Const(1));
            self.f.instruction(&W::LocalGet(self.regs.d(bit_src)));
            self.f.instruction(&W::I32Const(bit_mask_mod));
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::I32Shl);
        } else {
            let mask = 1u32 << ((bit_src as u32) & (bit_mask_mod as u32));
            self.f.instruction(&W::I32Const(mask as i32));
        }
        self.f.instruction(&W::LocalSet(L_SRC));

        match dst {
            WasmEa::DataReg(r) => {
                let dloc = self.regs.d(r);
                if (live & FL_Z) != 0 {
                    self.f.instruction(&W::LocalGet(dloc));
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::LocalSet(L_NOT_Z));
                }
                match kind {
                    BitKind::Btst => {}
                    BitKind::Bchg => {
                        self.f.instruction(&W::LocalGet(dloc));
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32Xor);
                        self.f.instruction(&W::LocalSet(dloc));
                    }
                    BitKind::Bclr => {
                        self.f.instruction(&W::LocalGet(dloc));
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32Const(-1));
                        self.f.instruction(&W::I32Xor);
                        self.f.instruction(&W::I32And);
                        self.f.instruction(&W::LocalSet(dloc));
                    }
                    BitKind::Bset => {
                        self.f.instruction(&W::LocalGet(dloc));
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32Or);
                        self.f.instruction(&W::LocalSet(dloc));
                    }
                }
                false
            }
            _ => {
                let staged = self.emit_stage_ea(dst, Size::Byte);
                self.emit_mem_read(L_EA, Size::Byte, bail, L_DST, None);
                if kind == BitKind::Btst {
                    if (live & FL_Z) != 0 {
                        self.f.instruction(&W::LocalGet(L_DST));
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32And);
                        self.f.instruction(&W::LocalSet(L_NOT_Z));
                    }
                    if let Some((an, new_an_loc)) = staged {
                        self.f.instruction(&W::LocalGet(new_an_loc));
                        self.f.instruction(&W::LocalSet(self.regs.a(an)));
                    }
                    false
                } else {
                    self.f.instruction(&W::LocalGet(L_DST));
                    match kind {
                        BitKind::Bchg => {
                            self.f.instruction(&W::LocalGet(L_SRC));
                            self.f.instruction(&W::I32Xor);
                        }
                        BitKind::Bclr => {
                            self.f.instruction(&W::LocalGet(L_SRC));
                            self.f.instruction(&W::I32Const(-1));
                            self.f.instruction(&W::I32Xor);
                            self.f.instruction(&W::I32And);
                        }
                        BitKind::Bset => {
                            self.f.instruction(&W::LocalGet(L_SRC));
                            self.f.instruction(&W::I32Or);
                        }
                        BitKind::Btst => unreachable!(),
                    }
                    self.f.instruction(&W::LocalSet(L_RES));
                    self.emit_mem_write(L_EA, Size::Byte, L_RES, bail, None, false);
                    if (live & FL_Z) != 0 {
                        self.f.instruction(&W::LocalGet(L_DST));
                        self.f.instruction(&W::LocalGet(L_SRC));
                        self.f.instruction(&W::I32And);
                        self.f.instruction(&W::LocalSet(L_NOT_Z));
                    }
                    if let Some((an, new_an_loc)) = staged {
                        self.f.instruction(&W::LocalGet(new_an_loc));
                        self.f.instruction(&W::LocalSet(self.regs.a(an)));
                    }
                    true
                }
            }
        }
    }
}

// Keep unused flag constants referenced for static verification.
const _: () = {
    assert!(XFLAG_SET == 0x100);
    assert!(NFLAG_SET == 0x80);
    assert!(VFLAG_SET == 0x80);
    assert!(CFLAG_SET == 0x100);
};
