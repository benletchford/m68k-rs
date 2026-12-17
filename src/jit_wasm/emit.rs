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
use crate::core::types::Size;

use super::abi::{
    WASM_FAULT_BIT, WASM_FLAG_PRE_68020, WASM_PAGE_SHIFT, WASM_STOPPED_BAIL, WASM_STOPPED_NONE,
    WASM_STOPPED_WATCH_PC, WasmCpuState, WasmExecCtx,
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
const L_ADDR_MASK: u32 = 13;
const L_PRE_020: u32 = 14;
const L_RAM_PTR: u32 = 15;
const L_RAM_BASE: u32 = 16;
const L_RAM_LEN: u32 = 17;
const L_FILTER_PTR: u32 = 18;
const L_RAM_RO: u32 = 19;
const L_STOP_PC: u32 = 20;
const L_EPOCH_NZ: u32 = 21;
// Scratch i32 locals
const L_EA: u32 = 22;
const L_SRC: u32 = 23;
const L_DST: u32 = 24;
const L_RES: u32 = 25;
const L_T0: u32 = 26;
const L_T1: u32 = 27;
const L_T2: u32 = 28;
const L_T3: u32 = 29;
const L_TMP_AN: u32 = 30;
const L_CHECK_STORE: u32 = 31;
// Fixed i64 locals (allocated right after fixed i32 locals)
const FIXED_I32_COUNT: u32 = 30; // indices 2..=31
const L_T64_A: u32 = 32;
const L_T64_B: u32 = 33;
const L_T64_R: u32 = 34;
const FIXED_I64_COUNT: u32 = 3; // indices 32..=34
const FIRST_REG_LOCAL: u32 = 35;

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
                    WasmOp::AluToReg { src, dst, .. } | WasmOp::MulWord { src, dst, .. } => {
                        mark_ea(src, false, &mut read, &mut written);
                        read[dst as usize] = true;
                        written[dst as usize] = true;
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
                    WasmOp::Scc { dst, .. } => {
                        read[dst as usize] = true;
                        written[dst as usize] = true;
                    }
                }
            }
            if let WasmTerm::Dbcc { reg, .. } = b.term {
                read[reg as usize] = true;
                written[reg as usize] = true;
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

    let mut emitter = Emitter {
        f: &mut f,
        regs: &regs,
        region,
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
        self.load_state_u32(WasmCpuState::OFF_ADDRESS_MASK, L_ADDR_MASK);
        // is_pre_020 = (state.flags & WASM_FLAG_PRE_68020) != 0
        self.f.instruction(&W::LocalGet(L_STATE));
        self.f
            .instruction(&W::I32Load(mem_arg(WasmCpuState::OFF_FLAGS, 2)));
        self.f.instruction(&W::I32Const(WASM_FLAG_PRE_68020 as i32));
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::LocalSet(L_PRE_020));

        self.load_ctx_u32(WasmExecCtx::OFF_BUDGET, L_BUDGET);
        self.load_ctx_u32(WasmExecCtx::OFF_RAM_PTR, L_RAM_PTR);
        self.load_ctx_u32(WasmExecCtx::OFF_RAM_BASE, L_RAM_BASE);
        self.load_ctx_u32(WasmExecCtx::OFF_RAM_LEN, L_RAM_LEN);
        self.load_ctx_u32(WasmExecCtx::OFF_STORE_FILTER_PTR, L_FILTER_PTR);
        self.load_ctx_u32(WasmExecCtx::OFF_RAM_READONLY, L_RAM_RO);
        self.load_ctx_u32(WasmExecCtx::OFF_STOP_PC, L_STOP_PC);
        // epoch_nz = ctx.epoch != 0
        self.f.instruction(&W::LocalGet(L_CTX));
        self.f
            .instruction(&W::I64Load(mem_arg(WasmExecCtx::OFF_EPOCH, 3)));
        self.f.instruction(&W::I64Const(0));
        self.f.instruction(&W::I64Ne);
        self.f.instruction(&W::LocalSet(L_EPOCH_NZ));

        // Clear ctx.stopped = WASM_STOPPED_NONE
        self.store_ctx_const(WasmExecCtx::OFF_STOPPED, WASM_STOPPED_NONE);
        self.f.instruction(&W::I32Const(0));
        self.f.instruction(&W::LocalSet(L_RETIRED));
        self.f.instruction(&W::I32Const(0));
        self.f.instruction(&W::LocalSet(L_CUR_BLOCK));

        // --- Outer $exit block ---
        self.f.instruction(&W::Block(BlockType::Empty));
        self.depth = 0; // br 0 -> $exit

        // --- Dispatch loop ($dispatch is at depth 1 from inside the loop) ---
        self.f.instruction(&W::Loop(BlockType::Empty));
        self.depth = 1; // br 0 -> $dispatch, br 1 -> $exit

        // Check optional watchpoint PC before executing the next block.
        self.f.instruction(&W::LocalGet(L_STOP_PC));
        self.f.instruction(&W::I32Const(-1)); // u32::MAX
        self.f.instruction(&W::I32Ne);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.f.instruction(&W::LocalGet(L_PC));
        self.f.instruction(&W::LocalGet(L_STOP_PC));
        self.f.instruction(&W::I32Eq);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.store_ctx_const(WasmExecCtx::OFF_STOPPED, WASM_STOPPED_WATCH_PC);
        self.br_exit();
        self.f.instruction(&W::End);
        self.depth -= 1;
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

    fn emit_bail_at(&mut self, pc: u32) {
        self.f.instruction(&W::I32Const(pc as i32));
        self.f.instruction(&W::LocalSet(L_PC));
        self.store_ctx_const(WasmExecCtx::OFF_STOPPED, WASM_STOPPED_BAIL);
        self.br_exit();
    }

    fn emit_block(&mut self, b_idx: usize) {
        let block: WasmBlock = self.region.blocks[b_idx].clone();
        let needed = block.retired_insns();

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

        for insn in &block.insns {
            self.emit_insn(*insn);
        }

        self.emit_term(block.term);
    }

    fn emit_insn(&mut self, insn: WasmInsn) {
        let pc = insn.pc;
        let next_pc = pc.wrapping_add(insn.len);
        let mut did_mem_write = false;

        match insn.op {
            WasmOp::Nop => {}

            WasmOp::Moveq { dst, imm } => {
                let val = imm as i32 as u32;
                self.f.instruction(&W::I32Const(val as i32));
                self.f.instruction(&W::LocalSet(self.regs.d(dst)));
                self.emit_set_logic_flags_const_or_local(self.regs.d(dst), Size::Long);
            }

            WasmOp::Move { size, src, dst } => {
                // 68k MOVE evaluates and reads `src` completely before `dst`.
                if src.is_memory() && dst.is_memory() {
                    // Mem-to-mem MOVE may trigger `begin_memory_copy`/`end_memory_copy`
                    // whenever direct FastMem/clean-TrackedMem copy does not apply.
                    // Pre-check window/filter/alignment on `src` and read directly from
                    // linear memory BEFORE touching the bus so a bail on `src` or `dst`
                    // never double-reads MMIO/observed memory or skips copy callbacks.
                    did_mem_write = self.emit_move_mem_to_mem(size, src, dst, pc);
                } else {
                    let src_mod = self.emit_read_ea_staged(src, size, pc, L_SRC);
                    // Save old An in L_T3 in case dst bails before write.
                    let src_an = src_mod.map(|(an, _)| an);
                    if let Some((an, new_an_loc)) = src_mod {
                        self.f.instruction(&W::LocalGet(self.regs.a(an)));
                        self.f.instruction(&W::LocalSet(L_T3));
                        self.f.instruction(&W::LocalGet(new_an_loc));
                        self.f.instruction(&W::LocalSet(self.regs.a(an)));
                    }
                    did_mem_write =
                        self.emit_write_ea_with_restore(dst, size, pc, L_SRC, src_an, false);
                }
                // Set N/Z from L_SRC (masked to size), V=0, C=0, X unchanged.
                self.emit_set_logic_flags_const_or_local(L_SRC, size);
            }

            WasmOp::Movea { size, src, dst } => {
                let src_mod = self.emit_read_ea_staged(src, size, pc, L_SRC);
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
                    did_mem_write = self.emit_rmw_alu(kind, size, L_SRC, dst, pc);
                }
            }

            WasmOp::AluToReg {
                kind,
                size,
                src,
                dst,
            } => {
                let src_mod = self.emit_read_ea_staged(src, size, pc, L_SRC);
                if let Some((an, new_an_loc)) = src_mod {
                    self.f.instruction(&W::LocalGet(new_an_loc));
                    self.f.instruction(&W::LocalSet(self.regs.a(an)));
                }
                self.f.instruction(&W::LocalGet(self.regs.d(dst)));
                self.f.instruction(&W::LocalSet(L_DST));
                self.emit_alu_compute_and_flags(kind, size, L_DST, L_SRC, L_RES);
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
                self.f.instruction(&W::LocalSet(L_SRC));
                did_mem_write = self.emit_rmw_alu(kind, size, L_SRC, dst, pc);
            }

            WasmOp::AluAddr {
                kind,
                size,
                src,
                dst,
            } => {
                let src_mod = self.emit_read_ea_staged(src, size, pc, L_SRC);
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
                        self.f.instruction(&W::LocalGet(self.regs.a(dst)));
                        self.f.instruction(&W::LocalSet(L_DST));
                        self.emit_alu_compute_and_flags(
                            AluKind::Cmp,
                            Size::Long,
                            L_DST,
                            L_SRC,
                            L_RES,
                        );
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
                did_mem_write = self.emit_rmw_alu(kind, size, L_SRC, dst, pc);
            }

            WasmOp::Unary { kind, size, dst } => match kind {
                UnaryKind::Clr => {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_RES));
                    did_mem_write =
                        self.emit_write_ea_with_restore(dst, size, pc, L_RES, None, false);
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_N));
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_NOT_Z));
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_V));
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_C));
                }
                UnaryKind::Tst => {
                    let dst_mod = self.emit_read_ea_staged(dst, size, pc, L_DST);
                    if let Some((an, new_an_loc)) = dst_mod {
                        self.f.instruction(&W::LocalGet(new_an_loc));
                        self.f.instruction(&W::LocalSet(self.regs.a(an)));
                    }
                    self.emit_set_logic_flags_const_or_local(L_DST, size);
                }
                UnaryKind::Not => {
                    did_mem_write = self.emit_rmw_unary(false, size, dst, pc);
                }
                UnaryKind::Neg => {
                    did_mem_write = self.emit_rmw_unary(true, size, dst, pc);
                }
            },

            WasmOp::Swap { reg } => {
                let rloc = self.regs.d(reg);
                self.f.instruction(&W::LocalGet(rloc));
                self.f.instruction(&W::I32Const(16));
                self.f.instruction(&W::I32Rotr);
                self.f.instruction(&W::LocalTee(rloc));
                self.f.instruction(&W::LocalSet(L_RES));
                self.emit_set_logic_flags_const_or_local(L_RES, Size::Long);
            }

            WasmOp::Ext { reg, to_long } => {
                let rloc = self.regs.d(reg);
                if to_long {
                    self.f.instruction(&W::LocalGet(rloc));
                    self.f.instruction(&W::I32Extend16S);
                    self.f.instruction(&W::LocalTee(rloc));
                    self.f.instruction(&W::LocalSet(L_RES));
                    self.emit_set_logic_flags_const_or_local(L_RES, Size::Long);
                } else {
                    self.f.instruction(&W::LocalGet(rloc));
                    self.f.instruction(&W::I32Extend8S);
                    self.f.instruction(&W::I32Const(0xFFFF));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::LocalSet(L_RES));
                    self.emit_write_data_reg_sized(reg, Size::Word, L_RES);
                    self.emit_set_logic_flags_const_or_local(L_RES, Size::Word);
                }
            }

            WasmOp::Extb { reg } => {
                let rloc = self.regs.d(reg);
                self.f.instruction(&W::LocalGet(rloc));
                self.f.instruction(&W::I32Extend8S);
                self.f.instruction(&W::LocalTee(rloc));
                self.f.instruction(&W::LocalSet(L_RES));
                self.emit_set_logic_flags_const_or_local(L_RES, Size::Long);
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
                let src_mod = self.emit_read_ea_staged(src, Size::Word, pc, L_SRC);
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
                    self.f.instruction(&W::I32Const(0xFFFF));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::I32Mul);
                }
                self.f.instruction(&W::LocalTee(dloc));
                self.f.instruction(&W::LocalSet(L_RES));
                self.emit_set_logic_flags_const_or_local(L_RES, Size::Long);
            }

            WasmOp::ShiftReg {
                kind,
                size,
                count_is_reg,
                count_or_reg,
                dst,
            } => {
                self.emit_shift_reg(kind, size, count_is_reg, count_or_reg, dst);
            }

            WasmOp::BitOp {
                kind,
                bit_is_reg,
                bit_src,
                dst,
            } => {
                did_mem_write = self.emit_bit_op(kind, bit_is_reg, bit_src, dst, pc);
            }

            WasmOp::Scc { cond, dst } => {
                self.emit_eval_cond(cond);
                self.f.instruction(&W::LocalSet(L_T0));
                self.f.instruction(&W::I32Const(0xFF));
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::Select);
                self.f.instruction(&W::LocalSet(L_RES));
                self.emit_write_data_reg_sized(dst, Size::Byte, L_RES);
            }
        }

        // Advance architectural PC/PPC/IR and retired count for this instruction.
        self.f.instruction(&W::I32Const(pc as i32));
        self.f.instruction(&W::LocalSet(L_PPC));
        self.f.instruction(&W::I32Const(insn.opcode as i32));
        self.f.instruction(&W::LocalSet(L_IR));
        self.f.instruction(&W::I32Const(next_pc as i32));
        self.f.instruction(&W::LocalSet(L_PC));
        self.f.instruction(&W::LocalGet(L_RETIRED));
        self.f.instruction(&W::I32Const(1));
        self.f.instruction(&W::I32Add);
        self.f.instruction(&W::LocalSet(L_RETIRED));

        // After any memory store, check if a tracked code page was modified
        // (only calls `code_changed` when `ctx.epoch != 0` and a store hit a
        // host helper or ran without a store filter).
        if did_mem_write {
            self.emit_post_write_smc_check();
        }
    }

    fn emit_post_write_smc_check(&mut self) {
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
            self.f.instruction(&W::I32Const(next_idx as i32));
            self.f.instruction(&W::LocalSet(L_CUR_BLOCK));
            self.br_dispatch();
        } else {
            self.br_exit();
        }
    }

    fn emit_term(&mut self, term: WasmTerm) {
        match term {
            WasmTerm::Fallthrough { next_pc } => {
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
                self.f.instruction(&W::I32Const(1));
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
                self.f.instruction(&W::I32Const(1));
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
                self.f.instruction(&W::I32Const(1));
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
        pc: u32,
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
                self.emit_mem_read(L_EA, size, pc, out_local, None);
                staged
            }
        }
    }

    /// Emit a memory-to-memory `MOVE.<size> <src>, <dst>` without ever invoking
    /// a bus helper before knowing both `src` and `dst` can complete directly
    /// in side-effect-free linear memory (clean `FastMem` or `TrackedMem` with
    /// zero store-filter bytes over global byte 0 and all touched `src`/`dst`
    /// pages). Any non-direct case bails cleanly at `pc` with zero bus reads or
    /// writes so the Rust interpreter executes the exact single-read +
    /// `begin_memory_copy` / `write_*` / `end_memory_copy` sequence.
    fn emit_move_mem_to_mem(&mut self, size: Size, src: WasmEa, dst: WasmEa, pc: u32) -> bool {
        let bytes = size.bytes();
        // Fast bail if direct writable RAM is disabled (helpers-only / readonly).
        self.f.instruction(&W::LocalGet(L_RAM_RO));
        self.f.instruction(&W::I32Const(0));
        self.f.instruction(&W::I32Ne);
        self.f.instruction(&W::LocalGet(L_RAM_LEN));
        self.f.instruction(&W::I32Const(bytes as i32));
        self.f.instruction(&W::I32LtU);
        self.f.instruction(&W::I32Or);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.emit_bail_at(pc);
        self.f.instruction(&W::End);
        self.depth -= 1;

        // Stage `src` into `L_EA` without modifying `src` `An` yet.
        let src_mod = self.emit_stage_ea(src, size);

        // Masked source address in `L_T0`.
        self.f.instruction(&W::LocalGet(L_EA));
        self.f.instruction(&W::LocalGet(L_ADDR_MASK));
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::LocalSet(L_T0));

        // 68000 odd-address alignment check on `src` before any state mutation.
        if size != Size::Byte {
            self.f.instruction(&W::LocalGet(L_PRE_020));
            self.f.instruction(&W::LocalGet(L_T0));
            self.f.instruction(&W::I32Const(1));
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::If(BlockType::Empty));
            self.depth += 1;
            self.emit_bail_at(pc);
            self.f.instruction(&W::End);
            self.depth -= 1;
        }

        // Check `src` lies inside `[ram_base, ram_base + ram_len - bytes]`.
        self.f.instruction(&W::LocalGet(L_T0));
        self.f.instruction(&W::LocalGet(L_RAM_BASE));
        self.f.instruction(&W::I32Sub);
        self.f.instruction(&W::LocalTee(L_T1));
        self.f.instruction(&W::LocalGet(L_RAM_LEN));
        self.f.instruction(&W::I32Const(bytes as i32));
        self.f.instruction(&W::I32Sub);
        self.f.instruction(&W::I32GtU);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.emit_bail_at(pc);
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
        self.emit_bail_at(pc);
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
        self.emit_write_ea_with_restore(dst, size, pc, L_SRC, src_an, true)
    }

    /// Write `val_local` into `dst`. If `restore_an` is `Some(an)`, restores
    /// `A[an] = L_T3` before bailing on alignment/write fault. If `bail_on_slow`
    /// is `true` (mem-to-mem `MOVE`), any non-direct store bails cleanly at `pc`
    /// rather than calling `write_*` so `begin_memory_copy` / `end_memory_copy`
    /// stay exact. Returns `true` if `dst` is a memory EA.
    fn emit_write_ea_with_restore(
        &mut self,
        dst: WasmEa,
        size: Size,
        pc: u32,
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
                self.emit_mem_write(L_EA, size, val_local, pc, restore_an, bail_on_slow);
                if let Some((an, new_an_loc)) = staged {
                    self.f.instruction(&W::LocalGet(new_an_loc));
                    self.f.instruction(&W::LocalSet(self.regs.a(an)));
                }
                true
            }
        }
    }

    /// Emit read-modify-write binary ALU (`dst = dst op src_local`) or `CMP` on `dst`.
    /// Returns `true` if a memory store was performed.
    fn emit_rmw_alu(
        &mut self,
        kind: AluKind,
        size: Size,
        src_local: u32,
        dst: WasmEa,
        pc: u32,
    ) -> bool {
        match dst {
            WasmEa::DataReg(r) => {
                self.f.instruction(&W::LocalGet(self.regs.d(r)));
                self.emit_mask_size(size);
                self.f.instruction(&W::LocalSet(L_DST));
                self.emit_alu_compute_and_flags(kind, size, L_DST, src_local, L_RES);
                if kind != AluKind::Cmp {
                    self.emit_write_data_reg_sized(r, size, L_RES);
                }
                false
            }
            _ => {
                let staged = self.emit_stage_ea(dst, size);
                self.emit_mem_read(L_EA, size, pc, L_DST, None);
                if kind == AluKind::Cmp {
                    if let Some((an, new_an_loc)) = staged {
                        self.f.instruction(&W::LocalGet(new_an_loc));
                        self.f.instruction(&W::LocalSet(self.regs.a(an)));
                    }
                    self.emit_alu_compute_and_flags(kind, size, L_DST, src_local, L_RES);
                    false
                } else {
                    // Compute result first, write to L_EA (which is already aligned/valid),
                    // then commit any An update and CCR flags.
                    // Wait: compute into L_RES without mutating CCR yet, OR since write can
                    // only fail on bus fault, compute result + write + flags!
                    // Even safer: if write bails, CCR hasn't been touched if we write first?
                    // For RMW, we need L_RES before writing, and writing to L_EA after reading
                    // L_EA checks the exact same address — compute L_RES, write L_RES, then
                    // set flags + commit An!
                    self.emit_alu_compute_value_only(kind, size, L_DST, src_local, L_RES);
                    self.emit_mem_write(L_EA, size, L_RES, pc, None, false);
                    self.emit_alu_set_flags_from_operands(kind, size, L_DST, src_local, L_RES);
                    if let Some((an, new_an_loc)) = staged {
                        self.f.instruction(&W::LocalGet(new_an_loc));
                        self.f.instruction(&W::LocalSet(self.regs.a(an)));
                    }
                    true
                }
            }
        }
    }

    fn emit_rmw_unary(&mut self, is_neg: bool, size: Size, dst: WasmEa, pc: u32) -> bool {
        match dst {
            WasmEa::DataReg(r) => {
                self.f.instruction(&W::LocalGet(self.regs.d(r)));
                self.emit_mask_size(size);
                self.f.instruction(&W::LocalSet(L_SRC));
                if is_neg {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_DST));
                    self.emit_alu_compute_and_flags(AluKind::Sub, size, L_DST, L_SRC, L_RES);
                } else {
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32Const(-1));
                    self.f.instruction(&W::I32Xor);
                    self.emit_mask_size(size);
                    self.f.instruction(&W::LocalSet(L_RES));
                    self.emit_set_logic_flags_const_or_local(L_RES, size);
                }
                self.emit_write_data_reg_sized(r, size, L_RES);
                false
            }
            _ => {
                let staged = self.emit_stage_ea(dst, size);
                self.emit_mem_read(L_EA, size, pc, L_SRC, None);
                if is_neg {
                    self.f.instruction(&W::I32Const(0));
                    self.f.instruction(&W::LocalSet(L_DST));
                    self.emit_alu_compute_value_only(AluKind::Sub, size, L_DST, L_SRC, L_RES);
                    self.emit_mem_write(L_EA, size, L_RES, pc, None, false);
                    self.emit_alu_set_flags_from_operands(AluKind::Sub, size, L_DST, L_SRC, L_RES);
                } else {
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32Const(-1));
                    self.f.instruction(&W::I32Xor);
                    self.emit_mask_size(size);
                    self.f.instruction(&W::LocalSet(L_RES));
                    self.emit_mem_write(L_EA, size, L_RES, pc, None, false);
                    self.emit_set_logic_flags_const_or_local(L_RES, size);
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
        pc: u32,
        out_local: u32,
        restore_an: Option<u8>,
    ) {
        let bytes = size.bytes();
        // Masked guest address in L_T0
        self.f.instruction(&W::LocalGet(addr_local));
        self.f.instruction(&W::LocalGet(L_ADDR_MASK));
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::LocalSet(L_T0));

        // 68000 odd-address alignment check for Word/Long -> bail before mutating state.
        if size != Size::Byte {
            self.f.instruction(&W::LocalGet(L_PRE_020));
            self.f.instruction(&W::LocalGet(L_T0));
            self.f.instruction(&W::I32Const(1));
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::If(BlockType::Empty));
            self.depth += 1;
            if let Some(an) = restore_an {
                self.f.instruction(&W::LocalGet(L_T3));
                self.f.instruction(&W::LocalSet(self.regs.a(an)));
            }
            self.emit_bail_at(pc);
            self.f.instruction(&W::End);
            self.depth -= 1;
        }

        // Direct RAM fast path: L_T1 = L_T0 - ram_base; if ram_len >= bytes && L_T1 <= ram_len - bytes
        self.f.instruction(&W::LocalGet(L_T0));
        self.f.instruction(&W::LocalGet(L_RAM_BASE));
        self.f.instruction(&W::I32Sub);
        self.f.instruction(&W::LocalSet(L_T1));

        self.f.instruction(&W::LocalGet(L_RAM_LEN));
        self.f.instruction(&W::I32Const(bytes as i32));
        self.f.instruction(&W::I32GeU);
        self.f.instruction(&W::LocalGet(L_T1));
        self.f.instruction(&W::LocalGet(L_RAM_LEN));
        self.f.instruction(&W::I32Const(bytes as i32));
        self.f.instruction(&W::I32Sub);
        self.f.instruction(&W::I32LeU);
        self.f.instruction(&W::I32And);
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
        self.emit_bail_at(pc);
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
    /// bails cleanly at `pc` (restoring `restore_an`) so the interpreter handles
    /// `begin_memory_copy` / `end_memory_copy` without bypassing callbacks.
    fn emit_mem_write(
        &mut self,
        addr_local: u32,
        size: Size,
        val_local: u32,
        pc: u32,
        restore_an: Option<u8>,
        bail_on_slow: bool,
    ) {
        let bytes = size.bytes();
        self.f.instruction(&W::I32Const(0));
        self.f.instruction(&W::LocalSet(L_CHECK_STORE));

        // Masked guest address in L_T0
        self.f.instruction(&W::LocalGet(addr_local));
        self.f.instruction(&W::LocalGet(L_ADDR_MASK));
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::LocalSet(L_T0));

        // 68000 odd-address alignment check for Word/Long -> bail before mutating state.
        if size != Size::Byte {
            self.f.instruction(&W::LocalGet(L_PRE_020));
            self.f.instruction(&W::LocalGet(L_T0));
            self.f.instruction(&W::I32Const(1));
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::I32And);
            self.f.instruction(&W::If(BlockType::Empty));
            self.depth += 1;
            if let Some(an) = restore_an {
                self.f.instruction(&W::LocalGet(L_T3));
                self.f.instruction(&W::LocalSet(self.regs.a(an)));
            }
            self.emit_bail_at(pc);
            self.f.instruction(&W::End);
            self.depth -= 1;
        }

        // L_T1 = L_T0 - ram_base
        self.f.instruction(&W::LocalGet(L_T0));
        self.f.instruction(&W::LocalGet(L_RAM_BASE));
        self.f.instruction(&W::I32Sub);
        self.f.instruction(&W::LocalSet(L_T1));

        // L_T2 = can_direct_store:
        //   ram_readonly == 0 && ram_len >= bytes && L_T1 <= ram_len - bytes
        self.f.instruction(&W::LocalGet(L_RAM_RO));
        self.f.instruction(&W::I32Eqz);
        self.f.instruction(&W::LocalGet(L_RAM_LEN));
        self.f.instruction(&W::I32Const(bytes as i32));
        self.f.instruction(&W::I32GeU);
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::LocalGet(L_T1));
        self.f.instruction(&W::LocalGet(L_RAM_LEN));
        self.f.instruction(&W::I32Const(bytes as i32));
        self.f.instruction(&W::I32Sub);
        self.f.instruction(&W::I32LeU);
        self.f.instruction(&W::I32And);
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
            // bail cleanly at `pc` (restoring any staged `src` An) so the
            // interpreter executes the single bus read + copy notifications.
            if let Some(an) = restore_an {
                self.f.instruction(&W::LocalGet(L_T3));
                self.f.instruction(&W::LocalSet(self.regs.a(an)));
            }
            self.emit_bail_at(pc);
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
            self.emit_bail_at(pc);
            self.f.instruction(&W::End);
            self.depth -= 1;
        }
        self.f.instruction(&W::End);
        self.depth -= 1;

        // Without page tracking, a store overlaps a block iff its start is
        // in [block_start - (width - 1), block_end). Mask the distance so
        // this also covers stores and blocks straddling the address wrap.
        self.f.instruction(&W::LocalGet(L_EPOCH_NZ));
        self.f.instruction(&W::I32Eqz);
        self.f.instruction(&W::If(BlockType::Empty));
        self.f.instruction(&W::I32Const(0));
        for block in &self.region.blocks {
            let extra = bytes - 1;
            self.f.instruction(&W::LocalGet(addr_local));
            self.f
                .instruction(&W::I32Const(block.start_pc.wrapping_sub(extra) as i32));
            self.f.instruction(&W::I32Sub);
            self.f.instruction(&W::LocalGet(L_ADDR_MASK));
            self.f.instruction(&W::I32And);
            self.f
                .instruction(&W::I32Const((block.code_bytes.len() as u32 + extra) as i32));
            self.f.instruction(&W::I32LtU);
            self.f.instruction(&W::I32Or);
        }
        self.f.instruction(&W::LocalSet(L_CHECK_STORE));
        self.f.instruction(&W::End);
    }

    /// Byte-swap the low 16 bits of the `i32` on top of stack (uses `L_T1`? No — uses stack + `L_T2`? Let's keep `L_T2` untouched or use `L_T3`? Careful: `L_T3` holds saved `An` during `MOVE`!).
    /// Actually `L_T1` is free right after `ram_ptr + L_T1` is pushed! So `L_T1` is always safe for `bswap`.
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
        // ((x >> 24) & 0xFF) | ((x >> 8) & 0xFF00) | ((x << 8) & 0xFF0000) | (x << 24)
        self.f.instruction(&W::LocalTee(L_T1));
        self.f.instruction(&W::I32Const(24));
        self.f.instruction(&W::I32ShrU);
        self.f.instruction(&W::LocalGet(L_T1));
        self.f.instruction(&W::I32Const(8));
        self.f.instruction(&W::I32ShrU);
        self.f.instruction(&W::I32Const(0xFF00));
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::I32Or);
        self.f.instruction(&W::LocalGet(L_T1));
        self.f.instruction(&W::I32Const(8));
        self.f.instruction(&W::I32Shl);
        self.f.instruction(&W::I32Const(0x00FF_0000));
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::I32Or);
        self.f.instruction(&W::LocalGet(L_T1));
        self.f.instruction(&W::I32Const(24));
        self.f.instruction(&W::I32Shl);
        self.f.instruction(&W::I32Or);
    }

    /// Set `N` and `not_Z` from `val_local` (masked to `size`), clear `V` and `C`, leave `X` untouched.
    fn emit_set_logic_flags_const_or_local(&mut self, val_local: u32, size: Size) {
        self.emit_set_nz(val_local, size);
        self.f.instruction(&W::I32Const(0));
        self.f.instruction(&W::LocalSet(L_V));
        self.f.instruction(&W::I32Const(0));
        self.f.instruction(&W::LocalSet(L_C));
    }

    /// Set `N` (`0` or `0x80`) and `not_Z` (`val & mask`) from `val_local`.
    fn emit_set_nz(&mut self, val_local: u32, size: Size) {
        self.f.instruction(&W::LocalGet(val_local));
        self.emit_mask_size(size);
        self.f.instruction(&W::LocalTee(L_NOT_Z));
        // N = ((val >> (bits - 1)) & 1) << 7 = (val & msb) != 0 ? 0x80 : 0
        self.f.instruction(&W::I32Const(size.msb_mask() as i32));
        self.f.instruction(&W::I32And);
        self.f.instruction(&W::I32Const(0));
        self.f.instruction(&W::I32Ne);
        self.f.instruction(&W::I32Const(7));
        self.f.instruction(&W::I32Shl);
        self.f.instruction(&W::LocalSet(L_N));
    }

    fn emit_alu_compute_value_only(
        &mut self,
        kind: AluKind,
        size: Size,
        dst_local: u32,
        src_local: u32,
        out_local: u32,
    ) {
        self.f.instruction(&W::LocalGet(dst_local));
        self.emit_mask_size(size);
        self.f.instruction(&W::LocalGet(src_local));
        self.emit_mask_size(size);
        match kind {
            AluKind::Add => self.f.instruction(&W::I32Add),
            AluKind::Sub | AluKind::Cmp => self.f.instruction(&W::I32Sub),
            AluKind::And => self.f.instruction(&W::I32And),
            AluKind::Or => self.f.instruction(&W::I32Or),
            AluKind::Eor => self.f.instruction(&W::I32Xor),
        };
        self.emit_mask_size(size);
        self.f.instruction(&W::LocalSet(out_local));
    }

    fn emit_alu_set_flags_from_operands(
        &mut self,
        kind: AluKind,
        size: Size,
        dst_local: u32,
        src_local: u32,
        res_local: u32,
    ) {
        match kind {
            AluKind::And | AluKind::Or | AluKind::Eor => {
                self.emit_set_logic_flags_const_or_local(res_local, size);
            }
            AluKind::Add => {
                let bits = size.bits() as i64;
                let mask = size.mask() as i64;
                // L_T64_A = u64(dst & mask), L_T64_B = u64(src & mask)
                self.f.instruction(&W::LocalGet(dst_local));
                self.emit_mask_size(size);
                self.f.instruction(&W::I64ExtendI32U);
                self.f.instruction(&W::LocalTee(L_T64_A));
                self.f.instruction(&W::LocalGet(src_local));
                self.emit_mask_size(size);
                self.f.instruction(&W::I64ExtendI32U);
                self.f.instruction(&W::LocalTee(L_T64_B));
                self.f.instruction(&W::I64Add);
                self.f.instruction(&W::LocalTee(L_T64_R));
                // C = X = ((r >> bits) & 1) << 8
                self.f.instruction(&W::I64Const(bits));
                self.f.instruction(&W::I64ShrU);
                self.f.instruction(&W::I32WrapI64);
                self.f.instruction(&W::I32Const(8));
                self.f.instruction(&W::I32Shl);
                self.f.instruction(&W::LocalTee(L_C));
                self.f.instruction(&W::LocalSet(L_X));

                // V = (((d ^ r) & (s ^ r)) >> (bits - 1) & 1) << 7
                let _ = mask;
                self.f.instruction(&W::LocalGet(L_T64_A));
                self.f.instruction(&W::LocalGet(L_T64_R));
                self.f.instruction(&W::I64Xor);
                self.f.instruction(&W::LocalGet(L_T64_B));
                self.f.instruction(&W::LocalGet(L_T64_R));
                self.f.instruction(&W::I64Xor);
                self.f.instruction(&W::I64And);
                self.f.instruction(&W::I64Const(bits - 1));
                self.f.instruction(&W::I64ShrU);
                self.f.instruction(&W::I64Const(1));
                self.f.instruction(&W::I64And);
                self.f.instruction(&W::I32WrapI64);
                self.f.instruction(&W::I32Const(7));
                self.f.instruction(&W::I32Shl);
                self.f.instruction(&W::LocalSet(L_V));

                self.emit_set_nz(res_local, size);
            }
            AluKind::Sub | AluKind::Cmp => {
                let bits = size.bits() as i64;
                // d = dst & mask, s = src & mask, r = d - s (in i64)
                self.f.instruction(&W::LocalGet(dst_local));
                self.emit_mask_size(size);
                self.f.instruction(&W::I64ExtendI32U);
                self.f.instruction(&W::LocalTee(L_T64_A));
                self.f.instruction(&W::LocalGet(src_local));
                self.emit_mask_size(size);
                self.f.instruction(&W::I64ExtendI32U);
                self.f.instruction(&W::LocalTee(L_T64_B));
                self.f.instruction(&W::I64Sub);
                self.f.instruction(&W::LocalSet(L_T64_R));

                // Borrow: d < s -> C = 0x100 (and X = C for SUB, unchanged for CMP)
                self.f.instruction(&W::LocalGet(L_T64_A));
                self.f.instruction(&W::LocalGet(L_T64_B));
                self.f.instruction(&W::I64LtU);
                self.f.instruction(&W::I32Const(8));
                self.f.instruction(&W::I32Shl);
                if kind == AluKind::Sub {
                    self.f.instruction(&W::LocalTee(L_C));
                    self.f.instruction(&W::LocalSet(L_X));
                } else {
                    self.f.instruction(&W::LocalSet(L_C));
                }

                // V = (((d ^ s) & (d ^ r)) >> (bits - 1) & 1) << 7
                self.f.instruction(&W::LocalGet(L_T64_A));
                self.f.instruction(&W::LocalGet(L_T64_B));
                self.f.instruction(&W::I64Xor);
                self.f.instruction(&W::LocalGet(L_T64_A));
                self.f.instruction(&W::LocalGet(L_T64_R));
                self.f.instruction(&W::I64Xor);
                self.f.instruction(&W::I64And);
                self.f.instruction(&W::I64Const(bits - 1));
                self.f.instruction(&W::I64ShrU);
                self.f.instruction(&W::I64Const(1));
                self.f.instruction(&W::I64And);
                self.f.instruction(&W::I32WrapI64);
                self.f.instruction(&W::I32Const(7));
                self.f.instruction(&W::I32Shl);
                self.f.instruction(&W::LocalSet(L_V));

                self.emit_set_nz(res_local, size);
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
    ) {
        self.emit_alu_compute_value_only(kind, size, dst_local, src_local, res_local);
        self.emit_alu_set_flags_from_operands(kind, size, dst_local, src_local, res_local);
    }

    fn emit_shift_reg(
        &mut self,
        kind: ShiftKind,
        size: Size,
        count_is_reg: bool,
        count_or_reg: u8,
        dst: u8,
    ) {
        let bits = size.bits() as i32;
        let mask = size.mask() as i32;

        // L_SRC = D[dst] & mask
        self.f.instruction(&W::LocalGet(self.regs.d(dst)));
        self.emit_mask_size(size);
        self.f.instruction(&W::LocalSet(L_SRC));

        // L_T0 = shift count (mod 64 for register, 1..=8 for immediate)
        if count_is_reg {
            self.f.instruction(&W::LocalGet(self.regs.d(count_or_reg)));
            self.f.instruction(&W::I32Const(63));
            self.f.instruction(&W::I32And);
        } else {
            self.f.instruction(&W::I32Const(count_or_reg as i32));
        }
        self.f.instruction(&W::LocalSet(L_T0));

        // If count == 0: C=0, V=0, N/Z from L_SRC, X unchanged, value unchanged.
        self.f.instruction(&W::LocalGet(L_T0));
        self.f.instruction(&W::I32Eqz);
        self.f.instruction(&W::If(BlockType::Empty));
        self.depth += 1;
        self.emit_set_logic_flags_const_or_local(L_SRC, size);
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
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_C));
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_X));
                self.f.instruction(&W::Else);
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
                self.f.instruction(&W::LocalTee(L_C));
                self.f.instruction(&W::LocalSet(L_X));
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

                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_V));
                self.emit_set_nz(L_RES, size);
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
                self.f.instruction(&W::LocalTee(L_C));
                self.f.instruction(&W::LocalSet(L_X));
                // V = (src != 0) ? 0x80 : 0
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::I32Ne);
                self.f.instruction(&W::I32Const(7));
                self.f.instruction(&W::I32Shl);
                self.f.instruction(&W::LocalSet(L_V));
                self.f.instruction(&W::Else);
                // 1 <= cnt < bits
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::I32Const(bits));
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::I32Sub);
                self.f.instruction(&W::I32ShrU);
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::I32Const(8));
                self.f.instruction(&W::I32Shl);
                self.f.instruction(&W::LocalTee(L_C));
                self.f.instruction(&W::LocalSet(L_X));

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

                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::I32Shl);
                self.emit_mask_size(size);
                self.f.instruction(&W::LocalSet(L_RES));
                self.f.instruction(&W::End);
                self.depth -= 1;

                self.emit_set_nz(L_RES, size);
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
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_C));
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_X));
                self.f.instruction(&W::Else);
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
                self.f.instruction(&W::LocalTee(L_C));
                self.f.instruction(&W::LocalSet(L_X));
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

                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_V));
                self.emit_set_nz(L_RES, size);
                self.emit_write_data_reg_sized(dst, size, L_RES);
            }

            ShiftKind::Asr => {
                // Sign-extend L_SRC to 32-bit in L_T1
                self.f.instruction(&W::LocalGet(L_SRC));
                match size {
                    Size::Byte => self.f.instruction(&W::I32Extend8S),
                    Size::Word => self.f.instruction(&W::I32Extend16S),
                    Size::Long => self.f.instruction(&W::Nop),
                };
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
                self.f.instruction(&W::LocalGet(L_T1));
                self.f.instruction(&W::I32Const(31));
                self.f.instruction(&W::I32ShrU);
                self.f.instruction(&W::I32Const(8));
                self.f.instruction(&W::I32Shl);
                self.f.instruction(&W::LocalTee(L_C));
                self.f.instruction(&W::LocalSet(L_X));
                self.f.instruction(&W::Else);
                // 1 <= cnt < bits
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32Sub);
                self.f.instruction(&W::I32ShrU);
                self.f.instruction(&W::I32Const(1));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::I32Const(8));
                self.f.instruction(&W::I32Shl);
                self.f.instruction(&W::LocalTee(L_C));
                self.f.instruction(&W::LocalSet(L_X));
                self.f.instruction(&W::LocalGet(L_T1));
                self.f.instruction(&W::LocalGet(L_T0));
                self.f.instruction(&W::I32ShrS);
                self.emit_mask_size(size);
                self.f.instruction(&W::LocalSet(L_RES));
                self.f.instruction(&W::End);
                self.depth -= 1;

                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_V));
                self.emit_set_nz(L_RES, size);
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
                self.f.instruction(&W::End);
                self.depth -= 1;

                // ROL sets C from bit 0 of res; ROR sets C from MSB of res; X unchanged, V = 0.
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
                self.f.instruction(&W::I32Const(0));
                self.f.instruction(&W::LocalSet(L_V));
                self.emit_set_nz(L_RES, size);
                self.emit_write_data_reg_sized(dst, size, L_RES);
            }
        }

        self.f.instruction(&W::End);
        self.depth -= 1;
    }

    fn emit_bit_op(
        &mut self,
        kind: BitKind,
        bit_is_reg: bool,
        bit_src: u8,
        dst: WasmEa,
        pc: u32,
    ) -> bool {
        // Compute bit mask in L_SRC: (1 << (bit_num & (31 for Dn, 7 for mem)))
        let bit_mask_mod = if matches!(dst, WasmEa::DataReg(_)) {
            31
        } else {
            7
        };
        self.f.instruction(&W::I32Const(1));
        if bit_is_reg {
            self.f.instruction(&W::LocalGet(self.regs.d(bit_src)));
            self.f.instruction(&W::I32Const(bit_mask_mod));
            self.f.instruction(&W::I32And);
        } else {
            self.f
                .instruction(&W::I32Const((bit_src as i32) & bit_mask_mod));
        }
        self.f.instruction(&W::I32Shl);
        self.f.instruction(&W::LocalSet(L_SRC));

        match dst {
            WasmEa::DataReg(r) => {
                let dloc = self.regs.d(r);
                self.f.instruction(&W::LocalGet(dloc));
                self.f.instruction(&W::LocalGet(L_SRC));
                self.f.instruction(&W::I32And);
                self.f.instruction(&W::LocalSet(L_NOT_Z));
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
                self.emit_mem_read(L_EA, Size::Byte, pc, L_DST, None);
                if kind == BitKind::Btst {
                    self.f.instruction(&W::LocalGet(L_DST));
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::LocalSet(L_NOT_Z));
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
                    self.emit_mem_write(L_EA, Size::Byte, L_RES, pc, None, false);
                    self.f.instruction(&W::LocalGet(L_DST));
                    self.f.instruction(&W::LocalGet(L_SRC));
                    self.f.instruction(&W::I32And);
                    self.f.instruction(&W::LocalSet(L_NOT_Z));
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
