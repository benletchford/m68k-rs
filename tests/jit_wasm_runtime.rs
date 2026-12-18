#![cfg(feature = "jit-wasm")]

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEST_EPOCH: AtomicU64 = AtomicU64::new(1);

use m68k::jit_wasm::{
    WASM_STOPPED_BAIL, WASM_STOPPED_NONE, WasmCpuState, WasmExecCtx, WasmInstallOutcome,
    WasmJitConfig, WasmJitManager, WasmRegion, WasmRegionHandle, build_region, compile_region,
};
use m68k::{AddressBus, BatchExit, CpuCore, CpuType, TrackedMem};

fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

fn from_hex(hex: &str) -> Vec<u8> {
    let bytes = hex.as_bytes();
    assert_eq!(bytes.len() % 2, 0);
    let nibble = |c: u8| match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => panic!("invalid hex char: {}", c as char),
    };
    (0..bytes.len())
        .step_by(2)
        .map(|i| (nibble(bytes[i]) << 4) | nibble(bytes[i + 1]))
        .collect()
}

fn run_node(mode: &str, json_payload: &str) -> HashMap<String, String> {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/jit_wasm_runtime.mjs");
    let mut child = Command::new("node")
        .arg(script)
        .arg(mode)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("Node.js is required to execute generated WebAssembly in jit-wasm tests");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(json_payload.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "node {mode} failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut map = HashMap::new();
    for line in stdout.lines() {
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.to_string(), v.to_string());
        }
    }
    map
}

#[derive(Clone)]
struct TestBus {
    ram: Vec<u8>,
    filter: Vec<u8>,
    epoch: u64,
    expose_tracked: bool,
    log_writes: bool,
    data_reads: u64,
    write_log: Vec<(u32, u32, u32)>,
    copy_log: Vec<(u32, u32, Option<u32>)>,
    pending_copy: Option<(u32, u32)>,
}

impl TestBus {
    fn new(size: usize) -> Self {
        let pages = (size >> 12) + 2;
        Self {
            ram: vec![0u8; size],
            filter: vec![0u8; pages + 1],
            epoch: NEXT_TEST_EPOCH.fetch_add(1, Ordering::Relaxed),
            expose_tracked: true,
            log_writes: false,
            data_reads: 0,
            write_log: Vec::new(),
            copy_log: Vec::new(),
            pending_copy: None,
        }
    }

    fn bump_epoch(&mut self) {
        self.epoch = NEXT_TEST_EPOCH.fetch_add(1, Ordering::Relaxed);
    }

    fn write_words(&mut self, addr: u32, words: &[u16]) {
        let mut p = addr as usize;
        for &w in words {
            let b = w.to_be_bytes();
            self.ram[p] = b[0];
            self.ram[p + 1] = b[1];
            p += 2;
        }
        self.bump_epoch();
    }

    fn write_u32_be(&mut self, addr: u32, val: u32) {
        let p = addr as usize;
        self.ram[p..p + 4].copy_from_slice(&val.to_be_bytes());
    }
}

impl AddressBus for TestBus {
    fn read_byte(&mut self, address: u32) -> u8 {
        self.ram[address as usize]
    }

    fn read_word(&mut self, address: u32) -> u16 {
        let i = address as usize;
        u16::from_be_bytes([self.ram[i], self.ram[i + 1]])
    }

    fn read_long(&mut self, address: u32) -> u32 {
        self.data_reads += 1;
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
        if self.log_writes {
            self.write_log.push((address, 1, u32::from(value)));
        }
        let page = (address >> 12) as usize;
        if 1 + page < self.filter.len() && self.filter[1 + page] != 0 {
            self.bump_epoch();
        }
    }

    fn write_word(&mut self, address: u32, value: u16) {
        let i = address as usize;
        let b = value.to_be_bytes();
        self.ram[i] = b[0];
        self.ram[i + 1] = b[1];
        if self.log_writes {
            self.write_log.push((address, 2, u32::from(value)));
        }
        let p0 = (address >> 12) as usize;
        let p1 = ((address + 1) >> 12) as usize;
        if (1 + p0 < self.filter.len() && self.filter[1 + p0] != 0)
            || (1 + p1 < self.filter.len() && self.filter[1 + p1] != 0)
        {
            self.bump_epoch();
        }
    }

    fn write_long(&mut self, address: u32, value: u32) {
        let i = address as usize;
        let b = value.to_be_bytes();
        self.ram[i..i + 4].copy_from_slice(&b);
        if self.log_writes {
            self.write_log.push((address, 4, value));
        }
        let p0 = (address >> 12) as usize;
        let p1 = ((address + 3) >> 12) as usize;
        if (1 + p0 < self.filter.len() && self.filter[1 + p0] != 0)
            || (1 + p1 < self.filter.len() && self.filter[1 + p1] != 0)
        {
            self.bump_epoch();
        }
    }

    fn begin_memory_copy(&mut self, source: u32, bytes: u32) -> bool {
        self.pending_copy = Some((source, bytes));
        true
    }

    fn end_memory_copy(&mut self, destination: Option<u32>) {
        if let Some((src, bytes)) = self.pending_copy.take() {
            self.copy_log.push((src, bytes, destination));
        }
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
        let idx = 1 + (page as usize);
        if idx < self.filter.len() {
            self.filter[idx] = 1;
        }
        true
    }
}

struct NodeRunResult {
    retired: u32,
    stopped: u32,
    state: WasmCpuState,
    ram: Vec<u8>,
    read_calls: u64,
    write_calls: u64,
    code_changed_calls: u64,
    write_log: Vec<(u32, u32, u32)>,
}

#[allow(clippy::too_many_arguments)]
fn run_wasm_once(
    wasm_bytes: &[u8],
    cpu: &CpuCore,
    bus: &TestBus,
    budget: u32,
    mem_mode: &str,
    epoch: u64,
    code_pages: &[u32],
    log_writes: bool,
) -> NodeRunResult {
    let state = WasmCpuState::from_cpu(cpu);
    let pages_json: Vec<String> = code_pages.iter().map(|p| p.to_string()).collect();
    let payload = format!(
        "{{\"wasmHex\":\"{}\",\"stateHex\":\"{}\",\"guestHex\":\"{}\",\"filterHex\":\"{}\",\"guestBase\":0,\"budget\":{},\"memMode\":\"{}\",\"epoch\":{},\"codePages\":[{}],\"logWrites\":{}}}",
        to_hex(wasm_bytes),
        to_hex(state.as_bytes()),
        to_hex(&bus.ram),
        to_hex(&bus.filter),
        budget,
        mem_mode,
        epoch,
        pages_json.join(","),
        log_writes,
    );
    let out = run_node("run-once", &payload);
    let mut final_state = WasmCpuState::new();
    final_state
        .as_bytes_mut()
        .copy_from_slice(&from_hex(&out["stateHex"]));
    let write_log = out["writeLog"]
        .split(',')
        .filter(|s| !s.is_empty())
        .map(|entry| {
            let mut parts = entry.split(':');
            let a = parts.next().unwrap().parse::<u32>().unwrap();
            let sz = parts.next().unwrap().parse::<u32>().unwrap();
            let v = parts.next().unwrap().parse::<u32>().unwrap();
            (a, sz, v)
        })
        .collect();
    NodeRunResult {
        retired: out["retired"].parse().unwrap(),
        stopped: out["stopped"].parse().unwrap(),
        state: final_state,
        ram: from_hex(&out["guestHex"]),
        read_calls: out["readCalls"].parse().unwrap(),
        write_calls: out["writeCalls"].parse().unwrap(),
        code_changed_calls: out["codeChangedCalls"].parse().unwrap(),
        write_log,
    }
}

fn assert_cpu_parity(label: &str, wasm_state: &WasmCpuState, golden: &CpuCore) {
    for i in 0..8 {
        assert_eq!(
            wasm_state.d(i),
            golden.dar[i],
            "{label}: D{i} mismatch (wasm={:#010X}, golden={:#010X})",
            wasm_state.d(i),
            golden.dar[i]
        );
        assert_eq!(
            wasm_state.a(i),
            golden.dar[8 + i],
            "{label}: A{i} mismatch (wasm={:#010X}, golden={:#010X})",
            wasm_state.a(i),
            golden.dar[8 + i]
        );
    }
    assert_eq!(
        wasm_state.pc(),
        golden.pc,
        "{label}: PC mismatch (wasm={:#010X}, golden={:#010X})",
        wasm_state.pc(),
        golden.pc
    );
    assert_eq!(
        wasm_state.ppc(),
        golden.ppc,
        "{label}: PPC mismatch (wasm={:#010X}, golden={:#010X})",
        wasm_state.ppc(),
        golden.ppc
    );
    assert_eq!(
        wasm_state.ir(),
        golden.ir,
        "{label}: IR mismatch (wasm={:#06X}, golden={:#06X})",
        wasm_state.ir(),
        golden.ir
    );
    let golden_ccr = (golden.get_sr() & 0x1F) as u8;
    assert_eq!(
        wasm_state.ccr(),
        golden_ccr,
        "{label}: CCR mismatch (wasm={:#07b}, golden={:#07b})",
        wasm_state.ccr(),
        golden_ccr
    );
}

fn clone_cpu(src: &CpuCore) -> CpuCore {
    let mut dst = CpuCore::new();
    dst.set_cpu_type(src.cpu_type);
    dst.set_sr(src.get_sr());
    WasmCpuState::from_cpu(src).apply_to_cpu(&mut dst);
    dst
}

fn compile_checked(bus: &mut TestBus, entry_pc: u32, cpu: &CpuCore) -> (WasmRegion, Vec<u8>) {
    let region =
        build_region(bus, entry_pc, cpu.cpu_type, cpu.address_mask).expect("build_region failed");
    let bytes = compile_region(&region).expect("compile_region failed");
    wasmparser::Validator::new()
        .validate_all(&bytes)
        .expect("wasmparser rejected module");
    (region, bytes)
}

#[test]
fn differential_all_three_memory_modes_copy_and_checksum() {
    let mut bus = TestBus::new(0x10000);
    // 0x1000:
    //   MOVE.L (A0)+, D1     (0x2218)
    //   ADD.L  D1, D0        (0xD081)
    //   EOR.L  D1, D3        (0xB383)
    //   MOVE.L D1, (A1)+     (0x22C1)
    //   DBRA   D2, 0x1000    (0x51CA, 0xFFF6)
    //   STOP   #$2000        (0x4E72, 0x2000)
    bus.write_words(
        0x1000,
        &[
            0x2218, 0xD081, 0xB383, 0x22C1, 0x51CA, 0xFFF6, 0x4E72, 0x2000,
        ],
    );
    for i in 0..64u32 {
        bus.write_u32_be(
            0x4000 + i * 4,
            0x1234_5678u32.wrapping_mul(i + 1) ^ 0xA5A5_5A5A,
        );
    }

    let mut init_cpu = CpuCore::new();
    init_cpu.set_cpu_type(CpuType::M68020);
    init_cpu.set_sr(0x2000);
    init_cpu.pc = 0x1000;
    init_cpu.dar[0] = 0; // sum
    init_cpu.dar[2] = 63; // 64 iterations
    init_cpu.dar[3] = 0xDEAD_BEEF; // xor
    init_cpu.dar[8] = 0x4000; // A0 src
    init_cpu.dar[9] = 0x5000; // A1 dst

    let (_, wasm_bytes) = compile_checked(&mut bus, 0x1000, &init_cpu);

    // Golden interpreter run: 64 iterations * 5 insns = 320 instructions (stops at 0x100C)
    let mut golden_cpu = clone_cpu(&init_cpu);
    let mut golden_bus = bus.clone();
    let golden_res = golden_cpu.run_batch(&mut golden_bus, 320, &[]);
    assert_eq!(golden_res.instructions, 320);
    assert_eq!(golden_cpu.pc, 0x100C);

    for mode in ["fastmem", "tracked-filter", "helpers-only"] {
        let res = run_wasm_once(&wasm_bytes, &init_cpu, &bus, 500, mode, 0, &[], false);
        assert_eq!(res.stopped, WASM_STOPPED_NONE, "mode={mode}");
        assert_eq!(res.retired, 320, "mode={mode}");
        assert_cpu_parity(mode, &res.state, &golden_cpu);
        assert_eq!(res.ram, golden_bus.ram, "mode={mode}: RAM mismatch");
        match mode {
            "fastmem" | "tracked-filter" => {
                assert_eq!(
                    res.read_calls, 0,
                    "mode={mode} should not call read helpers"
                );
                assert_eq!(
                    res.write_calls, 0,
                    "mode={mode} should not call write helpers"
                );
            }
            "helpers-only" => {
                assert_eq!(res.read_calls, 64);
                assert_eq!(res.write_calls, 64);
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn differential_diamond_branch_alu_mul_bit_scc_and_ea_modes() {
    let mut bus = TestBus::new(0x10000);
    // Input table at 0x4000 (32 signed bytes), output at 0x5000, stack at 0x6000.
    for i in 0..32u32 {
        bus.ram[0x4000 + i as usize] = ((i * 37 + 13) & 0xFF) as u8;
    }
    bus.write_u32_be(0x3000, 0x0000_0005); // AbsWord(0x3000)
    bus.write_u32_be(0x0000_7000, 0x0000_0011); // AbsLong(0x7000)

    // Multi-block diamond loop at 0x2000 covering:
    //   MOVE.B (A0)+, D1       ; PostInc byte
    //   MOVE.B D1, -(A7)       ; PreDec byte on A7 (step == 2!)
    //   MOVE.B (A7)+, D6       ; PostInc byte on A7 (step == 2!)
    //   BTST   #7, D1          ; static bit test on Dn
    //   BEQ.S  else_arm        ; diamond split
    // then_arm:
    //   NEG.B  D1
    //   EXT.W  D1
    //   MULS.W D4, D1
    //   BRA.S  join
    // else_arm:
    //   NOT.B  D1
    //   EXTB.L D1
    //   MULU.W D4, D1
    // join:
    //   SNE    D3              ; Scc
    //   SWAP   D1
    //   ADD.L  (0x3000).W, D1  ; AbsWord
    //   SUB.L  (0x7000).L, D1  ; AbsLong
    //   ADDI.L #$12345678, D1
    //   ANDI.W #$7FFF, D1
    //   ORI.B  #$03, D1
    //   EORI.L #$00FF00FF, D1
    //   BCHG   #3, D1
    //   BSET   #5, (A2)
    //   BCLR   #1, (A2)
    //   MOVEQ  #3, D5
    //   ADD.L  4(A3, D5.L*4), D1 ; Index8 with scale=2 (68020)
    //   EXG    D1, D6
    //   ADD.L  D6, D0
    //   MOVE.L D6, (A1)+
    //   LEA    2(A2), A2
    //   ADDQ.L #1, A4          ; ADDQ to An (no CCR)
    //   SUBQ.W #1, D7
    //   DBRA   D2, 0x2000
    //   STOP   #$2000
    bus.write_u32_be(0x4800 + 4 + 3 * 4, 0x0102_0304);
    for i in 0..64usize {
        bus.ram[0x4A00 + i] = 0xAA;
    }

    #[rustfmt::skip]
    let code: &[u16] = &[
        0x1218,                   // 0x2000: MOVE.B (A0)+, D1
        0x1F01,                   // 0x2002: MOVE.B D1, -(A7)
        0x1C1F,                   // 0x2004: MOVE.B (A7)+, D6
        0x0801, 0x0007,           // 0x2006: BTST #7, D1
        0x6708,                   // 0x200A: BEQ.S +8 -> 0x2014
        // then (0x200C..0x2014)
        0x4401,                   // 0x200C: NEG.B D1
        0x4881,                   // 0x200E: EXT.W D1
        0xC3C4,                   // 0x2010: MULS.W D4, D1
        0x6006,                   // 0x2012: BRA.S +6 -> 0x201A
        // else (0x2014..0x201A)
        0x4601,                   // 0x2014: NOT.B D1
        0x49C1,                   // 0x2016: EXTB.L D1
        0xC2C4,                   // 0x2018: MULU.W D4, D1
        // join (0x201A)
        0x56C3,                   // 0x201A: SNE D3
        0x4841,                   // 0x201C: SWAP D1
        0xD2B8, 0x3000,           // 0x201E: ADD.L ($3000).W, D1
        0x92B9, 0x0000, 0x7000,   // 0x2022: SUB.L ($00007000).L, D1
        0x0681, 0x1234, 0x5678,   // 0x2028: ADDI.L #$12345678, D1
        0x0241, 0x7FFF,           // 0x202E: ANDI.W #$7FFF, D1
        0x0001, 0x0003,           // 0x2032: ORI.B #$03, D1
        0x0A81, 0x00FF, 0x00FF,   // 0x2036: EORI.L #$00FF00FF, D1
        0x0841, 0x0003,           // 0x203C: BCHG #3, D1
        0x08D2, 0x0005,           // 0x2040: BSET #5, (A2)
        0x0892, 0x0001,           // 0x2044: BCLR #1, (A2)
        0x7A03,                   // 0x2048: MOVEQ #3, D5
        0xD2B3, 0x5C04,           // 0x204A: ADD.L 4(A3, D5.L*4), D1 (D5=5, L=1, scale=2 -> 0x5C04)
        0xC346,                   // 0x204E: EXG D1, D6
        0xD086,                   // 0x2050: ADD.L D6, D0
        0x22C6,                   // 0x2052: MOVE.L D6, (A1)+
        0x45EA, 0x0002,           // 0x2054: LEA 2(A2), A2
        0x528C,                   // 0x2058: ADDQ.L #1, A4
        0x5347,                   // 0x205A: SUBQ.W #1, D7
        0x51CA, 0xFFA2,           // 0x205C: DBRA D2, 0x2000 (0x205E - 0x5E = 0x2000 -> -94 = 0xFFA2)
        0x4E72, 0x2000,           // 0x2060: STOP #$2000
    ];
    bus.write_words(0x2000, code);

    let mut init_cpu = CpuCore::new();
    init_cpu.set_cpu_type(CpuType::M68020);
    init_cpu.set_sr(0x2000);
    init_cpu.pc = 0x2000;
    init_cpu.dar[0] = 0;
    init_cpu.dar[2] = 31; // 32 iterations
    init_cpu.dar[3] = 0x1122_3344;
    init_cpu.dar[4] = 0x0000_001D;
    init_cpu.dar[7] = 0x1000_0020;
    init_cpu.dar[8] = 0x4000; // A0
    init_cpu.dar[9] = 0x5000; // A1
    init_cpu.dar[10] = 0x4A00; // A2
    init_cpu.dar[11] = 0x4800; // A3
    init_cpu.dar[12] = 0x9000; // A4
    init_cpu.dar[15] = 0x6000; // A7 (SP)

    let (region, wasm_bytes) = compile_checked(&mut bus, 0x2000, &init_cpu);
    assert_eq!(region.blocks.len(), 4, "expected 4-block diamond CFG");

    let mut golden_cpu = clone_cpu(&init_cpu);
    let mut golden_bus = bus.clone();
    let golden_res = golden_cpu.run_batch(&mut golden_bus, 10_000, &[0x2060]);
    assert_eq!(golden_res.exit, BatchExit::WatchedPc { pc: 0x2060 });

    for mode in ["fastmem", "helpers-only"] {
        let res = run_wasm_once(&wasm_bytes, &init_cpu, &bus, 10_000, mode, 0, &[], false);
        assert_eq!(res.stopped, WASM_STOPPED_NONE, "mode={mode}");
        assert_eq!(res.retired, golden_res.instructions, "mode={mode}");
        assert_cpu_parity(mode, &res.state, &golden_cpu);
        assert_eq!(res.ram, golden_bus.ram, "mode={mode}: RAM mismatch");
    }
}

#[test]
fn differential_shifts_and_rotates_exact_flags() {
    // Test all 6 shift/rotate kinds (ASL, ASR, LSL, LSR, ROL, ROR) across
    // Byte, Word, Long with register counts spanning 0, 1, 2, 7, 8, 15, 16,
    // 31, 32, 33, 63 and tricky signed/unsigned patterns — comparing exact
    // output value AND exact X/N/Z/V/C CCR flags against CpuCore::run_batch!
    //
    // Encoding of register-count shift `op.<sz> D3, D1`:
    //   1110 | 011 (D3) | dr (0=R, 1=L) | sz (00=B, 01=W, 10=L) | 1 (i/r=reg) | kind (00=AS, 01=LS, 11=RO) | 001 (D1)
    let kinds: &[(&str, u16, u16)] = &[
        ("ASL", 1, 0),
        ("ASR", 0, 0),
        ("LSL", 1, 1),
        ("LSR", 0, 1),
        ("ROL", 1, 3),
        ("ROR", 0, 3),
    ];
    let sizes: &[(&str, u16)] = &[("B", 0), ("W", 1), ("L", 2)];
    let counts: &[u32] = &[0, 1, 2, 7, 8, 15, 16, 31, 32, 33, 63];
    let patterns: &[u32] = &[
        0x0000_0000,
        0x8000_0000,
        0x7FFF_FFFF,
        0xFFFF_FFFF,
        0x4000_0001,
        0xAAAA_5555,
        0x0000_8000,
        0x0000_0080,
        0x0000_0040,
        0x1234_C081,
    ];

    for &(kname, dr, kind_bits) in kinds {
        for &(sname, sz_bits) in sizes {
            let opcode: u16 = 0xE021 | (3 << 9) | (dr << 8) | (sz_bits << 6) | (kind_bits << 3);

            // Build a loop that reads (val, cnt) pairs from (A0)+, runs `opcode`,
            // stores result to (A1)+, and captures CCR via Scc/branch? Even better:
            // store result into (A1)+ AND check final CCR directly on the last
            // iteration, PLUS run single-iteration loops for each (pattern, count)
            // inside one fast loop that encodes every flag bit (X via ADDX? No,
            // check N/Z/V/C via BMI/BEQ/BVS/BCS and X directly at exit!).
            //
            // Build a 1-block loop that runs `n` pairs from RAM, with a final
            // check of CCR, AND test every count with a separate single-step
            // pass in a single loop of 1 iteration? Wait: spawning node once per
            // (kind, size) is 18 node calls (~0.7s total)! Inside each (kind, size)
            // loop we run ALL 110 (pattern, count) pairs and after EACH shift we
            // fold (D1, N, Z, V, C) into memory using Smi/Seq/Svs/Scs so EVERY
            // SINGLE ONE of the 1,980 (kind, size, pattern, count) combinations
            // checks D1 + N + Z + V + C, and the final pair also checks X!
            // Plus we test X preservation on count==0 and ROL/ROR by setting X=1
            // before the shift!
            let mut bus = TestBus::new(0x10000);
            let mut pairs = Vec::new();
            for &pat in patterns {
                for &cnt in counts {
                    pairs.push((pat, cnt));
                }
            }
            for (i, &(pat, cnt)) in pairs.iter().enumerate() {
                bus.write_u32_be(0x4000 + (i as u32) * 8, pat);
                bus.write_u32_be(0x4004 + (i as u32) * 8, cnt);
            }

            // Loop at 0x1000:
            //   MOVE.L (A0)+, D1     (0x2218)
            //   MOVE.L (A0)+, D3     (0x2618)
            //   <shift D3, D1>       (opcode)
            //   SMI    D4            (0x5BC4)  -- captures N
            //   SEQ    D5            (0x57C5)  -- captures Z
            //   SVS    D6            (0x59C6)  -- captures V
            //   SCS    D7            (0x55C7)  -- captures C
            //   MOVE.L D1, (A1)+     (0x22C1)
            //   MOVE.B D4, (A2)+     (0x14C4)
            //   MOVE.B D5, (A2)+     (0x14C5)
            //   MOVE.B D6, (A2)+     (0x14C6)
            //   MOVE.B D7, (A2)+     (0x14C7)
            //   DBRA   D2, 0x1000    (0x51CA, disp)
            //   STOP   #$2000        (0x4E72, 0x2000)
            // Notice: MOVE clears N/Z/V/C AFTER Scc, and leaves X untouched,
            // so on the very last iteration (`cnt == 63` or `cnt == 0`) X is
            // preserved all the way to exit!
            let code: &[u16] = &[
                0x2218, // 0x1000
                0x2618, // 0x1002
                opcode, // 0x1004
                0x5BC4, // 0x1006: SMI D4
                0x57C5, // 0x1008: SEQ D5
                0x59C6, // 0x100A: SVS D6
                0x55C7, // 0x100C: SCS D7
                0x22C1, // 0x100E: MOVE.L D1, (A1)+
                0x14C4, // 0x1010: MOVE.B D4, (A2)+
                0x14C5, // 0x1012: MOVE.B D5, (A2)+
                0x14C6, // 0x1014: MOVE.B D6, (A2)+
                0x14C7, // 0x1016: MOVE.B D7, (A2)+
                0x51CA,
                0xFFE6, // 0x1018: DBRA D2, 0x1000 (0x101A - 0x1A = 0x1000 -> -26 = 0xFFE6)
                0x4E72, 0x2000,
            ];
            bus.write_words(0x1000, code);

            let mut init_cpu = CpuCore::new();
            init_cpu.set_cpu_type(CpuType::M68020);
            // Set initial X=1 to verify X preservation on count==0 and ROL/ROR.
            init_cpu.set_sr(0x2010);
            init_cpu.pc = 0x1000;
            init_cpu.dar[2] = (pairs.len() - 1) as u32;
            init_cpu.dar[8] = 0x4000;
            init_cpu.dar[9] = 0x5000;
            init_cpu.dar[10] = 0x6000;

            let (_, wasm_bytes) = compile_checked(&mut bus, 0x1000, &init_cpu);

            let mut golden_cpu = clone_cpu(&init_cpu);
            let mut golden_bus = bus.clone();
            let expected_insns = (pairs.len() as u32) * 13;
            let golden_res = golden_cpu.run_batch(&mut golden_bus, expected_insns, &[]);
            assert_eq!(golden_res.instructions, expected_insns);

            let res = run_wasm_once(
                &wasm_bytes,
                &init_cpu,
                &bus,
                expected_insns + 10,
                "fastmem",
                0,
                &[],
                false,
            );
            let label = format!("{kname}.{sname}");
            assert_eq!(res.retired, expected_insns, "{label}");
            assert_cpu_parity(&label, &res.state, &golden_cpu);
            assert_eq!(
                res.ram, golden_bus.ram,
                "{label}: result/flag table mismatch"
            );

            // Also explicitly verify X=1 preservation on shift count == 0 for every (kind, size).
            let mut zero_bus = TestBus::new(0x10000);
            zero_bus.write_words(0x1000, &[opcode, 0x51CA, 0xFFFC, 0x4E72, 0x2000]);
            let mut zero_cpu = CpuCore::new();
            zero_cpu.set_cpu_type(CpuType::M68020);
            zero_cpu.set_sr(0x2010); // X=1
            zero_cpu.pc = 0x1000;
            zero_cpu.dar[1] = 0x8000_8081;
            zero_cpu.dar[2] = 0; // 1 iteration
            zero_cpu.dar[3] = 0; // count == 0
            let (_, zero_wasm) = compile_checked(&mut zero_bus, 0x1000, &zero_cpu);
            let mut golden_zero = clone_cpu(&zero_cpu);
            let mut golden_zbus = zero_bus.clone();
            golden_zero.run_batch(&mut golden_zbus, 2, &[]);
            let zres = run_wasm_once(
                &zero_wasm,
                &zero_cpu,
                &zero_bus,
                10,
                "fastmem",
                0,
                &[],
                false,
            );
            assert_eq!(zres.retired, 2, "{label}/cnt0");
            assert_cpu_parity(&format!("{label}/cnt0"), &zres.state, &golden_zero);
            assert_eq!(
                zres.state.ccr() & 0x10,
                0x10,
                "{label}/cnt0 must preserve X=1"
            );
        }
    }
}

#[test]
fn mem_to_mem_move_zero_double_read_and_copy_observer_parity() {
    let mut bus = TestBus::new(0x10000);
    // 0x1000: MOVE.L (A0)+, (A1)+ (0x22D8); DBRA D2, 0x1000 (0x51CA, 0xFFFC); STOP #$2000
    bus.write_words(0x1000, &[0x22D8, 0x51CA, 0xFFFC, 0x4E72, 0x2000]);
    for i in 0..4u32 {
        bus.write_u32_be(0x4000 + i * 4, 0xBEEF_1000 + i);
    }

    let mut init_cpu = CpuCore::new();
    init_cpu.set_cpu_type(CpuType::M68020);
    init_cpu.set_sr(0x2000);
    init_cpu.pc = 0x1000;
    init_cpu.dar[2] = 3; // 4 copies
    init_cpu.dar[8] = 0x4000;
    init_cpu.dar[9] = 0x5000;

    let (_, wasm_bytes) = compile_checked(&mut bus, 0x1000, &init_cpu);

    // 1. Under `helpers-only` (matching `WasmExecCtx::clear_direct_ram()`), mem-to-mem
    //    MOVE must bail BEFORE calling `read_u32` or `write_u32` (0 helper calls).
    let res_helpers = run_wasm_once(
        &wasm_bytes,
        &init_cpu,
        &bus,
        100,
        "helpers-only",
        0,
        &[],
        true,
    );
    assert_eq!(res_helpers.retired, 0);
    assert_eq!(res_helpers.stopped, WASM_STOPPED_BAIL);
    assert_eq!(
        res_helpers.read_calls, 0,
        "must not call read_u32 before bailing"
    );
    assert_eq!(
        res_helpers.write_calls, 0,
        "must not bypass begin_memory_copy via write_u32"
    );
    assert_eq!(res_helpers.state.a(0), 0x4000);
    assert_eq!(res_helpers.state.a(1), 0x5000);

    // 2. Under `tracked-filter` when `src` is outside the direct RAM window (e.g. MMIO/ROM),
    //    mem-to-mem MOVE must bail BEFORE calling `read_u32` (zero double-reads!).
    let mut oob_cpu = clone_cpu(&init_cpu);
    oob_cpu.dar[8] = 0x0002_0000; // past bus.ram.len() (0x10000)
    let res_oob = run_wasm_once(
        &wasm_bytes,
        &oob_cpu,
        &bus,
        100,
        "tracked-filter",
        0,
        &[],
        true,
    );
    assert_eq!(res_oob.retired, 0);
    assert_eq!(res_oob.stopped, WASM_STOPPED_BAIL);
    assert_eq!(
        res_oob.read_calls, 0,
        "out-of-window src must bail before FN_READ_U32"
    );
    assert_eq!(res_oob.write_calls, 0);

    // 3. End-to-end `WasmJitManager::run_batch` with `expose_tracked = false`
    //    (helpers-only / clear_direct_ram): every copy falls back cleanly to
    //    `CpuCore::run_batch` with exact single-read count and `begin_memory_copy` logs!
    let mut golden_bus = bus.clone();
    golden_bus.expose_tracked = false;
    golden_bus.log_writes = true;
    let mut golden_cpu = clone_cpu(&init_cpu);
    let golden_res = golden_cpu.run_batch(&mut golden_bus, 100, &[]);
    assert_eq!(golden_res.exit, BatchExit::Stopped);
    assert_eq!(golden_bus.data_reads, 4);
    assert_eq!(golden_bus.copy_log.len(), 4);

    let mut mgr_bus = bus.clone();
    mgr_bus.expose_tracked = false;
    mgr_bus.log_writes = true;
    let mut mgr_cpu = clone_cpu(&init_cpu);
    let mut mgr = WasmJitManager::new(WasmJitConfig {
        hot_threshold: u32::MAX,
        max_pending: 4,
        max_installed: 16,
    });
    let job_id = mgr
        .queue_compile(0x1000, mgr_cpu.cpu_type, mgr_cpu.address_mask, &mut mgr_bus)
        .unwrap();
    let jobs = mgr.take_pending_compiles();
    let region_wasm = jobs[0].wasm_bytes.clone();
    assert!(matches!(
        mgr.complete_compile(
            job_id,
            WasmRegionHandle(0),
            &mut mgr_bus,
            mgr_cpu.cpu_type,
            mgr_cpu.address_mask
        ),
        WasmInstallOutcome::Installed { .. }
    ));

    let mut wasm_read_calls = 0u64;
    let res = mgr.run_batch(
        &mut mgr_cpu,
        &mut mgr_bus,
        100,
        &[],
        |_handle, state, ctx, _cpu, bus| {
            let mut tmp_cpu = CpuCore::new();
            tmp_cpu.set_cpu_type(CpuType::M68020);
            state.apply_to_cpu(&mut tmp_cpu);
            let r = run_wasm_once(
                &region_wasm,
                &tmp_cpu,
                bus,
                ctx.budget(),
                "helpers-only",
                0,
                &[],
                false,
            );
            wasm_read_calls += r.read_calls;
            *state = r.state;
            bus.ram = r.ram;
            if r.stopped == WASM_STOPPED_BAIL {
                ctx.as_bytes_mut()
                    [WasmExecCtx::OFF_STOPPED as usize..WasmExecCtx::OFF_STOPPED as usize + 4]
                    .copy_from_slice(&WASM_STOPPED_BAIL.to_le_bytes());
            }
            r.retired
        },
    );
    assert_eq!(res.exit, BatchExit::Stopped);
    assert_eq!(
        wasm_read_calls, 0,
        "Wasm must never double-read on mem-to-mem bail"
    );
    assert_eq!(mgr_bus.data_reads, golden_bus.data_reads);
    assert_eq!(mgr_bus.write_log, golden_bus.write_log);
    assert_eq!(mgr_bus.copy_log, golden_bus.copy_log);
    assert_cpu_parity(
        "mem-copy-helpers-only",
        &WasmCpuState::from_cpu(&mgr_cpu),
        &golden_cpu,
    );
    assert_eq!(mgr_bus.ram, golden_bus.ram);
}

#[test]
fn tracked_store_filter_write_probe_and_mem_copy_observer_parity() {
    // Part A & B: Reg-to-mem store loop spanning page 4 (clean) and page 5 (probed).
    let mut bus = TestBus::new(0x10000);
    // 0x1000:
    //   ADDQ.L #1, D1        (0x5281)
    //   MOVE.L D1, (A1)+     (0x22C1)
    //   DBRA   D2, 0x1000    (0x51CA, 0xFFFA)
    //   STOP   #$2000        (0x4E72, 0x2000)
    bus.write_words(0x1000, &[0x5281, 0x22C1, 0x51CA, 0xFFFA, 0x4E72, 0x2000]);
    bus.filter[1 + 5] = 1; // probe page 5 (0x5000..0x5FFF); page 4 (0x4000..0x4FFF) is clean!

    let mut init_cpu = CpuCore::new();
    init_cpu.set_cpu_type(CpuType::M68020);
    init_cpu.set_sr(0x2000);
    init_cpu.pc = 0x1000;
    init_cpu.dar[1] = 0x100;
    init_cpu.dar[2] = 15; // 16 stores: 8 on page 4 (0x4FE0..0x4FFF), 8 on page 5 (0x5000..0x501F)
    init_cpu.dar[9] = 0x4FE0;

    let (_, wasm_bytes) = compile_checked(&mut bus, 0x1000, &init_cpu);

    let mut golden_cpu = clone_cpu(&init_cpu);
    let mut golden_bus = bus.clone();
    golden_bus.log_writes = true;
    let golden_res = golden_cpu.run_batch(&mut golden_bus, 48, &[]);
    assert_eq!(golden_res.instructions, 48);

    // Part A: page-granular filter -> only the 8 page-5 stores hit write_u32!
    let res = run_wasm_once(
        &wasm_bytes,
        &init_cpu,
        &bus,
        100,
        "tracked-filter",
        0,
        &[],
        true,
    );
    assert_eq!(res.stopped, WASM_STOPPED_NONE);
    assert_eq!(res.retired, 48);
    assert_cpu_parity("tracked-filter-page5", &res.state, &golden_cpu);
    assert_eq!(res.ram, golden_bus.ram);
    assert_eq!(
        res.write_calls, 8,
        "only the 8 stores to probed page 5 should call write_u32"
    );
    assert_eq!(
        res.write_log, golden_bus.write_log,
        "write-probe log must match CpuCore::run_batch"
    );

    // Part B: global filter byte 0 set -> ALL 16 stores hit write_u32!
    let mut bus_global = bus.clone();
    bus_global.filter[0] = 1;
    let mut golden_global_cpu = clone_cpu(&init_cpu);
    let mut golden_global_bus = bus_global.clone();
    golden_global_bus.log_writes = true;
    golden_global_cpu.run_batch(&mut golden_global_bus, 48, &[]);

    let res_global = run_wasm_once(
        &wasm_bytes,
        &init_cpu,
        &bus_global,
        100,
        "tracked-filter",
        0,
        &[],
        true,
    );
    assert_eq!(res_global.write_calls, 16);
    assert_eq!(res_global.write_log, golden_global_bus.write_log);
    assert_eq!(res_global.ram, golden_global_bus.ram);

    // Part C: Mem-to-mem MOVE.L (A0)+, (A1)+ where source page 6 is filtered!
    // Must bail cleanly at the copy instruction (restoring A0!) so the
    // interpreter runs `begin_memory_copy` + `write_long` + `end_memory_copy`.
    let mut copy_bus = TestBus::new(0x10000);
    // 0x1000: MOVE.L (A0)+, (A1)+ (0x22D8); DBRA D2, 0x1000 (0x51CA, 0xFFFC); STOP #$2000
    copy_bus.write_words(0x1000, &[0x22D8, 0x51CA, 0xFFFC, 0x4E72, 0x2000]);
    for i in 0..8u32 {
        copy_bus.write_u32_be(0x5FF0 + i * 4, 0xCAFE_0000 + i);
    }
    copy_bus.filter[1 + 6] = 1; // source crosses from clean page 5 into filtered page 6 at i==4!

    let mut copy_cpu = CpuCore::new();
    copy_cpu.set_cpu_type(CpuType::M68020);
    copy_cpu.set_sr(0x2000);
    copy_cpu.pc = 0x1000;
    copy_cpu.dar[2] = 7; // 8 copies
    copy_cpu.dar[8] = 0x5FF0; // A0: 4 words on page 5, then 4 words on page 6
    copy_cpu.dar[9] = 0x7000; // A1: clean page 7

    let (_, copy_wasm) = compile_checked(&mut copy_bus, 0x1000, &copy_cpu);
    let res_copy = run_wasm_once(
        &copy_wasm,
        &copy_cpu,
        &copy_bus,
        100,
        "tracked-filter",
        0,
        &[],
        true,
    );
    // First 4 iterations (8 instructions) ran directly on clean page 5 -> clean page 7;
    // iteration 4 (source 0x6000 on filtered page 6) bailed cleanly at 0x1000 with A0 == 0x6000!
    assert_eq!(res_copy.retired, 8);
    assert_eq!(res_copy.stopped, WASM_STOPPED_BAIL);
    assert_eq!(res_copy.state.pc(), 0x1000);
    assert_eq!(
        res_copy.state.a(0),
        0x6000,
        "A0 must be restored before bailing on mem-to-mem copy"
    );
    assert_eq!(res_copy.state.a(1), 0x7010);
    assert_eq!(res_copy.write_calls, 0);
}

#[test]
fn short_budget_boundary_precision() {
    let mut bus = TestBus::new(0x10000);
    // 0x1000: ADDQ.L #3, D0 (0x5680); SUBQ.L #1, D1 (0x5381); DBRA D2, 0x1000 (0x51CA, 0xFFFA)
    bus.write_words(0x1000, &[0x5680, 0x5381, 0x51CA, 0xFFFA, 0x4E72, 0x2000]);

    let mut init_cpu = CpuCore::new();
    init_cpu.set_cpu_type(CpuType::M68020);
    init_cpu.set_sr(0x2000);
    init_cpu.pc = 0x1000;
    init_cpu.dar[0] = 0;
    init_cpu.dar[1] = 1000;
    init_cpu.dar[2] = 29; // 30 iterations * 3 insns = 90 instructions

    let (_, wasm_bytes) = compile_checked(&mut bus, 0x1000, &init_cpu);

    let mut golden_cpu = clone_cpu(&init_cpu);
    let mut golden_bus = bus.clone();
    golden_cpu.run_batch(&mut golden_bus, 90, &[]);

    for chunk in [1u32, 2, 3, 4, 5, 7, 13, 37] {
        let mut cpu = clone_cpu(&init_cpu);
        let mut b = bus.clone();
        let mut total = 0u32;
        while total < 90 {
            let rem = (90 - total).min(chunk);
            if cpu.pc == 0x1000 && rem >= 3 {
                let res = run_wasm_once(&wasm_bytes, &cpu, &b, rem, "fastmem", 0, &[], false);
                assert!(res.retired <= rem, "chunk={chunk}: overshot budget");
                assert!(res.retired > 0);
                res.state.apply_to_cpu(&mut cpu);
                b.ram = res.ram;
                total += res.retired;
            } else {
                let sub = cpu.run_batch(&mut b, rem, &[]);
                total += sub.instructions;
            }
        }
        assert_eq!(total, 90);
        assert_cpu_parity(
            &format!("chunk={chunk}"),
            &WasmCpuState::from_cpu(&cpu),
            &golden_cpu,
        );
    }
}

#[test]
fn m68000_odd_address_alignment_bail_preserves_exact_address_error() {
    let mut bus = TestBus::new(0x10000);
    // Vector 3 (Address Error) handler at 0x3000: STOP #$2700
    bus.write_u32_be(3 * 4, 0x0000_3000);
    bus.write_words(0x3000, &[0x4E72, 0x2700]);

    // 0x1000:
    //   MOVE.W (A0)+, (A1)+  (0x32D8)
    //   ADDQ.L #1, A1        (0x5289) -- makes A1 odd on iteration 1!
    //   DBRA   D2, 0x1000    (0x51CA, 0xFFFA)
    bus.write_words(0x1000, &[0x32D8, 0x5289, 0x51CA, 0xFFFA]);
    bus.write_words(0x4000, &[0x1122, 0x3344, 0x5566]);

    let mut init_cpu = CpuCore::new();
    init_cpu.set_cpu_type(CpuType::M68000);
    init_cpu.set_sr(0x2000);
    init_cpu.pc = 0x1000;
    init_cpu.dar[2] = 4;
    init_cpu.dar[8] = 0x4000; // A0
    init_cpu.dar[9] = 0x5000; // A1 (even on iter 0, 0x5003 odd on iter 1!)
    init_cpu.dar[15] = 0x8000; // SSP

    let (_, wasm_bytes) = compile_checked(&mut bus, 0x1000, &init_cpu);

    // Golden 68000 run until STOP in the Address Error handler.
    let mut golden_cpu = clone_cpu(&init_cpu);
    let mut golden_bus = bus.clone();
    let golden_res = golden_cpu.run_batch(&mut golden_bus, 100, &[]);
    assert_eq!(golden_res.exit, BatchExit::Stopped);
    assert_eq!(golden_cpu.pc, 0x3004);

    // Wasm run: must retire iteration 0 (3 insns) cleanly, then bail at 0x1000
    // on iteration 1 with A0 restored to 0x4002 (not 0x4004!).
    let res = run_wasm_once(&wasm_bytes, &init_cpu, &bus, 100, "fastmem", 0, &[], false);
    assert_eq!(res.retired, 3);
    assert_eq!(res.stopped, WASM_STOPPED_BAIL);
    assert_eq!(res.state.pc(), 0x1000);
    assert_eq!(
        res.state.a(0),
        0x4002,
        "A0 must be restored on 68000 odd-dst bail"
    );
    assert_eq!(res.state.a(1), 0x5003);

    // Hand off to CpuCore::run_batch to raise the exact 68000 Address Error.
    let mut handoff_cpu = clone_cpu(&init_cpu);
    res.state.apply_to_cpu(&mut handoff_cpu);
    let mut handoff_bus = bus.clone();
    handoff_bus.ram = res.ram;
    let handoff_res = handoff_cpu.run_batch(&mut handoff_bus, 100, &[]);
    assert_eq!(handoff_res.exit, BatchExit::Stopped);
    assert_cpu_parity(
        "68000-address-error-handoff",
        &WasmCpuState::from_cpu(&handoff_cpu),
        &golden_cpu,
    );
    assert_eq!(handoff_bus.ram, golden_bus.ram);
}

#[test]
fn mid_loop_self_modifying_code_invalidates_and_matches_interpreter() {
    check_self_modifying_code(true);
}

#[test]
fn self_modifying_code_without_epoch_matches_interpreter() {
    check_self_modifying_code(false);
}

fn check_self_modifying_code(tracked: bool) {
    let mut bus = TestBus::new(0x10000);
    // 0x1000:
    //   ADDQ.L #1, D0        (0x5280) -- overwritten on iter 2 to ADDQ.L #4, D0 (0x5880)!
    //   CMP.L  #3, D0        (0xB0BC, 0x0000, 0x0003)
    //   BNE.S  +4 (0x100E)   (0x6604)
    //   MOVE.W #$5880, (A0)  (0x30BC, 0x5880) -- SMC write to 0x1000!
    //   DBRA   D2, 0x1000    (0x51CA, 0xFFF0)
    //   STOP   #$2000        (0x4E72, 0x2000)
    bus.write_words(
        0x1000,
        &[
            0x5280, // 0x1000: ADDQ.L #1, D0
            0xB0BC, 0x0000, 0x0003, // 0x1002: CMP.L #3, D0
            0x6604, // 0x1008: BNE.S +4 -> 0x100E
            0x30BC, 0x5880, // 0x100A: MOVE.W #$5880, (A0)
            0x51CA, 0xFFF0, // 0x100E: DBRA D2, 0x1000 (0x1010 - 0x10 = 0x1000)
            0x4E72, 0x2000, // 0x1012: STOP #$2000
        ],
    );

    let mut init_cpu = CpuCore::new();
    init_cpu.set_cpu_type(CpuType::M68020);
    init_cpu.set_sr(0x2000);
    init_cpu.pc = 0x1000;
    init_cpu.dar[0] = 0;
    init_cpu.dar[2] = 9; // 10 iterations: 3 * (+1) + 7 * (+4) = 31!
    init_cpu.dar[8] = 0x1000;

    // Golden interpreter run.
    let mut golden_cpu = clone_cpu(&init_cpu);
    let mut golden_bus = bus.clone();
    let golden_res = golden_cpu.run_batch(&mut golden_bus, 500, &[]);
    assert_eq!(golden_res.exit, BatchExit::Stopped);
    assert_eq!(golden_cpu.dar[0], 31);

    // Run through WasmJitManager::run_batch with real Node.js execution!
    let mut cpu = clone_cpu(&init_cpu);
    let mut b = bus.clone();
    b.expose_tracked = tracked;
    let mut mgr = WasmJitManager::new(WasmJitConfig {
        hot_threshold: u32::MAX, // explicit install below
        max_pending: 4,
        max_installed: 16,
    });
    let job_id = mgr
        .queue_compile(0x1000, cpu.cpu_type, cpu.address_mask, &mut b)
        .unwrap();
    let jobs = mgr.take_pending_compiles();
    let wasm_bytes = jobs[0].wasm_bytes.clone();
    let outcome = mgr.complete_compile(
        job_id,
        WasmRegionHandle(0),
        &mut b,
        cpu.cpu_type,
        cpu.address_mask,
    );
    assert!(matches!(outcome, WasmInstallOutcome::Installed { .. }));

    let mut code_changed_seen = 0u64;
    let res = mgr.run_batch(
        &mut cpu,
        &mut b,
        500,
        &[],
        |_handle, state, ctx, _cpu, bus| {
            let mut tmp_cpu = CpuCore::new();
            tmp_cpu.set_cpu_type(CpuType::M68020);
            state.apply_to_cpu(&mut tmp_cpu);
            let r = run_wasm_once(
                &wasm_bytes,
                &tmp_cpu,
                bus,
                ctx.budget(),
                if tracked { "tracked-filter" } else { "fastmem" },
                ctx.epoch(),
                if tracked { &[1] } else { &[] },
                false,
            );
            code_changed_seen += r.code_changed_calls;
            *state = r.state;
            bus.ram = r.ram;
            if r.stopped == WASM_STOPPED_BAIL {
                bus.bump_epoch();
                ctx.as_bytes_mut()
                    [WasmExecCtx::OFF_STOPPED as usize..WasmExecCtx::OFF_STOPPED as usize + 4]
                    .copy_from_slice(&WASM_STOPPED_BAIL.to_le_bytes());
            }
            r.retired
        },
    );

    assert_eq!(res.exit, BatchExit::Stopped);
    assert_eq!(code_changed_seen > 0, tracked);
    assert_eq!(cpu.dar[0], golden_cpu.dar[0]);
    assert_eq!(
        mgr.installed_count(),
        0,
        "stale SMC region must be invalidated"
    );
    assert_eq!(mgr.take_retired_handles(), vec![WasmRegionHandle(0)]);
    assert_cpu_parity("mid-loop-smc", &WasmCpuState::from_cpu(&cpu), &golden_cpu);
    assert_eq!(b.ram, golden_bus.ram);
}

#[test]
fn end_to_end_manager_run_batch_async_compile_chaining_and_fallback() {
    let mut bus = TestBus::new(0x10000);
    // Two consecutive loops that chain directly from region 1 (0x1000) into
    // region 2, followed by STOP #$2000. Each loop has 140 ADDQ + 1 DBRA
    // (141 insns across two blocks since MAX_BLOCK_INSNS = 96), so
    // `141 + 141 = 282 > MAX_REGION_INSNS (256)` keeps them as two distinct
    // compiled regions that chain directly in `WasmJitManager::run_batch`.
    let mut loop1: Vec<u16> = vec![0x5280; 140]; // 140 * ADDQ.L #1, D0 (280 bytes: 0x1000..0x1118)
    // 0x1118: DBRA D1, 0x1000 -> disp = 0x1000 - 0x111A = -282 (0xFEE6)
    loop1.push(0x51C9);
    loop1.push(0xFEE6);
    bus.write_words(0x1000, &loop1);

    let region2_pc = 0x111Cu32;
    let mut loop2: Vec<u16> = vec![0x5480; 140]; // 140 * ADDQ.L #2, D0 (280 bytes: 0x111C..0x1234)
    // 0x1234: DBRA D2, 0x111C -> disp = 0x111C - 0x1236 = -282 (0xFEE6)
    loop2.push(0x51CA);
    loop2.push(0xFEE6);
    // 0x1238: STOP #$2000
    loop2.push(0x4E72);
    loop2.push(0x2000);
    bus.write_words(region2_pc, &loop2);

    let mut init_cpu = CpuCore::new();
    init_cpu.set_cpu_type(CpuType::M68020);
    init_cpu.set_sr(0x2000);
    init_cpu.pc = 0x1000;
    init_cpu.dar[0] = 0;
    init_cpu.dar[1] = 19; // 20 iterations * 140 = +2800
    init_cpu.dar[2] = 14; // 15 iterations * 280 = +4200 => total 7000

    let mut golden_cpu = clone_cpu(&init_cpu);
    let mut golden_bus = bus.clone();
    let golden_res = golden_cpu.run_batch(&mut golden_bus, 20_000, &[]);
    assert_eq!(golden_res.exit, BatchExit::Stopped);
    assert_eq!(golden_cpu.dar[0], 7000);

    // Phase 1: run cold with small budget so region 1 is auto-discovered,
    // and also pre-compile region 2 to test direct region-to-region chaining.
    let mut cpu = clone_cpu(&init_cpu);
    let mut b = bus.clone();
    let mut mgr = WasmJitManager::new(WasmJitConfig {
        hot_threshold: 2,
        max_pending: 8,
        max_installed: 16,
    });
    let mut modules: HashMap<u32, Vec<u8>> = HashMap::new();

    // Warm up cleanly for 4 full iterations (4 * 141 = 564 insns) so `cpu.pc`
    // returns to `0x1000`, then install both regions (1 and 2) so Phase 2
    // exercises direct region-1 -> region-2 chaining in one `run_batch` call.
    let warm = mgr.run_batch(&mut cpu, &mut b, 564, &[], |_, _, _, _, _| {
        unreachable!("no region installed during warmup")
    });
    assert_eq!(warm.exit, BatchExit::BudgetExhausted);
    assert_eq!(cpu.pc, 0x1000);
    let _ = mgr.queue_compile(0x1000, cpu.cpu_type, cpu.address_mask, &mut b);
    let _ = mgr.queue_compile(region2_pc, cpu.cpu_type, cpu.address_mask, &mut b);
    for (idx, job) in mgr.take_pending_compiles().into_iter().enumerate() {
        let h = WasmRegionHandle(idx as u32);
        modules.insert(h.0, job.wasm_bytes);
        let outcome = mgr.complete_compile(job.id, h, &mut b, cpu.cpu_type, cpu.address_mask);
        assert!(matches!(outcome, WasmInstallOutcome::Installed { .. }));
    }
    assert!(mgr.installed_count() >= 2);

    // Phase 2: finish the rest via WasmJitManager::run_batch!
    let finish = mgr.run_batch(
        &mut cpu,
        &mut b,
        20_000,
        &[],
        |handle, state, ctx, _cpu, bus| {
            let mut tmp_cpu = CpuCore::new();
            tmp_cpu.set_cpu_type(CpuType::M68020);
            state.apply_to_cpu(&mut tmp_cpu);
            let wasm = &modules[&handle.0];
            let r = run_wasm_once(wasm, &tmp_cpu, bus, ctx.budget(), "fastmem", 0, &[], false);
            *state = r.state;
            bus.ram = r.ram;
            r.retired
        },
    );
    assert_eq!(finish.exit, BatchExit::Stopped);
    assert_eq!(
        warm.instructions + finish.instructions,
        golden_res.instructions
    );
    assert_eq!(
        mgr.stats().region_runs,
        2,
        "expected exactly 2 chained Wasm region runs (region 1 -> region 2)"
    );
    assert_eq!(mgr.stats().region_instructions, 16 * 141 + 15 * 141);
    assert_cpu_parity("e2e-chaining", &WasmCpuState::from_cpu(&cpu), &golden_cpu);
}

#[test]
#[ignore]
fn bench_v8_wasm_vs_portable_interpreter() {
    use std::time::Instant;

    let run_bench = |name: &str,
                     code: &[u16],
                     init_fn: &dyn Fn(&mut CpuCore, &mut TestBus),
                     budget: u32,
                     iters: u32| {
        let mut bus = TestBus::new(0x40000);
        bus.write_words(0x1000, code);
        let mut init_cpu = CpuCore::new();
        init_cpu.set_cpu_type(CpuType::M68020);
        init_cpu.set_sr(0x2000);
        init_cpu.pc = 0x1000;
        init_fn(&mut init_cpu, &mut bus);

        let (_, wasm_bytes) = compile_checked(&mut bus, 0x1000, &init_cpu);

        let stop_pc = 0x1000u32 + ((code.len() - 2) as u32) * 2;
        // Warmup + measure Rust `CpuCore::run_batch` (with TrackedMem + store filter).
        let mut ref_bus = bus.clone();
        let mut ref_cpu = clone_cpu(&init_cpu);
        for _ in 0..5 {
            ref_cpu = clone_cpu(&init_cpu);
            ref_cpu.run_batch(&mut ref_bus, budget, &[stop_pc]);
        }
        let mut ref_retired = 0u64;
        let t0 = Instant::now();
        for _ in 0..iters {
            ref_cpu = clone_cpu(&init_cpu);
            let r = ref_cpu.run_batch(&mut ref_bus, budget, &[stop_pc]);
            ref_retired += u64::from(r.instructions);
        }
        let rust_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let rust_mips = (ref_retired as f64) / (rust_ms * 1000.0);

        for mode in ["fastmem", "tracked-filter"] {
            let state = WasmCpuState::from_cpu(&init_cpu);
            let payload = format!(
                "{{\"wasmHex\":\"{}\",\"stateHex\":\"{}\",\"guestHex\":\"{}\",\"filterHex\":\"{}\",\"guestBase\":0,\"budget\":{},\"memMode\":\"{}\",\"epoch\":0,\"warmup\":5,\"iters\":{}}}",
                to_hex(&wasm_bytes),
                to_hex(state.as_bytes()),
                to_hex(&bus.ram),
                to_hex(&bus.filter),
                budget,
                mode,
                iters,
            );
            let out = run_node("bench", &payload);
            let wasm_ms: f64 = out["elapsedMs"].parse().unwrap();
            let wasm_retired: u64 = out["totalRetired"].parse().unwrap();
            let mut final_state = WasmCpuState::new();
            final_state
                .as_bytes_mut()
                .copy_from_slice(&from_hex(&out["stateHex"]));
            assert_eq!(wasm_retired, ref_retired, "{name}/{mode} retired mismatch");
            assert_cpu_parity(&format!("{name}/{mode}"), &final_state, &ref_cpu);
            let wasm_mips = (wasm_retired as f64) / (wasm_ms * 1000.0);
            println!(
                "{name:<16} [{mode:<14}]: rust={rust_ms:7.2} ms ({rust_mips:6.1} MIPS) | v8-wasm={wasm_ms:6.2} ms ({wasm_mips:6.1} MIPS) | speedup={:.2}x",
                rust_ms / wasm_ms
            );
        }
    };

    // 1. Copy + Checksum (16,384 longs = 64 KiB, 5 insns/iter)
    run_bench(
        "copy_checksum",
        &[
            0x2218, 0xD081, 0xB383, 0x22C1, 0x51CA, 0xFFF6, 0x4E72, 0x2000,
        ],
        &|cpu, bus| {
            for i in 0..16384u32 {
                bus.write_u32_be(0x10000 + i * 4, i.wrapping_mul(0x9E37_79B9) ^ 0xA5A5_5A5A);
            }
            cpu.dar[0] = 0;
            cpu.dar[2] = 16383;
            cpu.dar[3] = 0x1234_5678;
            cpu.dar[8] = 0x10000;
            cpu.dar[9] = 0x20000;
        },
        100_000,
        200,
    );

    // 2. Diamond transparent-keyed pixel blit (32,768 bytes)
    //   0x1000: MOVE.B (A0)+, D1   (0x1218)
    //   0x1002: BEQ.S  +6 (0x100A) (0x6706)
    //   0x1004: EOR.B  D4, D1      (0xB901)
    //   0x1006: MOVE.B D1, (A1)+   (0x12C1)
    //   0x1008: BRA.S  +2 (0x100C) (0x6002)
    //   0x100A: ADDQ.L #1, A1      (0x5289)
    //   0x100C: DBRA   D2, 0x1000  (0x51CA, 0xFFF2)
    //   0x1010: STOP   #$2000      (0x4E72, 0x2000)
    run_bench(
        "diamond_blit",
        &[
            0x1218, 0x6706, 0xB901, 0x12C1, 0x6002, 0x5289, 0x51CA, 0xFFF2, 0x4E72, 0x2000,
        ],
        &|cpu, bus| {
            for i in 0..32768usize {
                bus.ram[0x10000 + i] = if (i & 3) == 0 { 0 } else { (i & 0xFF) as u8 };
            }
            cpu.dar[2] = 32767;
            cpu.dar[4] = 0x55;
            cpu.dar[8] = 0x10000;
            cpu.dar[9] = 0x20000;
        },
        300_000,
        100,
    );

    // 3. Register ALU + Shift + Multiply hash kernel (32,768 iters, 6 insns/iter)
    //   0x1000: ADD.L  D1, D0      (0xD081)
    //   0x1002: ROL.L  #5, D0      (0xEB98)
    //   0x1004: EOR.L  D2, D0      (0xB580)
    //   0x1006: MULU.W D3, D1      (0xC2C3)
    //   0x1008: ADDQ.L #7, D1      (0x5E81)
    //   0x100A: DBRA   D2, 0x1000  (0x51CA, 0xFFF4)
    //   0x100E: STOP   #$2000      (0x4E72, 0x2000)
    run_bench(
        "alu_hash",
        &[
            0xD081, 0xEB98, 0xB580, 0xC2C3, 0x5E81, 0x51CA, 0xFFF4, 0x4E72, 0x2000,
        ],
        &|cpu, _bus| {
            cpu.dar[0] = 0x811C_9DC5;
            cpu.dar[1] = 0x0100_0193;
            cpu.dar[2] = 32767;
            cpu.dar[3] = 0x0000_0101;
        },
        300_000,
        100,
    );
}

fn verify_differential(
    label: &str,
    init_cpu: &CpuCore,
    bus: &TestBus,
    entry_pc: u32,
    budget: u32,
    mode: &str,
) {
    let mut b_compile = bus.clone();
    let (_, wasm_bytes) = compile_checked(&mut b_compile, entry_pc, init_cpu);
    let res = run_wasm_once(&wasm_bytes, init_cpu, bus, budget, mode, 0, &[], false);
    assert!(res.retired > 0, "{label}: expected retired > 0");
    let mut golden_cpu = clone_cpu(init_cpu);
    let mut golden_bus = bus.clone();
    let golden_res = golden_cpu.run_batch(&mut golden_bus, res.retired, &[]);
    assert_eq!(
        golden_res.instructions, res.retired,
        "{label}: retired mismatch"
    );
    assert_cpu_parity(label, &res.state, &golden_cpu);
    assert_eq!(res.ram, golden_bus.ram, "{label}: RAM mismatch");
}

#[test]
fn differential_bsr_jsr_rts_link_unlk_pea_movem_and_jmp() {
    let mut bus = TestBus::new(0x10000);
    // Loop at 0x1000 calling leaf helpers via BSR.S (0x1020, LINK.W) and
    // JSR (d16, PC) (0x1040, LINK.L), exercising PEA / MOVEM.L -(A7) /
    // MOVEM.L (A7)+ / MOVEM.W (A1)+ (sign-ext) / UNLK / RTS, plus JMP (d16, PC)!
    //
    // 0x1000: BSR.S  0x1020           (0x611E)  ; 0x1002 + 0x1E = 0x1020, ret = 0x1002
    // 0x1002: JSR    0x1040(PC)       (0x4EBA, 0x003C) ; 0x1004 + 0x3C = 0x1040, ret = 0x1006
    // 0x1006: MOVEM.W (A1)+, D4-D5    (0x4CD9, 0x0030) ; mask D4|D5 = 0x0030
    // 0x100A: ADD.L  D4, D0           (0xD084)
    // 0x100C: ADD.L  D5, D0           (0xD085)
    // 0x100E: SUBQ.W #1, D7           (0x5347)
    // 0x1010: BEQ.S  0x1018           (0x6706)  ; 0x1012 + 6 = 0x1018
    // 0x1012: JMP    (d16, PC)        (0x4EFA, 0xFFEC) ; 0x1014 - 20 = 0x1000
    // 0x1016: NOP                     (0x4E71)
    // 0x1018: STOP   #$2000           (0x4E72, 0x2000)
    bus.write_words(
        0x1000,
        &[
            0x611E, 0x4EBA, 0x003C, 0x4CD9, 0x0030, 0xD084, 0xD085, 0x5347, 0x6706, 0x4EFA, 0xFFEC,
            0x4E71, 0x4E72, 0x2000,
        ],
    );
    // Helper 1 at 0x1020 (LINK.W):
    // 0x1020: LINK.W A6, #-8          (0x4E56, 0xFFF8)
    // 0x1024: MOVEM.L D1-D3, -(A7)    (0x48E7, 0x7000) ; PreDec: D0=bit15, D1=bit14, D2=bit13, D3=bit12 -> 0x7000
    // 0x1028: PEA    4(A0)            (0x4868, 0x0004)
    // 0x102C: MOVE.L (A7)+, D1        (0x221F)
    // 0x102E: ADD.L  D1, D0           (0xD081)
    // 0x1030: ADDQ.L #3, D2           (0x5682)
    // 0x1032: ADD.L  D2, D0           (0xD082)
    // 0x1034: MOVEM.L (A7)+, D1-D3    (0x4CDF, 0x000E) ; PostInc: D1=bit1, D2=bit2, D3=bit3 -> 0x000E
    // 0x1038: UNLK   A6               (0x4E5E)
    // 0x103A: RTS                     (0x4E75)
    bus.write_words(
        0x1020,
        &[
            0x4E56, 0xFFF8, 0x48E7, 0x7000, 0x4868, 0x0004, 0x221F, 0xD081, 0x5682, 0xD082, 0x4CDF,
            0x000E, 0x4E5E, 0x4E75,
        ],
    );
    // Helper 2 at 0x1040 (68020+ LINK.L):
    // 0x1040: LINK.L A5, #-16         (0x480D, 0xFFFF, 0xFFF0)
    // 0x1046: ADDQ.L #5, D0           (0x5A80)
    // 0x1048: UNLK   A5               (0x4E5D)
    // 0x104A: RTS                     (0x4E75)
    bus.write_words(0x1040, &[0x480D, 0xFFFF, 0xFFF0, 0x5A80, 0x4E5D, 0x4E75]);
    // Populate negative & positive 16-bit words at 0x4000 for MOVEM.W sign-extension check.
    bus.write_words(
        0x4000,
        &[
            0xFFFE, 0x0010, 0x8000, 0x7FFF, 0xFFFF, 0x0001, 0x1234, 0xFEDC,
        ],
    );

    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(CpuType::M68020);
    cpu.set_sr(0x2000);
    cpu.pc = 0x1000;
    cpu.dar[0] = 0x100;
    cpu.dar[1] = 0x1111_1111;
    cpu.dar[2] = 0x2222_2222;
    cpu.dar[3] = 0x3333_3333;
    cpu.dar[7] = 4; // 4 iterations
    cpu.dar[8] = 0x5000; // A0
    cpu.dar[9] = 0x4000; // A1
    cpu.dar[14] = 0x8800; // A6
    cpu.dar[15] = 0x9000; // A7 (SP)

    let region = build_region(&mut bus, 0x1000, cpu.cpu_type, cpu.address_mask)
        .expect("BSR/RTS/MOVEM/LINK/UNLK/PEA/JMP loop must build a single cyclic region");
    assert!(
        region.blocks.len() >= 3,
        "region must inline helper + return continuation (blocks={})",
        region.blocks.len()
    );

    for mode in ["fastmem", "tracked-filter", "helpers-only"] {
        verify_differential(&format!("call-movem-{mode}"), &cpu, &bus, 0x1000, 200, mode);
    }
}

#[test]
fn differential_div_mull_addx_subx_negx_cmpm_scc_mem() {
    let mut bus = TestBus::new(0x10000);
    // 0x1000: DIVU.W D1, D0             (0x80C1)
    // 0x1002: DIVS.W D2, D3             (0x87C2)
    // 0x1004: MULU.L D1, D4             (0x4C01, 0x4000) ; 32-bit unsigned
    // 0x1008: MULS.L D2, D5:D4          (0x4C02, 0x4C05) ; 64-bit signed (wide=1, signed=1, dl=4, dh=5)
    // 0x100C: ADDX.L D1, D4             (0xD981)
    // 0x100E: SUBX.W D2, D5             (0x9B42)
    // 0x1010: NEGX.B D4                 (0x4004)
    // 0x1012: CMPM.W (A0)+, (A1)+       (0xB348)
    // 0x1014: SGE    (A2)+              (0x5CDA)
    // 0x1016: ADDX.W -(A3), -(A4)       (0xD94B)
    // 0x1018: DBRA   D7, 0x1000         (0x51CF, 0xFFE6) ; 0x101A - 26 = 0x1000
    // 0x101C: STOP   #$2000             (0x4E72, 0x2000)
    bus.write_words(
        0x1000,
        &[
            0x80C1, 0x87C2, 0x4C01, 0x4000, 0x4C02, 0x4C05, 0xD981, 0x9B42, 0x4004, 0xB348, 0x5CDA,
            0xD94B, 0x51CF, 0xFFE6, 0x4E72, 0x2000,
        ],
    );
    bus.write_words(0x3000, &[0x0010, 0xFFFF, 0x0020, 0x8000, 0x1234, 0x5678]);
    bus.write_words(0x3100, &[0x0005, 0xFFFF, 0x0030, 0x7FFF, 0x1234, 0x5678]);
    bus.write_words(0x3300, &[0xFFFF, 0x0001, 0x7FFF, 0x8000, 0x0000, 0x0000]);
    bus.write_words(0x3400, &[0x0001, 0xFFFF, 0x0001, 0x8000, 0x0000, 0x0000]);

    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(CpuType::M68040);
    cpu.set_sr(0x2014); // X=1, Z=1
    cpu.pc = 0x1000;
    cpu.dar[0] = 0x0005_4321; // DIVU dividend (will overflow on iter 1, succeed after!)
    cpu.dar[1] = 0x0000_0007;
    cpu.dar[2] = 0xFFFF_FFF3; // -13
    cpu.dar[3] = 0xFFFF_F000; // -4096
    cpu.dar[4] = 0x1234_5678;
    cpu.dar[5] = 0x9ABC_DEF0;
    cpu.dar[7] = 4; // 5 iterations
    cpu.dar[8] = 0x3000; // A0
    cpu.dar[9] = 0x3100; // A1
    cpu.dar[10] = 0x3200; // A2
    cpu.dar[11] = 0x330C; // A3
    cpu.dar[12] = 0x340C; // A4

    for mode in ["fastmem", "tracked-filter"] {
        verify_differential(
            &format!("div-mull-addx-{mode}"),
            &cpu,
            &bus,
            0x1000,
            200,
            mode,
        );
    }
}

#[test]
fn differential_roxl_roxr_and_memory_shifts() {
    let mut bus = TestBus::new(0x10000);
    // Test ROXL/ROXR with immediate, dynamic, zero, and ring-multiple counts,
    // plus all 8 1-bit Word memory shifts on (A0).
    // 0x1000: ROXL.B D1, D0    (0xE330)  ; cnt in D1 (tests 0, 9, 1, 8, ...)
    // 0x1002: ROXR.W D1, D2    (0xE272)
    // 0x1004: ROXL.L #5, D3    (0xEB93)
    // 0x1006: ROXR.L D1, D3    (0xE2B3)
    // 0x1008: ASL.W  (A0)      (0xE1D0)
    // 0x100A: ASR.W  (A0)      (0xE0D0)
    // 0x100C: LSL.W  (A0)      (0xE3D0)
    // 0x100E: LSR.W  (A0)      (0xE2D0)
    // 0x1010: ROXL.W (A0)      (0xE5D0)
    // 0x1012: ROXR.W (A0)      (0xE4D0)
    // 0x1014: ROL.W  (A0)      (0xE7D0)
    // 0x1016: ROR.W  (A0)      (0xE6D0)
    // 0x1018: ADDQ.L #3, D1    (0x5681)
    // 0x101A: DBRA   D7, 0x1000 (0x51CF, 0xFFE4) ; 0x101C - 28 = 0x1000
    // 0x101E: STOP   #$2000    (0x4E72, 0x2000)
    bus.write_words(
        0x1000,
        &[
            0xE330, 0xE272, 0xEB93, 0xE2B3, 0xE1D0, 0xE0D0, 0xE3D0, 0xE2D0, 0xE5D0, 0xE4D0, 0xE7D0,
            0xE6D0, 0x5681, 0x51CF, 0xFFE4, 0x4E72, 0x2000,
        ],
    );
    bus.write_words(0x4000, &[0xA55A]);

    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(CpuType::M68020);
    cpu.set_sr(0x2010); // X=1
    cpu.pc = 0x1000;
    cpu.dar[0] = 0x1234_56B2;
    cpu.dar[1] = 0; // starts at 0, steps by 3 (0, 3, 6, 9, 12, 15, 18, ... 33, ...)
    cpu.dar[2] = 0x8001_F0F0;
    cpu.dar[3] = 0xCAFE_BABE;
    cpu.dar[7] = 19; // 20 iterations covering 0, 9, 18, 27, 33, 51, etc.
    cpu.dar[8] = 0x4000;

    verify_differential("roxl-roxr-memshift", &cpu, &bus, 0x1000, 400, "fastmem");
}

#[test]
fn even_length_loop_auto_discovery_without_phase_aliasing() {
    // Regression test: previously PROFILE_SLICE_INSNS = 32 phase-aliased with
    // every even-length loop (e.g. 4 insns: gcd(32, 4) == 4), preventing
    // discovery of loop head 0x1000 when entered at 0x0FFE or another phase.
    let mut bus = TestBus::new(0x10000);
    // 0x0FFE: NOP              (0x4E71)  ; odd phase offset before loop!
    // 0x1000: ADDQ.L #1, D0    (0x5280)
    // 0x1002: ADDQ.L #2, D0    (0x5480)
    // 0x1004: ADDQ.L #3, D0    (0x5680)
    // 0x1006: DBRA   D1, 0x1000 (0x51C9, 0xFFF8)  ; 4-instruction loop!
    // 0x100A: STOP   #$2000    (0x4E72, 0x2000)
    bus.write_words(
        0x0FFE,
        &[
            0x4E71, 0x5280, 0x5480, 0x5680, 0x51C9, 0xFFF8, 0x4E72, 0x2000,
        ],
    );

    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(CpuType::M68020);
    cpu.set_sr(0x2000);
    cpu.pc = 0x0FFE;
    cpu.dar[0] = 0;
    cpu.dar[1] = 200;

    let mut mgr = WasmJitManager::new(WasmJitConfig {
        hot_threshold: 8,
        max_pending: 4,
        max_installed: 8,
    });
    let res = mgr.run_batch(&mut cpu, &mut bus, 100, &[], |_, _, _, _, _| {
        unreachable!("no region installed yet")
    });
    assert_eq!(res.exit, BatchExit::BudgetExhausted);
    let jobs = mgr.take_pending_compiles();
    assert_eq!(jobs.len(), 1, "4-insn loop head must be discovered cleanly");
    assert_eq!(
        jobs[0].entry_pc, 0x1000,
        "backward-branch hook must discover the exact loop head 0x1000, not a mid-loop PC"
    );
}

#[test]
fn div_zero_and_movem_filtered_bail_preserve_exact_state() {
    // 1. DIVU.W #0, D0 inside a loop must bail cleanly to the interpreter so
    // the exact zero-divide exception is taken (and A0 is not double-incremented).
    let mut bus = TestBus::new(0x10000);
    // Set vector 5 (zero divide) at 0x0014 -> 0x2000 (STOP #$2000)
    bus.write_u32_be(0x0014, 0x2000);
    bus.write_words(0x2000, &[0x4E72, 0x2000]);
    // 0x1000: DIVU.W (A0)+, D0  (0x80D8)
    // 0x1002: DBRA   D1, 0x1000 (0x51C9, 0xFFFC)
    bus.write_words(0x1000, &[0x80D8, 0x51C9, 0xFFFC]);
    bus.write_words(0x4000, &[0x0003, 0x0002, 0x0000, 0x0005]); // 3rd divisor is 0!

    let mut init_cpu = CpuCore::new();
    init_cpu.set_cpu_type(CpuType::M68020);
    init_cpu.set_sr(0x2000);
    init_cpu.pc = 0x1000;
    init_cpu.dar[0] = 60;
    init_cpu.dar[1] = 3;
    init_cpu.dar[8] = 0x4000;
    init_cpu.dar[15] = 0x9000;

    let mut golden_cpu = clone_cpu(&init_cpu);
    let mut golden_bus = bus.clone();
    let golden_res = golden_cpu.run_batch(&mut golden_bus, 100, &[]);
    assert_eq!(golden_res.exit, BatchExit::Stopped);

    let mut cpu = clone_cpu(&init_cpu);
    let mut b = bus.clone();
    let mut mgr = WasmJitManager::new(WasmJitConfig::default());
    let job_id = mgr
        .queue_compile(0x1000, cpu.cpu_type, cpu.address_mask, &mut b)
        .expect("DIVU loop compiles");
    let job = mgr.take_pending_compiles().pop().unwrap();
    let h = WasmRegionHandle(1);
    assert!(matches!(
        mgr.complete_compile(job_id, h, &mut b, cpu.cpu_type, cpu.address_mask),
        WasmInstallOutcome::Installed { .. }
    ));

    let res = mgr.run_batch(&mut cpu, &mut b, 100, &[], |_, state, ctx, _, bus| {
        let mut tmp_cpu = CpuCore::new();
        tmp_cpu.set_cpu_type(CpuType::M68020);
        state.apply_to_cpu(&mut tmp_cpu);
        let r = run_wasm_once(
            &job.wasm_bytes,
            &tmp_cpu,
            bus,
            ctx.budget(),
            "tracked-filter",
            ctx.epoch(),
            &[],
            false,
        );
        *state = r.state;
        let off = WasmExecCtx::OFF_STOPPED as usize;
        ctx.as_bytes_mut()[off..off + 4].copy_from_slice(&r.stopped.to_le_bytes());
        bus.ram = r.ram;
        r.retired
    });
    assert_eq!(res.exit, BatchExit::Stopped);
    assert_eq!(res.instructions, golden_res.instructions);
    assert_cpu_parity("div-zero-bail", &WasmCpuState::from_cpu(&cpu), &golden_cpu);
    assert_eq!(b.ram, golden_bus.ram);

    // 2. MOVEM.L reg->mem onto a filtered page must bail cleanly BEFORE
    // mutating any register or memory byte (zero partial/duplicate writes), and
    // end-to-end execution through `WasmJitManager::run_batch` must produce
    // exact write_log, register, and RAM parity with the interpreter.
    let mut mbus = TestBus::new(0x10000);
    mbus.log_writes = true;
    // Mark page 0x5000 >> 12 (page 5) as filtered (simulating screen framebuffer).
    mbus.filter[1 + 5] = 1;
    // 0x1000: MOVEM.L D0-D2, -(A0) (0x48E0, 0xE000) ; PreDec: bit15=D0, bit14=D1, bit13=D2
    // 0x1004: DBRA    D7, 0x1000   (0x51CF, 0xFFFA)
    // 0x1008: STOP    #$2000       (0x4E72, 0x2000)
    mbus.write_words(0x1000, &[0x48E0, 0xE000, 0x51CF, 0xFFFA, 0x4E72, 0x2000]);

    let mut mcpu = CpuCore::new();
    mcpu.set_cpu_type(CpuType::M68020);
    mcpu.set_sr(0x2000);
    mcpu.pc = 0x1000;
    mcpu.dar[0] = 0x1122_3344;
    mcpu.dar[1] = 0x5566_7788;
    mcpu.dar[2] = 0x99AA_BBCC;
    mcpu.dar[7] = 2; // 3 iterations
    mcpu.dar[8] = 0x5100; // A0 on filtered page 5

    let (_, mwasm) = compile_checked(&mut mbus, 0x1000, &mcpu);
    let mres = run_wasm_once(&mwasm, &mcpu, &mbus, 100, "tracked-filter", 0, &[], true);
    assert_eq!(mres.stopped, WASM_STOPPED_BAIL);
    assert_eq!(mres.retired, 0);
    assert_eq!(
        mres.write_calls, 0,
        "filtered MOVEM must bail with zero bus writes"
    );
    assert_eq!(
        mres.state.a(0),
        0x5100,
        "A0 must be untouched on pre-mutation bail"
    );
    assert_eq!(
        mres.ram, mbus.ram,
        "RAM must be untouched on pre-mutation bail"
    );

    let mut mgolden_cpu = clone_cpu(&mcpu);
    let mut mgolden_bus = mbus.clone();
    let mgolden_res = mgolden_cpu.run_batch(&mut mgolden_bus, 100, &[]);
    assert_eq!(mgolden_res.exit, BatchExit::Stopped);

    let mut mmgr = WasmJitManager::new(WasmJitConfig::default());
    let mut mrun_cpu = clone_cpu(&mcpu);
    let mut mrun_bus = mbus.clone();
    let mjob_id = mmgr
        .queue_compile(
            0x1000,
            mrun_cpu.cpu_type,
            mrun_cpu.address_mask,
            &mut mrun_bus,
        )
        .expect("MOVEM loop compiles");
    let mjob = mmgr.take_pending_compiles().pop().unwrap();
    assert!(matches!(
        mmgr.complete_compile(
            mjob_id,
            WasmRegionHandle(2),
            &mut mrun_bus,
            mrun_cpu.cpu_type,
            mrun_cpu.address_mask
        ),
        WasmInstallOutcome::Installed { .. }
    ));
    let mrun_res = mmgr.run_batch(
        &mut mrun_cpu,
        &mut mrun_bus,
        100,
        &[],
        |_, state, ctx, _, b| {
            let mut tmp_cpu = CpuCore::new();
            tmp_cpu.set_cpu_type(CpuType::M68020);
            state.apply_to_cpu(&mut tmp_cpu);
            let r = run_wasm_once(
                &mjob.wasm_bytes,
                &tmp_cpu,
                b,
                ctx.budget(),
                "tracked-filter",
                ctx.epoch(),
                &[],
                true,
            );
            *state = r.state;
            let off = WasmExecCtx::OFF_STOPPED as usize;
            ctx.as_bytes_mut()[off..off + 4].copy_from_slice(&r.stopped.to_le_bytes());
            b.ram = r.ram;
            b.write_log.extend(r.write_log);
            r.retired
        },
    );
    assert_eq!(mrun_res.exit, BatchExit::Stopped);
    assert_eq!(mrun_res.instructions, mgolden_res.instructions);
    assert_cpu_parity(
        "movem-filtered-e2e",
        &WasmCpuState::from_cpu(&mrun_cpu),
        &mgolden_cpu,
    );
    assert_eq!(mrun_bus.ram, mgolden_bus.ram);
    assert_eq!(
        mrun_bus.write_log, mgolden_bus.write_log,
        "end-to-end filtered MOVEM write_log must match interpreter verbatim"
    );
}

#[test]
fn acyclic_bsr_rts_declined_post_loop_tail_pruned_and_m68000_scc_mem_declined() {
    // 1. Acyclic `BSR helper; RTS` must NOT form a spurious self-loop on the outer RTS.
    let mut bus = TestBus::new(0x10000);
    // 0x1000: BSR.S 0x1010 (0x610E) ; ret = 0x1002
    // 0x1002: ADDQ.L #2, D0 (0x5480)
    // 0x1004: RTS           (0x4E75)
    bus.write_words(0x1000, &[0x610E, 0x5480, 0x4E75]);
    // 0x1010: ADDQ.L #1, D0 (0x5280)
    // 0x1012: RTS           (0x4E75)
    bus.write_words(0x1010, &[0x5280, 0x4E75]);
    assert!(
        build_region(&mut bus, 0x1000, CpuType::M68020, u32::MAX).is_none(),
        "acyclic BSR+RTS must be declined instead of forming a spurious RTS self-loop"
    );

    // 2. A loop followed by a post-loop `BSR cleanup; RTS` exit tail must prune
    // the post-loop call/cleanup/RTS blocks.
    let mut bus2 = TestBus::new(0x10000);
    // 0x1000: ADDQ.L #1, D0        (0x5280)
    // 0x1002: DBRA   D1, 0x1000    (0x51C9, 0xFFFC)
    // 0x1006: BSR.S  0x1020        (0x6118) ; 0x1008 + 0x18 = 0x1020
    // 0x1008: RTS                  (0x4E75)
    bus2.write_words(0x1000, &[0x5280, 0x51C9, 0xFFFC, 0x6118, 0x4E75]);
    bus2.write_words(0x1020, &[0x5480, 0x4E75]);
    let region2 = build_region(&mut bus2, 0x1000, CpuType::M68020, u32::MAX)
        .expect("loop before post-loop BSR+RTS should still build");
    assert_eq!(
        region2.blocks.len(),
        1,
        "post-loop BSR cleanup + RTS exit tail must be pruned (blocks={:?})",
        region2
            .blocks
            .iter()
            .map(|b| b.start_pc)
            .collect::<Vec<_>>()
    );
    assert_eq!(region2.blocks[0].start_pc, 0x1000);

    // 3. M68000 `Scc <mem>` must be declined (68000 performs a dummy read before write),
    // while `M68020` accepts it.
    let mut bus3 = TestBus::new(0x10000);
    // 0x1000: SEQ (A0)             (0x57D0)
    // 0x1002: DBRA D1, 0x1000      (0x51C9, 0xFFFC)
    bus3.write_words(0x1000, &[0x57D0, 0x51C9, 0xFFFC]);
    assert!(
        build_region(&mut bus3, 0x1000, CpuType::M68000, 0x00FF_FFFF).is_none(),
        "68000 Scc <mem> must be declined to preserve dummy-read observer parity"
    );
    assert!(
        build_region(&mut bus3, 0x1000, CpuType::M68020, u32::MAX).is_some(),
        "68020+ Scc <mem> should compile cleanly"
    );
}

#[test]
fn div_min_neg1_and_mull_dh_eq_dl_cpu_model_parity() {
    let mut bus = TestBus::new(0x10000);
    // 0x1000: DIVS.W D1, D0        (0x81C1) ; tests i32::MIN / -1 overflow guard
    // 0x1002: MULU.L D2, D3:D3     (0x4C02, 0x3403) ; wide unsigned Dh == Dl == D3
    // 0x1006: MULS.L D2, D4:D4     (0x4C02, 0x4C04) ; wide signed Dh == Dl == D4
    // 0x100A: DBRA   D7, 0x1000    (0x51CF, 0xFFF4)
    // 0x100E: STOP   #$2000        (0x4E72, 0x2000)
    bus.write_words(
        0x1000,
        &[
            0x81C1, 0x4C02, 0x3403, 0x4C02, 0x4C04, 0x51CF, 0xFFF4, 0x4E72, 0x2000,
        ],
    );

    for cpu_type in [CpuType::M68020, CpuType::M68040] {
        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(cpu_type);
        cpu.set_sr(0x2000);
        cpu.pc = 0x1000;
        cpu.dar[0] = 0x8000_0000; // i32::MIN
        cpu.dar[1] = 0x0000_FFFF; // -1 as i16
        cpu.dar[2] = 0x8000_0003;
        cpu.dar[3] = 0x0000_0010;
        cpu.dar[4] = 0xFFFF_FFF0;
        cpu.dar[7] = 2;
        verify_differential(
            &format!("div-min-mull-dh-eq-dl-{cpu_type:?}"),
            &cpu,
            &bus,
            0x1000,
            100,
            "fastmem",
        );
    }
}

#[test]
fn short_run_region_is_demoted_after_sample_window() {
    // A loop that runs only 2 instructions per entry (1 iteration then exits)
    // should be demoted after 32 sampled runs so it does not thrash the Wasm boundary.
    let mut bus = TestBus::new(0x10000);
    // 0x1000: ADDQ.L #1, D0        (0x5280)
    // 0x1002: DBRA   D1, 0x1000    (0x51C9, 0xFFFC)
    // 0x1006: MOVEQ  #0, D1        (0x7200)  ; resets D1=0 -> 1 iter next time!
    // 0x1008: DBRA   D2, 0x1000    (0x51CA, 0xFFF6) ; outer loop (unsupported? No, only compile 0x1000 with STOP barrier!)
    // Put a STOP/illegal barrier? Simpler: drive `mgr.run_batch` 40 times at 0x1000 with D1=0!
    bus.write_words(0x1000, &[0x5280, 0x51C9, 0xFFFC, 0x4E72, 0x2000]);

    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(CpuType::M68020);
    cpu.set_sr(0x2000);
    cpu.pc = 0x1000;

    let mut mgr = WasmJitManager::new(WasmJitConfig::default());
    let job_id = mgr
        .queue_compile(0x1000, cpu.cpu_type, cpu.address_mask, &mut bus)
        .expect("short loop compiles");
    let job = mgr.take_pending_compiles().pop().unwrap();
    let h = WasmRegionHandle(7);
    assert!(matches!(
        mgr.complete_compile(job_id, h, &mut bus, cpu.cpu_type, cpu.address_mask),
        WasmInstallOutcome::Installed { .. }
    ));

    for _ in 0..40 {
        cpu.pc = 0x1000;
        cpu.stopped = 0;
        cpu.dar[1] = 0; // 1 iteration -> 2 retired insns per call (< 64 avg!)
        let res = mgr.run_batch(&mut cpu, &mut bus, 256, &[], |_, state, ctx, _, b| {
            let mut tmp_cpu = CpuCore::new();
            tmp_cpu.set_cpu_type(CpuType::M68020);
            state.apply_to_cpu(&mut tmp_cpu);
            let r = run_wasm_once(
                &job.wasm_bytes,
                &tmp_cpu,
                b,
                ctx.budget(),
                "fastmem",
                0,
                &[],
                false,
            );
            *state = r.state;
            let off = WasmExecCtx::OFF_STOPPED as usize;
            ctx.as_bytes_mut()[off..off + 4].copy_from_slice(&r.stopped.to_le_bytes());
            r.retired
        });
        assert_eq!(res.exit, BatchExit::Stopped);
    }

    assert_eq!(
        mgr.installed_count(),
        0,
        "2-insn/run region must be demoted after the 32-run sample window"
    );
    assert_eq!(mgr.stats().region_runs, 32);
    assert_eq!(mgr.take_retired_handles(), vec![h]);
}
