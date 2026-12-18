//! Multi-block 68k cyclic region decoder for the WebAssembly JIT backend.
//!
//! Performs a bounded multi-successor BFS from a hot `entry_pc`, decoding
//! straight-line ALU, move, shift, bit, and memory instructions plus internal
//! branches (`BRA`, `Bcc`, `DBcc`) so diamond `if`/`else` bodies inside hot
//! loops fold into a single WebAssembly module. Acyclic fragments are declined
//! so async compilation effort stays focused on looping hot spots.

use std::collections::{BTreeMap, VecDeque};

use crate::core::memory::AddressBus;
use crate::core::op_cache::is_pre_68020;
use crate::core::types::{CpuType, Size};

use super::abi::WASM_PAGE_SHIFT;

/// Maximum number of basic blocks included in a single compiled Wasm region.
pub const MAX_REGION_BLOCKS: usize = 32;

/// Maximum total 68k instructions across all blocks in a single Wasm region.
pub const MAX_REGION_INSNS: usize = 256;

/// Maximum instructions decoded inside a single basic block before closing it.
const MAX_BLOCK_INSNS: usize = 96;

/// Decoded 68k effective address supported by the Wasm emitter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmEa {
    /// Data register direct (`Dn`, `0..8`).
    DataReg(u8),
    /// Address register direct (`An`, `0..8`).
    AddrReg(u8),
    /// Address register indirect `(An)`.
    AddrInd(u8),
    /// Address register indirect with postincrement `(An)+`.
    PostInc(u8),
    /// Address register indirect with predecrement `-(An)`.
    PreDec(u8),
    /// Address register indirect with 16-bit displacement `(d16, An)`.
    Disp16 {
        /// Address register (`0..8`).
        reg: u8,
        /// Signed 16-bit byte displacement.
        disp: i16,
    },
    /// Address register indirect with 8-bit displacement and index `(d8, An, Xn.W/L*scale)`.
    Index8 {
        /// Base address register (`0..8`).
        reg: u8,
        /// Index register (`0..16`: `0..8` = `D0..D7`, `8..16` = `A0..A7`).
        idx_dar: u8,
        /// `true` for `.L` (32-bit index), `false` for `.W` (sign-extended 16-bit).
        idx_long: bool,
        /// Shift scale (`0..=3`, always `0` on pre-68020 CPUs).
        scale: u8,
        /// Signed 8-bit byte displacement.
        disp: i8,
    },
    /// Absolute short address `(xxx).W` (sign-extended to 32-bit).
    AbsWord(i16),
    /// Absolute long address `(xxx).L`.
    AbsLong(u32),
    /// PC-relative with 16-bit displacement `(d16, PC)`.
    PcDisp16 {
        /// Effective target address (`ext_pc.wrapping_add(disp as i32 as u32)`).
        addr: u32,
    },
    /// PC-relative with 8-bit displacement and index `(d8, PC, Xn.W/L*scale)`.
    PcIndex8 {
        /// Base PC (`ext_pc`).
        base_pc: u32,
        /// Index register (`0..16`).
        idx_dar: u8,
        /// `true` for `.L`, `false` for `.W`.
        idx_long: bool,
        /// Shift scale (`0..=3`).
        scale: u8,
        /// Signed 8-bit displacement.
        disp: i8,
    },
    /// Immediate operand value (`#imm`).
    Immediate(u32),
}

impl WasmEa {
    /// Returns `true` if this effective address reads or writes guest memory
    /// (as opposed to a register or immediate operand).
    pub fn is_memory(self) -> bool {
        !matches!(
            self,
            WasmEa::DataReg(_) | WasmEa::AddrReg(_) | WasmEa::Immediate(_)
        )
    }
}

/// Binary ALU operation kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AluKind {
    /// `ADD` / `ADDI` (updates `X N Z V C`).
    Add,
    /// `SUB` / `SUBI` (updates `X N Z V C`).
    Sub,
    /// `AND` / `ANDI` (updates `N Z`, clears `V C`).
    And,
    /// `OR` / `ORI` (updates `N Z`, clears `V C`).
    Or,
    /// `EOR` / `EORI` (updates `N Z`, clears `V C`).
    Eor,
    /// `CMP` / `CMPI` (updates `N Z V C`, preserves `X`).
    Cmp,
}

/// Address-register binary operation kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddrAluKind {
    /// `ADDA` (32-bit result, no CCR update).
    Adda,
    /// `SUBA` (32-bit result, no CCR update).
    Suba,
    /// `CMPA` (32-bit compare, updates `N Z V C`, preserves `X`).
    Cmpa,
}

/// Unary ALU operation kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryKind {
    /// `CLR` (writes `0`, sets `Z`, clears `N V C`).
    Clr,
    /// `NEG` (`0 - x`, updates `X N Z V C`).
    Neg,
    /// `NEGX` (`0 - x - X`, updates `X N V C`, clears `Z` if non-zero).
    Negx,
    /// `NOT` (`!x`, updates `N Z`, clears `V C`).
    Not,
    /// `TST` (reads `x`, updates `N Z`, clears `V C`).
    Tst,
}

/// Register/memory shift/rotate kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShiftKind {
    /// Arithmetic shift left (`ASL`).
    Asl,
    /// Arithmetic shift right (`ASR`).
    Asr,
    /// Logical shift left (`LSL`).
    Lsl,
    /// Logical shift right (`LSR`).
    Lsr,
    /// Rotate left through extend (`ROXL`).
    Roxl,
    /// Rotate right through extend (`ROXR`).
    Roxr,
    /// Rotate left (`ROL`).
    Rol,
    /// Rotate right (`ROR`).
    Ror,
}

/// Bit manipulation operation kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitKind {
    /// Test bit (`BTST`).
    Btst,
    /// Test and invert bit (`BCHG`).
    Bchg,
    /// Test and clear bit (`BCLR`).
    Bclr,
    /// Test and set bit (`BSET`).
    Bset,
}

/// Non-terminating decoded 68k instruction inside a [`WasmBlock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmOp {
    /// `NOP`.
    Nop,
    /// `MOVEQ #imm8, Dn`.
    Moveq {
        /// Destination data register (`0..8`).
        dst: u8,
        /// Sign-extended 8-bit immediate.
        imm: i8,
    },
    /// `MOVE.<size> <src>, <dst>`.
    Move {
        /// Operand size.
        size: Size,
        /// Source effective address.
        src: WasmEa,
        /// Destination effective address.
        dst: WasmEa,
    },
    /// `MOVEA.<W|L> <src>, An`.
    Movea {
        /// Word (sign-extended) or Long.
        size: Size,
        /// Source effective address.
        src: WasmEa,
        /// Destination address register (`0..8`).
        dst: u8,
    },
    /// `LEA <src>, An`.
    Lea {
        /// Control addressing mode source.
        src: WasmEa,
        /// Destination address register (`0..8`).
        dst: u8,
    },
    /// `ADDQ` / `SUBQ`.
    AddqSubq {
        /// `true` for `SUBQ`, `false` for `ADDQ`.
        is_sub: bool,
        /// Operand size.
        size: Size,
        /// Immediate in `1..=8`.
        imm: u32,
        /// Destination effective address.
        dst: WasmEa,
    },
    /// Binary ALU `<ea> -> Dn` (`ADD`, `SUB`, `AND`, `OR`, `CMP`).
    AluToReg {
        /// Operation kind.
        kind: AluKind,
        /// Operand size.
        size: Size,
        /// Source effective address.
        src: WasmEa,
        /// Destination data register (`0..8`).
        dst: u8,
    },
    /// Binary ALU `Dn -> <ea>` (`ADD`, `SUB`, `AND`, `OR`, `EOR`).
    AluToMem {
        /// Operation kind.
        kind: AluKind,
        /// Operand size.
        size: Size,
        /// Source data register (`0..8`).
        src_reg: u8,
        /// Destination effective address.
        dst: WasmEa,
    },
    /// Address-register binary ALU (`ADDA`, `SUBA`, `CMPA`).
    AluAddr {
        /// Operation kind.
        kind: AddrAluKind,
        /// Word (sign-extended) or Long.
        size: Size,
        /// Source effective address.
        src: WasmEa,
        /// Destination address register (`0..8`).
        dst: u8,
    },
    /// Immediate binary ALU (`ADDI`, `SUBI`, `ANDI`, `ORI`, `EORI`, `CMPI`).
    AluImm {
        /// Operation kind.
        kind: AluKind,
        /// Operand size.
        size: Size,
        /// Immediate operand (masked to `size`).
        imm: u32,
        /// Destination effective address.
        dst: WasmEa,
    },
    /// Unary operation (`CLR`, `NEG`, `NOT`, `TST`).
    Unary {
        /// Operation kind.
        kind: UnaryKind,
        /// Operand size.
        size: Size,
        /// Target effective address.
        dst: WasmEa,
    },
    /// `SWAP Dn`.
    Swap {
        /// Data register (`0..8`).
        reg: u8,
    },
    /// `EXT.W Dn` (`to_long == false`) or `EXT.L Dn` (`to_long == true`).
    Ext {
        /// Data register (`0..8`).
        reg: u8,
        /// `false` for `EXT.W`, `true` for `EXT.L`.
        to_long: bool,
    },
    /// `EXTB.L Dn` (68020+ sign-extend byte to long).
    Extb {
        /// Data register (`0..8`).
        reg: u8,
    },
    /// `EXG Rx, Ry` (`rx`, `ry` in `0..16`).
    Exg {
        /// First register index (`0..16`).
        rx: u8,
        /// Second register index (`0..16`).
        ry: u8,
    },
    /// `MULU.W` / `MULS.W <src>, Dn`.
    MulWord {
        /// `true` for `MULS.W`, `false` for `MULU.W`.
        signed: bool,
        /// Source effective address.
        src: WasmEa,
        /// Destination data register (`0..8`).
        dst: u8,
    },
    /// `DIVU.W` / `DIVS.W <src>, Dn` (bails cleanly on divide-by-zero or overflow).
    DivWord {
        /// `true` for `DIVS.W`, `false` for `DIVU.W`.
        signed: bool,
        /// Source effective address.
        src: WasmEa,
        /// Destination data register (`0..8`).
        dst: u8,
    },
    /// `MULU.L` / `MULS.L <src>, [Dh:]Dl` (68020+).
    MulLong {
        /// `true` for `MULS.L`, `false` for `MULU.L`.
        signed: bool,
        /// `true` for 64-bit product (`Dh:Dl`), `false` for 32-bit product (`Dl`).
        wide: bool,
        /// Source effective address.
        src: WasmEa,
        /// Low (primary) destination register (`0..8`).
        dl: u8,
        /// High destination register (`0..8`, used when `wide == true`).
        dh: u8,
    },
    /// `ADDX` / `SUBX` (register-to-register or predecrement memory-to-memory).
    AddxSubx {
        /// `true` for `SUBX`, `false` for `ADDX`.
        is_sub: bool,
        /// Operand size.
        size: Size,
        /// `true` for `-(Ay), -(Ax)`, `false` for `Dy, Dx`.
        is_mem: bool,
        /// Source register (`0..8`).
        src_reg: u8,
        /// Destination register (`0..8`).
        dst_reg: u8,
    },
    /// `CMPM.<size> (Ay)+, (Ax)+`.
    Cmpm {
        /// Operand size.
        size: Size,
        /// Source address register (`0..8`).
        src_an: u8,
        /// Destination address register (`0..8`).
        dst_an: u8,
    },
    /// Register shift/rotate (`ASL`/`ASR`/`LSL`/`LSR`/`ROXL`/`ROXR`/`ROL`/`ROR`).
    ShiftReg {
        /// Shift/rotate kind.
        kind: ShiftKind,
        /// Operand size.
        size: Size,
        /// `true` if `count_or_reg` names a data register `Dm`, `false` for immediate `1..=8`.
        count_is_reg: bool,
        /// Immediate count (`1..=8`) or count register (`0..8`).
        count_or_reg: u8,
        /// Destination data register (`0..8`).
        dst: u8,
    },
    /// 1-bit Word memory shift/rotate (`ASL`/`ASR`/`LSL`/`LSR`/`ROXL`/`ROXR`/`ROL`/`ROR <ea>`).
    ShiftMem {
        /// Shift/rotate kind.
        kind: ShiftKind,
        /// Memory-alterable target effective address.
        dst: WasmEa,
    },
    /// Bit test/change/clear/set (`BTST`/`BCHG`/`BCLR`/`BSET`).
    BitOp {
        /// Operation kind.
        kind: BitKind,
        /// `true` if `bit_src` names a data register `Dn`, `false` for static bit number.
        bit_is_reg: bool,
        /// Register index (`0..8`) or static bit number (`0..=255`).
        bit_src: u8,
        /// Target effective address.
        dst: WasmEa,
    },
    /// `Scc <ea>` (data-alterable byte target: `Dn` or memory).
    Scc {
        /// 68k condition code (`0..16`).
        cond: u8,
        /// Destination effective address.
        dst: WasmEa,
    },
    /// `PEA <ctrl_ea>` (push 32-bit effective address onto `-(A7)`).
    Pea {
        /// Control addressing mode source.
        src: WasmEa,
    },
    /// `LINK.W` / `LINK.L An, #disp` (`reg` in `0..7`).
    Link {
        /// Frame pointer address register (`0..7`).
        reg: u8,
        /// Signed byte displacement added to `A7`.
        disp: i32,
    },
    /// `UNLK An` (`reg` in `0..7`).
    Unlk {
        /// Frame pointer address register (`0..7`).
        reg: u8,
    },
    /// `MOVEM.W` / `MOVEM.L` (direct-RAM fast path with clean pre-mutation bail).
    Movem {
        /// `true` for memory-to-register, `false` for register-to-memory.
        to_reg: bool,
        /// `Size::Word` or `Size::Long`.
        size: Size,
        /// Effective address (`PreDec` / control-alterable for store; `PostInc` / control for load).
        ea: WasmEa,
        /// Raw 16-bit register list mask (non-zero).
        mask: u16,
    },
}

/// Decoded instruction paired with its guest PC, raw opcode word, and byte length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WasmInsn {
    /// Guest address of this instruction.
    pub pc: u32,
    /// First 16-bit opcode word (written into `state.ir` on commit).
    pub opcode: u16,
    /// Byte length (`2..=10`).
    pub len: u32,
    /// Decoded semantic operation.
    pub op: WasmOp,
}

/// Control-flow terminator of a [`WasmBlock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmTerm {
    /// Unconditional fallthrough (block hit max length or an unsupported instruction).
    Fallthrough {
        /// Next guest PC after the final instruction in `insns`.
        next_pc: u32,
    },
    /// Unconditional branch (`BRA.S`, `BRA.W`, `BRA.L`).
    Branch {
        /// PC of the branch instruction itself.
        pc: u32,
        /// Opcode word of the branch instruction.
        opcode: u16,
        /// Target guest PC.
        target_pc: u32,
    },
    /// Conditional branch (`Bcc.S`, `Bcc.W`, `Bcc.L`).
    CondBranch {
        /// PC of the `Bcc` instruction.
        pc: u32,
        /// Opcode word of the `Bcc` instruction.
        opcode: u16,
        /// 68k condition code (`2..16`).
        cond: u8,
        /// Branch-taken guest PC.
        target_pc: u32,
        /// Branch-not-taken guest PC.
        fallthrough_pc: u32,
    },
    /// Decrement-and-branch loop terminator (`DBcc Dn, disp16`).
    Dbcc {
        /// PC of the `DBcc` instruction.
        pc: u32,
        /// Opcode word of the `DBcc` instruction.
        opcode: u16,
        /// 68k condition code (`0..16`).
        cond: u8,
        /// Counter data register (`0..8`).
        reg: u8,
        /// Loop-taken guest PC.
        target_pc: u32,
        /// Loop-exit fallthrough guest PC.
        fallthrough_pc: u32,
    },
    /// Direct subroutine call (`BSR` or static-target `JSR`).
    Call {
        /// PC of the call instruction.
        pc: u32,
        /// Opcode word of the call instruction.
        opcode: u16,
        /// Static call target guest PC.
        target_pc: u32,
        /// Return guest PC pushed onto `-(A7)`.
        return_pc: u32,
    },
    /// Subroutine return (`RTS`), dispatching back into in-region call sites when matched.
    Rts {
        /// PC of the `RTS` instruction.
        pc: u32,
        /// Opcode word (`0x4E75`).
        opcode: u16,
    },
}

impl WasmTerm {
    /// Whether this terminator represents an actual 68k instruction that retires
    /// one budget unit (as opposed to an implicit fallthrough).
    pub fn retires_insn(&self) -> bool {
        !matches!(self, WasmTerm::Fallthrough { .. })
    }
}

/// A basic block inside a [`WasmRegion`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasmBlock {
    /// Entry guest PC of this block.
    pub start_pc: u32,
    /// Non-terminating instructions executed sequentially.
    pub insns: Vec<WasmInsn>,
    /// Block terminator.
    pub term: WasmTerm,
    /// Raw instruction bytes covering `[start_pc, end_pc)` for code validation.
    pub code_bytes: Vec<u8>,
}

impl WasmBlock {
    /// Total 68k instructions retired when this block executes through its terminator.
    pub fn retired_insns(&self) -> u32 {
        self.insns.len() as u32 + u32::from(self.term.retires_insn())
    }
}

/// A validated multi-block 68k CFG region ready for WebAssembly codegen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasmRegion {
    /// Guest PC of block 0 (the region entry point).
    pub entry_pc: u32,
    /// Target CPU family for which this region was decoded.
    pub cpu_type: CpuType,
    /// Address mask (`0x00FF_FFFF` for 68000, `0xFFFF_FFFF` for 68020+).
    pub address_mask: u32,
    /// Basic blocks in BFS discovery order (`blocks[0].start_pc == entry_pc`).
    pub blocks: Vec<WasmBlock>,
    /// Sorted, deduplicated 4 KiB code pages (`pc >> 12`) touched by `blocks`.
    pub code_pages: Vec<u32>,
    /// Whether any block edge forms an internal cycle within `blocks`.
    pub has_cycle: bool,
}

impl WasmRegion {
    /// Look up the block index for `pc` if `pc` is a block head in this region.
    pub fn block_index(&self, pc: u32) -> Option<usize> {
        self.blocks.iter().position(|b| b.start_pc == pc)
    }

    /// Returns `true` if `pc` equals the start PC of any instruction or
    /// terminator inside this region.
    pub fn contains_pc(&self, pc: u32) -> bool {
        for b in &self.blocks {
            for insn in &b.insns {
                if insn.pc == pc {
                    return true;
                }
            }
            match b.term {
                WasmTerm::Branch { pc: tpc, .. }
                | WasmTerm::CondBranch { pc: tpc, .. }
                | WasmTerm::Dbcc { pc: tpc, .. }
                | WasmTerm::Call { pc: tpc, .. }
                | WasmTerm::Rts { pc: tpc, .. }
                    if tpc == pc =>
                {
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    /// Number of 68k instructions retired by block 0 (the entry block).
    pub fn entry_len(&self) -> u32 {
        self.blocks.first().map_or(0, WasmBlock::retired_insns)
    }

    /// Returns `true` if any decoded code byte in this region overlaps the
    /// guest address range `[start, start.saturating_add(len))` (masked by
    /// `self.address_mask`).
    pub fn overlaps_range(&self, start: u32, len: u32) -> bool {
        if len == 0 {
            return false;
        }
        let r_start = start & self.address_mask;
        let r_end = u64::from(r_start) + u64::from(len);
        for b in &self.blocks {
            if b.code_bytes.is_empty() {
                continue;
            }
            let b_start = u64::from(b.start_pc & self.address_mask);
            let b_end = b_start + b.code_bytes.len() as u64;
            if u64::from(r_start) < b_end && r_end > b_start {
                return true;
            }
        }
        false
    }

    /// Exclusive maximum masked end address across all blocks in this region.
    pub fn code_max_end(&self) -> u64 {
        let mut max_end = 0u64;
        for b in &self.blocks {
            if b.code_bytes.is_empty() {
                continue;
            }
            let b_end = u64::from(b.start_pc & self.address_mask) + b.code_bytes.len() as u64;
            if b_end > max_end {
                max_end = b_end;
            }
        }
        max_end
    }

    /// Verify that all guest code bytes covered by this region still match
    /// `bus` verbatim.
    pub fn validate_code<B: AddressBus + ?Sized>(&self, bus: &mut B) -> bool {
        for b in &self.blocks {
            let mut pc = b.start_pc;
            for &chunk in b.code_bytes.as_chunks::<2>().0 {
                let expected = u16::from_be_bytes(chunk);
                if bus.read_immediate_word(pc & self.address_mask) != expected {
                    return false;
                }
                pc = pc.wrapping_add(2);
            }
        }
        true
    }
}

/// Cursor that reads big-endian instruction words from `bus` while recording
/// the exact raw bytes for subsequent code-version validation.
struct FetchCursor<'a, B: AddressBus + ?Sized> {
    bus: &'a mut B,
    mask: u32,
    pc: u32,
    bytes: Vec<u8>,
}

impl<'a, B: AddressBus + ?Sized> FetchCursor<'a, B> {
    fn new(bus: &'a mut B, mask: u32, start_pc: u32) -> Self {
        Self {
            bus,
            mask,
            pc: start_pc,
            bytes: Vec::with_capacity(32),
        }
    }

    fn read_word(&mut self) -> u16 {
        let w = self.bus.read_immediate_word(self.pc & self.mask);
        self.bytes.extend_from_slice(&w.to_be_bytes());
        self.pc = self.pc.wrapping_add(2);
        w
    }

    fn read_long(&mut self) -> u32 {
        let hi = self.read_word() as u32;
        let lo = self.read_word() as u32;
        (hi << 16) | lo
    }

    fn snapshot_len(&self) -> (u32, usize) {
        (self.pc, self.bytes.len())
    }

    fn restore(&mut self, snap: (u32, usize)) {
        self.pc = snap.0;
        self.bytes.truncate(snap.1);
    }
}

/// Decode an effective address from `mode` (`0..8`) and `reg` (`0..8`), reading
/// any extension words from `cur`.
fn decode_ea<B: AddressBus + ?Sized>(
    cur: &mut FetchCursor<'_, B>,
    mode: u8,
    reg: u8,
    size: Size,
    pre_020: bool,
) -> Option<WasmEa> {
    match mode {
        0 => Some(WasmEa::DataReg(reg)),
        1 => Some(WasmEa::AddrReg(reg)),
        2 => Some(WasmEa::AddrInd(reg)),
        3 => Some(WasmEa::PostInc(reg)),
        4 => Some(WasmEa::PreDec(reg)),
        5 => {
            let disp = cur.read_word() as i16;
            Some(WasmEa::Disp16 { reg, disp })
        }
        6 => {
            let ext = cur.read_word();
            // Brief extension word only (bit 8 == 0).
            if (ext & 0x0100) != 0 {
                return None;
            }
            let scale = ((ext >> 9) & 3) as u8;
            if pre_020 && scale != 0 {
                return None;
            }
            let idx_is_addr = (ext & 0x8000) != 0;
            let idx_reg = ((ext >> 12) & 7) as u8;
            let idx_dar = if idx_is_addr { 8 + idx_reg } else { idx_reg };
            let idx_long = (ext & 0x0800) != 0;
            let disp = (ext & 0x00FF) as i8;
            Some(WasmEa::Index8 {
                reg,
                idx_dar,
                idx_long,
                scale,
                disp,
            })
        }
        7 => match reg {
            0 => Some(WasmEa::AbsWord(cur.read_word() as i16)),
            1 => Some(WasmEa::AbsLong(cur.read_long())),
            2 => {
                let ext_pc = cur.pc;
                let disp = cur.read_word() as i16;
                Some(WasmEa::PcDisp16 {
                    addr: ext_pc.wrapping_add(disp as i32 as u32),
                })
            }
            3 => {
                let base_pc = cur.pc;
                let ext = cur.read_word();
                if (ext & 0x0100) != 0 {
                    return None;
                }
                let scale = ((ext >> 9) & 3) as u8;
                if pre_020 && scale != 0 {
                    return None;
                }
                let idx_is_addr = (ext & 0x8000) != 0;
                let idx_reg = ((ext >> 12) & 7) as u8;
                let idx_dar = if idx_is_addr { 8 + idx_reg } else { idx_reg };
                let idx_long = (ext & 0x0800) != 0;
                let disp = (ext & 0x00FF) as i8;
                Some(WasmEa::PcIndex8 {
                    base_pc,
                    idx_dar,
                    idx_long,
                    scale,
                    disp,
                })
            }
            4 => {
                let imm = match size {
                    Size::Byte => (cur.read_word() & 0x00FF) as u32,
                    Size::Word => cur.read_word() as u32,
                    Size::Long => cur.read_long(),
                };
                Some(WasmEa::Immediate(imm))
            }
            _ => None,
        },
        _ => None,
    }
}

fn is_data_ea(ea: WasmEa) -> bool {
    !matches!(ea, WasmEa::AddrReg(_))
}

fn is_data_alterable_ea(ea: WasmEa) -> bool {
    matches!(
        ea,
        WasmEa::DataReg(_)
            | WasmEa::AddrInd(_)
            | WasmEa::PostInc(_)
            | WasmEa::PreDec(_)
            | WasmEa::Disp16 { .. }
            | WasmEa::Index8 { .. }
            | WasmEa::AbsWord(_)
            | WasmEa::AbsLong(_)
    )
}

fn is_mem_alterable_ea(ea: WasmEa) -> bool {
    matches!(
        ea,
        WasmEa::AddrInd(_)
            | WasmEa::PostInc(_)
            | WasmEa::PreDec(_)
            | WasmEa::Disp16 { .. }
            | WasmEa::Index8 { .. }
            | WasmEa::AbsWord(_)
            | WasmEa::AbsLong(_)
    )
}

fn is_control_ea(ea: WasmEa) -> bool {
    matches!(
        ea,
        WasmEa::AddrInd(_)
            | WasmEa::Disp16 { .. }
            | WasmEa::Index8 { .. }
            | WasmEa::AbsWord(_)
            | WasmEa::AbsLong(_)
            | WasmEa::PcDisp16 { .. }
            | WasmEa::PcIndex8 { .. }
    )
}

fn is_control_alterable_ea(ea: WasmEa) -> bool {
    matches!(
        ea,
        WasmEa::AddrInd(_)
            | WasmEa::Disp16 { .. }
            | WasmEa::Index8 { .. }
            | WasmEa::AbsWord(_)
            | WasmEa::AbsLong(_)
    )
}

fn static_control_target(ea: WasmEa) -> Option<u32> {
    match ea {
        WasmEa::AbsWord(w) => Some(w as i32 as u32),
        WasmEa::AbsLong(l) => Some(l),
        WasmEa::PcDisp16 { addr } => Some(addr),
        _ => None,
    }
}

fn decode_std_size(bits: u16) -> Option<Size> {
    match bits & 3 {
        0 => Some(Size::Byte),
        1 => Some(Size::Word),
        2 => Some(Size::Long),
        _ => None,
    }
}

enum DecodedStep {
    Op(WasmOp),
    Term(WasmTerm),
}

fn decode_one<B: AddressBus + ?Sized>(
    cur: &mut FetchCursor<'_, B>,
    cpu_type: CpuType,
    pre_020: bool,
) -> Option<DecodedStep> {
    let insn_pc = cur.pc;
    let opcode = cur.read_word();

    if opcode == 0x4E71 {
        return Some(DecodedStep::Op(WasmOp::Nop));
    }
    if opcode == 0x4E75 {
        return Some(DecodedStep::Term(WasmTerm::Rts {
            pc: insn_pc,
            opcode,
        }));
    }

    let hi4 = opcode >> 12;
    match hi4 {
        // 0x0: Immediate ALU (ORI/ANDI/SUBI/ADDI/EORI/CMPI) & Bit Ops (BTST/BCHG/BCLR/BSET)
        0x0 => {
            let bit8 = (opcode & 0x0100) != 0;
            let ea_mode = ((opcode >> 3) & 7) as u8;
            let ea_reg = (opcode & 7) as u8;
            if bit8 {
                // Dynamic bit ops: 0000 rrr 1 kk mmm rrr (exclude MOVEP: ea_mode == 1)
                if ea_mode == 1 {
                    return None;
                }
                let bit_reg = ((opcode >> 9) & 7) as u8;
                let kind = match (opcode >> 6) & 3 {
                    0 => BitKind::Btst,
                    1 => BitKind::Bchg,
                    2 => BitKind::Bclr,
                    _ => BitKind::Bset,
                };
                let dst = decode_ea(cur, ea_mode, ea_reg, Size::Byte, pre_020)?;
                if matches!(dst, WasmEa::Immediate(_)) {
                    return None;
                }
                let ok = if kind == BitKind::Btst {
                    is_data_ea(dst)
                } else {
                    is_data_alterable_ea(dst)
                };
                if !ok {
                    return None;
                }
                return Some(DecodedStep::Op(WasmOp::BitOp {
                    kind,
                    bit_is_reg: true,
                    bit_src: bit_reg,
                    dst,
                }));
            }
            let group = (opcode >> 9) & 7;
            if group == 4 {
                // Static bit ops: 0000 1000 kk mmm rrr
                let kind = match (opcode >> 6) & 3 {
                    0 => BitKind::Btst,
                    1 => BitKind::Bchg,
                    2 => BitKind::Bclr,
                    _ => BitKind::Bset,
                };
                let bit_num = (cur.read_word() & 0x00FF) as u8;
                let dst = decode_ea(cur, ea_mode, ea_reg, Size::Byte, pre_020)?;
                if matches!(dst, WasmEa::Immediate(_)) {
                    return None;
                }
                let ok = if kind == BitKind::Btst {
                    is_data_ea(dst)
                } else {
                    is_data_alterable_ea(dst)
                };
                if !ok {
                    return None;
                }
                return Some(DecodedStep::Op(WasmOp::BitOp {
                    kind,
                    bit_is_reg: false,
                    bit_src: bit_num,
                    dst,
                }));
            }
            let kind = match group {
                0 => AluKind::Or,
                1 => AluKind::And,
                2 => AluKind::Sub,
                3 => AluKind::Add,
                5 => AluKind::Eor,
                6 => AluKind::Cmp,
                _ => return None,
            };
            let size = decode_std_size(opcode >> 6)?;
            // Reject CCR/SR immediate variants (`ea == 0x3C`).
            if (opcode & 0x3F) == 0x3C {
                return None;
            }
            let imm = match size {
                Size::Byte => (cur.read_word() & 0x00FF) as u32,
                Size::Word => cur.read_word() as u32,
                Size::Long => cur.read_long(),
            };
            let dst = decode_ea(cur, ea_mode, ea_reg, size, pre_020)?;
            let ok = is_data_alterable_ea(dst)
                || (kind == AluKind::Cmp
                    && !pre_020
                    && matches!(dst, WasmEa::PcDisp16 { .. } | WasmEa::PcIndex8 { .. }));
            if !ok {
                return None;
            }
            Some(DecodedStep::Op(WasmOp::AluImm {
                kind,
                size,
                imm,
                dst,
            }))
        }

        // 0x1, 0x2, 0x3: MOVE / MOVEA
        0x1..=0x3 => {
            let size = match hi4 {
                0x1 => Size::Byte,
                0x3 => Size::Word,
                _ => Size::Long,
            };
            let dst_reg = ((opcode >> 9) & 7) as u8;
            let dst_mode = ((opcode >> 6) & 7) as u8;
            let src_mode = ((opcode >> 3) & 7) as u8;
            let src_reg = (opcode & 7) as u8;

            if size == Size::Byte && src_mode == 1 {
                return None;
            }
            let src = decode_ea(cur, src_mode, src_reg, size, pre_020)?;
            if dst_mode == 1 {
                if size == Size::Byte {
                    return None;
                }
                return Some(DecodedStep::Op(WasmOp::Movea {
                    size,
                    src,
                    dst: dst_reg,
                }));
            }
            let dst = decode_ea(cur, dst_mode, dst_reg, size, pre_020)?;
            if !is_data_alterable_ea(dst) {
                return None;
            }
            Some(DecodedStep::Op(WasmOp::Move { size, src, dst }))
        }

        // 0x4: SWAP, PEA, EXT, EXTB, LINK, UNLK, MOVEM, MULL, JSR, JMP, LEA, NEGX, CLR, NEG, NOT, TST
        0x4 => {
            // SWAP Dn: 0100 1000 0100 0 rrr
            if (opcode & 0xFFF8) == 0x4840 {
                return Some(DecodedStep::Op(WasmOp::Swap {
                    reg: (opcode & 7) as u8,
                }));
            }
            // LINK.L An, #d32 (68020+): 0100 1000 0000 1 rrr
            if (opcode & 0xFFF8) == 0x4808 && !pre_020 {
                let reg = (opcode & 7) as u8;
                if reg == 7 {
                    return None;
                }
                let disp = cur.read_long() as i32;
                return Some(DecodedStep::Op(WasmOp::Link { reg, disp }));
            }
            // PEA <ctrl_ea>: 0100 1000 01 mmm rrr (ea_mode == 0 is SWAP, ea_mode == 1 is BKPT)
            if (opcode & 0xFFC0) == 0x4840 {
                let ea_mode = ((opcode >> 3) & 7) as u8;
                let ea_reg = (opcode & 7) as u8;
                let src = decode_ea(cur, ea_mode, ea_reg, Size::Long, pre_020)?;
                if !is_control_ea(src) {
                    return None;
                }
                return Some(DecodedStep::Op(WasmOp::Pea { src }));
            }
            // EXT.W Dn: 0100 1000 1000 0 rrr
            if (opcode & 0xFFF8) == 0x4880 {
                return Some(DecodedStep::Op(WasmOp::Ext {
                    reg: (opcode & 7) as u8,
                    to_long: false,
                }));
            }
            // EXT.L Dn: 0100 1000 1100 0 rrr
            if (opcode & 0xFFF8) == 0x48C0 {
                return Some(DecodedStep::Op(WasmOp::Ext {
                    reg: (opcode & 7) as u8,
                    to_long: true,
                }));
            }
            // EXTB.L Dn (68020+): 0100 1001 1100 0 rrr (must precede LEA since bit 8..6 == 111!)
            if (opcode & 0xFFF8) == 0x49C0 && !pre_020 {
                return Some(DecodedStep::Op(WasmOp::Extb {
                    reg: (opcode & 7) as u8,
                }));
            }
            // LINK.W An, #d16: 0100 1110 0101 0 rrr
            if (opcode & 0xFFF8) == 0x4E50 {
                let reg = (opcode & 7) as u8;
                if reg == 7 {
                    return None;
                }
                let disp = cur.read_word() as i16 as i32;
                return Some(DecodedStep::Op(WasmOp::Link { reg, disp }));
            }
            // UNLK An: 0100 1110 0101 1 rrr
            if (opcode & 0xFFF8) == 0x4E58 {
                let reg = (opcode & 7) as u8;
                if reg == 7 {
                    return None;
                }
                return Some(DecodedStep::Op(WasmOp::Unlk { reg }));
            }
            // JSR <ctrl_ea>: 0100 1110 10 mmm rrr (static targets only)
            if (opcode & 0xFFC0) == 0x4E80 {
                let ea_mode = ((opcode >> 3) & 7) as u8;
                let ea_reg = (opcode & 7) as u8;
                let src = decode_ea(cur, ea_mode, ea_reg, Size::Long, pre_020)?;
                let target_pc = static_control_target(src)?;
                if (target_pc & 1) != 0 {
                    return None;
                }
                return Some(DecodedStep::Term(WasmTerm::Call {
                    pc: insn_pc,
                    opcode,
                    target_pc,
                    return_pc: cur.pc,
                }));
            }
            // JMP <ctrl_ea>: 0100 1110 11 mmm rrr (static targets fold into Branch)
            if (opcode & 0xFFC0) == 0x4EC0 {
                let ea_mode = ((opcode >> 3) & 7) as u8;
                let ea_reg = (opcode & 7) as u8;
                let src = decode_ea(cur, ea_mode, ea_reg, Size::Long, pre_020)?;
                let target_pc = static_control_target(src)?;
                if (target_pc & 1) != 0 {
                    return None;
                }
                return Some(DecodedStep::Term(WasmTerm::Branch {
                    pc: insn_pc,
                    opcode,
                    target_pc,
                }));
            }
            // MULU.L / MULS.L (68020+): 0100 1100 00 mmm rrr
            if (opcode & 0xFFC0) == 0x4C00 && !pre_020 {
                let ext = cur.read_word();
                let signed = (ext & 0x0800) != 0;
                let wide = (ext & 0x0400) != 0;
                if wide && cpu_type == CpuType::M68060 {
                    return None;
                }
                let dl = ((ext >> 12) & 7) as u8;
                let dh = (ext & 7) as u8;
                let ea_mode = ((opcode >> 3) & 7) as u8;
                let ea_reg = (opcode & 7) as u8;
                let src = decode_ea(cur, ea_mode, ea_reg, Size::Long, pre_020)?;
                if !is_data_ea(src) {
                    return None;
                }
                return Some(DecodedStep::Op(WasmOp::MulLong {
                    signed,
                    wide,
                    src,
                    dl,
                    dh,
                }));
            }
            // MOVEM.W / MOVEM.L: 0100 1 d 00 1 s mmm rrr (after EXT.W/EXT.L!)
            if (opcode & 0xFB80) == 0x4880 {
                let to_reg = (opcode & 0x0400) != 0;
                if to_reg && pre_020 {
                    // 68000/68010 MOVEM mem->reg performs an extra discarded word read.
                    return None;
                }
                let size = if (opcode & 0x0040) != 0 {
                    Size::Long
                } else {
                    Size::Word
                };
                let ea_mode = ((opcode >> 3) & 7) as u8;
                let ea_reg = (opcode & 7) as u8;
                let mask = cur.read_word();
                if mask == 0 {
                    return None;
                }
                let ea = decode_ea(cur, ea_mode, ea_reg, size, pre_020)?;
                if to_reg {
                    if !matches!(ea, WasmEa::PostInc(_)) && !is_control_ea(ea) {
                        return None;
                    }
                } else if let WasmEa::PreDec(r) = ea {
                    // Decline self-in-mask predecrement (CPU-family dependent base_adjust).
                    if (mask & (1u16 << (7 - r))) != 0 {
                        return None;
                    }
                } else if !is_control_alterable_ea(ea) {
                    return None;
                }
                return Some(DecodedStep::Op(WasmOp::Movem {
                    to_reg,
                    size,
                    ea,
                    mask,
                }));
            }
            // LEA: 0100 rrr 111 mmm rrr
            if (opcode & 0x01C0) == 0x01C0 {
                let dst = ((opcode >> 9) & 7) as u8;
                let ea_mode = ((opcode >> 3) & 7) as u8;
                let ea_reg = (opcode & 7) as u8;
                let src = decode_ea(cur, ea_mode, ea_reg, Size::Long, pre_020)?;
                if !is_control_ea(src) {
                    return None;
                }
                return Some(DecodedStep::Op(WasmOp::Lea { src, dst }));
            }
            let kind = match opcode >> 8 {
                0x40 => UnaryKind::Negx,
                0x42 => UnaryKind::Clr,
                0x44 => UnaryKind::Neg,
                0x46 => UnaryKind::Not,
                0x4A => UnaryKind::Tst,
                _ => return None,
            };
            let size = decode_std_size(opcode >> 6)?;
            let ea_mode = ((opcode >> 3) & 7) as u8;
            let ea_reg = (opcode & 7) as u8;
            if kind == UnaryKind::Tst && size == Size::Byte && ea_mode == 1 {
                return None;
            }
            let dst = decode_ea(cur, ea_mode, ea_reg, size, pre_020)?;
            if kind == UnaryKind::Clr && pre_020 && !matches!(dst, WasmEa::DataReg(_)) {
                // 68000 CLR <mem> performs a dummy read before write; leave on interpreter.
                return None;
            }
            let ok = if kind == UnaryKind::Tst {
                is_data_alterable_ea(dst)
                    || (!pre_020
                        && matches!(
                            dst,
                            WasmEa::AddrReg(_)
                                | WasmEa::Immediate(_)
                                | WasmEa::PcDisp16 { .. }
                                | WasmEa::PcIndex8 { .. }
                        ))
            } else {
                is_data_alterable_ea(dst)
            };
            if !ok {
                return None;
            }
            Some(DecodedStep::Op(WasmOp::Unary { kind, size, dst }))
        }

        // 0x5: ADDQ / SUBQ / Scc / DBcc
        0x5 => {
            if (opcode & 0x00C0) == 0x00C0 {
                let cond = ((opcode >> 8) & 0xF) as u8;
                let ea_mode = ((opcode >> 3) & 7) as u8;
                let ea_reg = (opcode & 7) as u8;
                if ea_mode == 1 {
                    let disp = cur.read_word() as i16;
                    let target_pc = insn_pc.wrapping_add(2).wrapping_add(disp as i32 as u32);
                    if (target_pc & 1) != 0 {
                        return None;
                    }
                    return Some(DecodedStep::Term(WasmTerm::Dbcc {
                        pc: insn_pc,
                        opcode,
                        cond,
                        reg: ea_reg,
                        target_pc,
                        fallthrough_pc: cur.pc,
                    }));
                }
                let dst = decode_ea(cur, ea_mode, ea_reg, Size::Byte, pre_020)?;
                if pre_020 && !matches!(dst, WasmEa::DataReg(_)) {
                    // 68000 Scc <mem> performs a dummy byte read before write; leave on interpreter.
                    return None;
                }
                if !is_data_alterable_ea(dst) {
                    return None;
                }
                return Some(DecodedStep::Op(WasmOp::Scc { cond, dst }));
            }
            let size = decode_std_size(opcode >> 6)?;
            let is_sub = (opcode & 0x0100) != 0;
            let raw_imm = ((opcode >> 9) & 7) as u32;
            let imm = if raw_imm == 0 { 8 } else { raw_imm };
            let ea_mode = ((opcode >> 3) & 7) as u8;
            let ea_reg = (opcode & 7) as u8;
            if size == Size::Byte && ea_mode == 1 {
                return None;
            }
            let dst = decode_ea(cur, ea_mode, ea_reg, size, pre_020)?;
            if !is_data_alterable_ea(dst) && !matches!(dst, WasmEa::AddrReg(_)) {
                return None;
            }
            Some(DecodedStep::Op(WasmOp::AddqSubq {
                is_sub,
                size,
                imm,
                dst,
            }))
        }

        // 0x6: BRA / BSR / Bcc
        0x6 => {
            let cond = ((opcode >> 8) & 0xF) as u8;
            let disp8 = (opcode & 0xFF) as u8;
            let disp: i32 = if disp8 == 0 {
                cur.read_word() as i16 as i32
            } else if disp8 == 0xFF {
                if pre_020 {
                    return None;
                }
                cur.read_long() as i32
            } else {
                disp8 as i8 as i32
            };
            let target_pc = insn_pc.wrapping_add(2).wrapping_add(disp as u32);
            if (target_pc & 1) != 0 {
                return None;
            }
            if cond == 0 {
                Some(DecodedStep::Term(WasmTerm::Branch {
                    pc: insn_pc,
                    opcode,
                    target_pc,
                }))
            } else if cond == 1 {
                Some(DecodedStep::Term(WasmTerm::Call {
                    pc: insn_pc,
                    opcode,
                    target_pc,
                    return_pc: cur.pc,
                }))
            } else {
                Some(DecodedStep::Term(WasmTerm::CondBranch {
                    pc: insn_pc,
                    opcode,
                    cond,
                    target_pc,
                    fallthrough_pc: cur.pc,
                }))
            }
        }

        // 0x7: MOVEQ
        0x7 => {
            if (opcode & 0x0100) != 0 {
                return None;
            }
            Some(DecodedStep::Op(WasmOp::Moveq {
                dst: ((opcode >> 9) & 7) as u8,
                imm: (opcode & 0xFF) as i8,
            }))
        }

        // 0x8: OR / DIVU.W / DIVS.W (exclude SBCD/PACK/UNPK)
        0x8 => {
            let opmode = (opcode >> 6) & 7;
            let reg = ((opcode >> 9) & 7) as u8;
            let ea_mode = ((opcode >> 3) & 7) as u8;
            let ea_reg = (opcode & 7) as u8;
            match opmode {
                0..=2 => {
                    let size = decode_std_size(opmode)?;
                    let src = decode_ea(cur, ea_mode, ea_reg, size, pre_020)?;
                    if !is_data_ea(src) {
                        return None;
                    }
                    Some(DecodedStep::Op(WasmOp::AluToReg {
                        kind: AluKind::Or,
                        size,
                        src,
                        dst: reg,
                    }))
                }
                3 | 7 => {
                    let src = decode_ea(cur, ea_mode, ea_reg, Size::Word, pre_020)?;
                    if !is_data_ea(src) {
                        return None;
                    }
                    Some(DecodedStep::Op(WasmOp::DivWord {
                        signed: opmode == 7,
                        src,
                        dst: reg,
                    }))
                }
                4..=6 => {
                    if ea_mode < 2 {
                        return None;
                    }
                    let size = decode_std_size(opmode - 4)?;
                    let dst = decode_ea(cur, ea_mode, ea_reg, size, pre_020)?;
                    if !is_mem_alterable_ea(dst) {
                        return None;
                    }
                    Some(DecodedStep::Op(WasmOp::AluToMem {
                        kind: AluKind::Or,
                        size,
                        src_reg: reg,
                        dst,
                    }))
                }
                _ => None,
            }
        }

        // 0x9 / 0xD: SUB/SUBA/SUBX & ADD/ADDA/ADDX
        0x9 | 0xD => {
            let is_sub = hi4 == 0x9;
            let opmode = (opcode >> 6) & 7;
            let reg = ((opcode >> 9) & 7) as u8;
            let ea_mode = ((opcode >> 3) & 7) as u8;
            let ea_reg = (opcode & 7) as u8;
            match opmode {
                0..=2 => {
                    let size = decode_std_size(opmode)?;
                    if size == Size::Byte && ea_mode == 1 {
                        return None;
                    }
                    let src = decode_ea(cur, ea_mode, ea_reg, size, pre_020)?;
                    Some(DecodedStep::Op(WasmOp::AluToReg {
                        kind: if is_sub { AluKind::Sub } else { AluKind::Add },
                        size,
                        src,
                        dst: reg,
                    }))
                }
                3 | 7 => {
                    let size = if opmode == 3 { Size::Word } else { Size::Long };
                    let src = decode_ea(cur, ea_mode, ea_reg, size, pre_020)?;
                    Some(DecodedStep::Op(WasmOp::AluAddr {
                        kind: if is_sub {
                            AddrAluKind::Suba
                        } else {
                            AddrAluKind::Adda
                        },
                        size,
                        src,
                        dst: reg,
                    }))
                }
                4..=6 => {
                    let size = decode_std_size(opmode - 4)?;
                    if ea_mode < 2 {
                        return Some(DecodedStep::Op(WasmOp::AddxSubx {
                            is_sub,
                            size,
                            is_mem: ea_mode == 1,
                            src_reg: ea_reg,
                            dst_reg: reg,
                        }));
                    }
                    let dst = decode_ea(cur, ea_mode, ea_reg, size, pre_020)?;
                    if !is_mem_alterable_ea(dst) {
                        return None;
                    }
                    Some(DecodedStep::Op(WasmOp::AluToMem {
                        kind: if is_sub { AluKind::Sub } else { AluKind::Add },
                        size,
                        src_reg: reg,
                        dst,
                    }))
                }
                _ => None,
            }
        }

        // 0xB: CMP / CMPA / CMPM / EOR
        0xB => {
            let opmode = (opcode >> 6) & 7;
            let reg = ((opcode >> 9) & 7) as u8;
            let ea_mode = ((opcode >> 3) & 7) as u8;
            let ea_reg = (opcode & 7) as u8;
            match opmode {
                0..=2 => {
                    let size = decode_std_size(opmode)?;
                    if size == Size::Byte && ea_mode == 1 {
                        return None;
                    }
                    let src = decode_ea(cur, ea_mode, ea_reg, size, pre_020)?;
                    Some(DecodedStep::Op(WasmOp::AluToReg {
                        kind: AluKind::Cmp,
                        size,
                        src,
                        dst: reg,
                    }))
                }
                3 | 7 => {
                    let size = if opmode == 3 { Size::Word } else { Size::Long };
                    let src = decode_ea(cur, ea_mode, ea_reg, size, pre_020)?;
                    Some(DecodedStep::Op(WasmOp::AluAddr {
                        kind: AddrAluKind::Cmpa,
                        size,
                        src,
                        dst: reg,
                    }))
                }
                4..=6 => {
                    let size = decode_std_size(opmode - 4)?;
                    if ea_mode == 1 {
                        return Some(DecodedStep::Op(WasmOp::Cmpm {
                            size,
                            src_an: ea_reg,
                            dst_an: reg,
                        }));
                    }
                    let dst = decode_ea(cur, ea_mode, ea_reg, size, pre_020)?;
                    if !is_data_alterable_ea(dst) {
                        return None;
                    }
                    Some(DecodedStep::Op(WasmOp::AluToMem {
                        kind: AluKind::Eor,
                        size,
                        src_reg: reg,
                        dst,
                    }))
                }
                _ => None,
            }
        }

        // 0xC: AND / MULU.W / MULS.W / EXG (exclude ABCD)
        0xC => {
            let opmode = (opcode >> 6) & 7;
            let reg = ((opcode >> 9) & 7) as u8;
            let ea_mode = ((opcode >> 3) & 7) as u8;
            let ea_reg = (opcode & 7) as u8;
            match opmode {
                0..=2 => {
                    let size = decode_std_size(opmode)?;
                    let src = decode_ea(cur, ea_mode, ea_reg, size, pre_020)?;
                    if !is_data_ea(src) {
                        return None;
                    }
                    Some(DecodedStep::Op(WasmOp::AluToReg {
                        kind: AluKind::And,
                        size,
                        src,
                        dst: reg,
                    }))
                }
                3 | 7 => {
                    let src = decode_ea(cur, ea_mode, ea_reg, Size::Word, pre_020)?;
                    if !is_data_ea(src) {
                        return None;
                    }
                    Some(DecodedStep::Op(WasmOp::MulWord {
                        signed: opmode == 7,
                        src,
                        dst: reg,
                    }))
                }
                5 if ea_mode == 0 => Some(DecodedStep::Op(WasmOp::Exg {
                    rx: reg,
                    ry: ea_reg,
                })),
                5 if ea_mode == 1 => Some(DecodedStep::Op(WasmOp::Exg {
                    rx: 8 + reg,
                    ry: 8 + ea_reg,
                })),
                6 if ea_mode == 1 => Some(DecodedStep::Op(WasmOp::Exg {
                    rx: reg,
                    ry: 8 + ea_reg,
                })),
                4..=6 => {
                    if ea_mode < 2 {
                        return None;
                    }
                    let size = decode_std_size(opmode - 4)?;
                    let dst = decode_ea(cur, ea_mode, ea_reg, size, pre_020)?;
                    if !is_mem_alterable_ea(dst) {
                        return None;
                    }
                    Some(DecodedStep::Op(WasmOp::AluToMem {
                        kind: AluKind::And,
                        size,
                        src_reg: reg,
                        dst,
                    }))
                }
                _ => None,
            }
        }

        // 0xE: Register & memory shifts/rotates (exclude 68020 bitfields `bit 11 == 1 && size == 3`)
        0xE => {
            let size_bits = (opcode >> 6) & 3;
            let dir_left = (opcode & 0x0100) != 0;
            if size_bits == 3 {
                if (opcode & 0x0800) != 0 {
                    return None;
                }
                let op_bits = (opcode >> 9) & 3;
                let kind = match (op_bits, dir_left) {
                    (0, true) => ShiftKind::Asl,
                    (0, false) => ShiftKind::Asr,
                    (1, true) => ShiftKind::Lsl,
                    (1, false) => ShiftKind::Lsr,
                    (2, true) => ShiftKind::Roxl,
                    (2, false) => ShiftKind::Roxr,
                    (3, true) => ShiftKind::Rol,
                    _ => ShiftKind::Ror,
                };
                let ea_mode = ((opcode >> 3) & 7) as u8;
                let ea_reg = (opcode & 7) as u8;
                let dst = decode_ea(cur, ea_mode, ea_reg, Size::Word, pre_020)?;
                if !is_mem_alterable_ea(dst) {
                    return None;
                }
                return Some(DecodedStep::Op(WasmOp::ShiftMem { kind, dst }));
            }
            let size = decode_std_size(size_bits)?;
            let op_bits = (opcode >> 3) & 3;
            let kind = match (op_bits, dir_left) {
                (0, true) => ShiftKind::Asl,
                (0, false) => ShiftKind::Asr,
                (1, true) => ShiftKind::Lsl,
                (1, false) => ShiftKind::Lsr,
                (2, true) => ShiftKind::Roxl,
                (2, false) => ShiftKind::Roxr,
                (3, true) => ShiftKind::Rol,
                _ => ShiftKind::Ror,
            };
            let count_is_reg = (opcode & 0x0020) != 0;
            let raw_cnt = ((opcode >> 9) & 7) as u8;
            let count_or_reg = if !count_is_reg && raw_cnt == 0 {
                8
            } else {
                raw_cnt
            };
            let dst = (opcode & 7) as u8;
            Some(DecodedStep::Op(WasmOp::ShiftReg {
                kind,
                size,
                count_is_reg,
                count_or_reg,
                dst,
            }))
        }

        _ => None,
    }
}

/// Decode one basic block starting at `start_pc` within `max_insns`.
fn decode_block<B: AddressBus + ?Sized>(
    bus: &mut B,
    mask: u32,
    cpu_type: CpuType,
    pre_020: bool,
    start_pc: u32,
    max_insns: usize,
) -> Option<WasmBlock> {
    if (start_pc & 1) != 0 || max_insns == 0 {
        return None;
    }
    let mut cur = FetchCursor::new(bus, mask, start_pc);
    let mut insns = Vec::new();

    while insns.len() < max_insns {
        let snap = cur.snapshot_len();
        let pc = cur.pc;
        match decode_one(&mut cur, cpu_type, pre_020) {
            Some(DecodedStep::Op(op)) => {
                let len = cur.pc.wrapping_sub(pc);
                let idx = snap.1;
                let opcode = u16::from_be_bytes([cur.bytes[idx], cur.bytes[idx + 1]]);
                insns.push(WasmInsn {
                    pc,
                    opcode,
                    len,
                    op,
                });
            }
            Some(DecodedStep::Term(term)) => {
                return Some(WasmBlock {
                    start_pc,
                    insns,
                    term,
                    code_bytes: cur.bytes,
                });
            }
            None => {
                cur.restore(snap);
                break;
            }
        }
    }

    if insns.is_empty() {
        return None;
    }
    let next_pc = cur.pc;
    Some(WasmBlock {
        start_pc,
        insns,
        term: WasmTerm::Fallthrough { next_pc },
        code_bytes: cur.bytes,
    })
}

/// Build a multi-block cyclic [`WasmRegion`] rooted at `entry_pc` using
/// multi-successor BFS.
///
/// Returns `None` if `entry_pc` is odd, starts with an unsupported instruction,
/// or no internal cycle is found within [`MAX_REGION_BLOCKS`] / [`MAX_REGION_INSNS`].
pub fn build_region<B: AddressBus + ?Sized>(
    bus: &mut B,
    entry_pc: u32,
    cpu_type: CpuType,
    address_mask: u32,
) -> Option<WasmRegion> {
    if (entry_pc & 1) != 0 {
        return None;
    }
    let pre_020 = is_pre_68020(cpu_type);

    let mut queue = VecDeque::new();
    let mut seen: BTreeMap<u32, usize> = BTreeMap::new();
    let mut blocks: Vec<WasmBlock> = Vec::new();
    let mut total_insns = 0usize;

    queue.push_back(entry_pc);

    while let Some(pc) = queue.pop_front() {
        if seen.contains_key(&pc) {
            continue;
        }
        if blocks.len() >= MAX_REGION_BLOCKS || total_insns >= MAX_REGION_INSNS {
            break;
        }
        let budget = MAX_BLOCK_INSNS.min(MAX_REGION_INSNS - total_insns);
        let Some(block) = decode_block(bus, address_mask, cpu_type, pre_020, pc, budget) else {
            if blocks.is_empty() {
                return None;
            }
            continue;
        };
        let block_idx = blocks.len();
        seen.insert(pc, block_idx);
        total_insns += block.retired_insns() as usize;

        // Enqueue both successors of conditional branches / DBcc / Call so
        // diamond bodies and leaf helpers inside loops fold into one Wasm module.
        match block.term {
            WasmTerm::Fallthrough { next_pc } => {
                if !seen.contains_key(&next_pc) {
                    queue.push_back(next_pc);
                }
            }
            WasmTerm::Branch { target_pc, .. } => {
                if !seen.contains_key(&target_pc) {
                    queue.push_back(target_pc);
                }
            }
            WasmTerm::Call {
                target_pc,
                return_pc,
                ..
            } => {
                if !seen.contains_key(&target_pc) {
                    queue.push_back(target_pc);
                }
                if !seen.contains_key(&return_pc) {
                    queue.push_back(return_pc);
                }
            }
            WasmTerm::Rts { .. } => {}
            WasmTerm::CondBranch {
                target_pc,
                fallthrough_pc,
                ..
            }
            | WasmTerm::Dbcc {
                target_pc,
                fallthrough_pc,
                ..
            } => {
                // Prioritize backward edges (likely loop heads) first.
                if target_pc <= pc {
                    if !seen.contains_key(&target_pc) {
                        queue.push_back(target_pc);
                    }
                    if !seen.contains_key(&fallthrough_pc) {
                        queue.push_back(fallthrough_pc);
                    }
                } else {
                    if !seen.contains_key(&fallthrough_pc) {
                        queue.push_back(fallthrough_pc);
                    }
                    if !seen.contains_key(&target_pc) {
                        queue.push_back(target_pc);
                    }
                }
            }
        }
        blocks.push(block);
    }

    if blocks.is_empty() {
        return None;
    }

    // Prune blocks that cannot reach any in-region cycle by repeatedly
    // removing nodes with in-region out-degree 0. This keeps the entry block,
    // all loop bodies, and all diamond `if`/`else` arms inside loops while
    // trimming post-loop exit tails and keeping code_pages / live registers
    // minimal.
    let keep = prune_to_cycle_reaching(&blocks, &seen);
    if !keep[0] {
        return None;
    }
    let blocks: Vec<WasmBlock> = blocks
        .into_iter()
        .enumerate()
        .filter_map(|(i, b)| keep[i].then_some(b))
        .collect();
    let has_cycle = true;

    // Collect sorted, deduplicated 4 KiB code pages covered by all blocks.
    let mut code_pages: Vec<u32> = Vec::new();
    for b in &blocks {
        if b.code_bytes.is_empty() {
            continue;
        }
        let start = b.start_pc & address_mask;
        let end = b.start_pc.wrapping_add(b.code_bytes.len() as u32 - 1) & address_mask;
        let first_page = start >> WASM_PAGE_SHIFT;
        let last_page = end >> WASM_PAGE_SHIFT;
        if first_page <= last_page {
            for p in first_page..=last_page {
                code_pages.push(p);
            }
        } else {
            // Address wraparound across 0.
            code_pages.push(first_page);
            code_pages.push(last_page);
        }
    }
    code_pages.sort_unstable();
    code_pages.dedup();

    Some(WasmRegion {
        entry_pc,
        cpu_type,
        address_mask,
        blocks,
        code_pages,
        has_cycle,
    })
}

/// Return a mask of blocks that can reach at least one in-region directed cycle
/// by iteratively peeling nodes whose in-region out-degree is zero.
fn prune_to_cycle_reaching(blocks: &[WasmBlock], index_by_pc: &BTreeMap<u32, usize>) -> Vec<bool> {
    let n = blocks.len();

    // For each `Rts` block, precompute the `Call` block indices whose callee
    // (`target_pc`) can actually reach that `Rts` block along intra-procedural
    // edges (stepping across nested `Call`s to their `return_pc`, never crossing
    // an `Rts`). This prevents an outer `Rts` from forming a spurious self-loop
    // through an unrelated `Call` in the same function (e.g. acyclic `BSR; RTS`).
    let mut rts_callers: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (ci, cb) in blocks.iter().enumerate() {
        let WasmTerm::Call { target_pc, .. } = cb.term else {
            continue;
        };
        let Some(&start_idx) = index_by_pc.get(&target_pc) else {
            continue;
        };
        let mut visited = vec![false; n];
        let mut stack = vec![start_idx];
        visited[start_idx] = true;
        while let Some(v) = stack.pop() {
            match blocks[v].term {
                WasmTerm::Rts { .. } => {
                    rts_callers[v].push(ci);
                }
                WasmTerm::Fallthrough { next_pc } => {
                    if let Some(&s) = index_by_pc.get(&next_pc)
                        && !visited[s]
                    {
                        visited[s] = true;
                        stack.push(s);
                    }
                }
                WasmTerm::Branch { target_pc: tpc, .. } => {
                    if let Some(&s) = index_by_pc.get(&tpc)
                        && !visited[s]
                    {
                        visited[s] = true;
                        stack.push(s);
                    }
                }
                WasmTerm::Call { return_pc, .. } => {
                    // Step across a nested call to its continuation without
                    // conflating the nested callee's `Rts` with the outer call.
                    if let Some(&s) = index_by_pc.get(&return_pc)
                        && !visited[s]
                    {
                        visited[s] = true;
                        stack.push(s);
                    }
                }
                WasmTerm::CondBranch {
                    target_pc: tpc,
                    fallthrough_pc,
                    ..
                }
                | WasmTerm::Dbcc {
                    target_pc: tpc,
                    fallthrough_pc,
                    ..
                } => {
                    for s_pc in [tpc, fallthrough_pc] {
                        if let Some(&s) = index_by_pc.get(&s_pc)
                            && !visited[s]
                        {
                            visited[s] = true;
                            stack.push(s);
                        }
                    }
                }
            }
        }
    }

    let mut keep = vec![true; n];
    loop {
        let mut changed = false;
        for u in 0..n {
            if !keep[u] {
                continue;
            }
            let has_kept_succ = match blocks[u].term {
                WasmTerm::Fallthrough { next_pc } => {
                    index_by_pc.get(&next_pc).is_some_and(|&v| keep[v])
                }
                WasmTerm::Branch { target_pc, .. } | WasmTerm::Call { target_pc, .. } => {
                    index_by_pc.get(&target_pc).is_some_and(|&v| keep[v])
                }
                WasmTerm::Rts { .. } => rts_callers[u].iter().any(|&ci| {
                    keep[ci]
                        && matches!(
                            blocks[ci].term,
                            WasmTerm::Call { return_pc, .. }
                                if index_by_pc.get(&return_pc).is_some_and(|&v| keep[v])
                        )
                }),
                WasmTerm::CondBranch {
                    target_pc,
                    fallthrough_pc,
                    ..
                }
                | WasmTerm::Dbcc {
                    target_pc,
                    fallthrough_pc,
                    ..
                } => [target_pc, fallthrough_pc]
                    .into_iter()
                    .any(|s_pc| index_by_pc.get(&s_pc).is_some_and(|&v| keep[v])),
            };
            if !has_kept_succ {
                keep[u] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    keep
}
