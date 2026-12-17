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
    // region 2 (0x1064), followed by STOP #$2000! Each loop has 48 ADDQ + 1 DBRA
    // (49 insns), so `49 + 49 = 98 > MAX_REGION_INSNS (96)` keeps them as two
    // distinct compiled regions that chain directly in `WasmJitManager::run_batch`.
    let mut loop1: Vec<u16> = vec![0x5280; 48]; // 48 * ADDQ.L #1, D0 (96 bytes: 0x1000..0x1060)
    // 0x1060: DBRA D1, 0x1000 -> disp = 0x1000 - 0x1062 = -98 (0xFF9E)
    loop1.push(0x51C9);
    loop1.push(0xFF9E);
    bus.write_words(0x1000, &loop1);

    let region2_pc = 0x1064u32;
    let mut loop2: Vec<u16> = vec![0x5480; 48]; // 48 * ADDQ.L #2, D0 (96 bytes: 0x1064..0x10C4)
    // 0x10C4: DBRA D2, 0x1064 -> disp = 0x1064 - 0x10C6 = -98 (0xFF9E)
    loop2.push(0x51CA);
    loop2.push(0xFF9E);
    // 0x10C8: STOP #$2000
    loop2.push(0x4E72);
    loop2.push(0x2000);
    bus.write_words(region2_pc, &loop2);

    let mut init_cpu = CpuCore::new();
    init_cpu.set_cpu_type(CpuType::M68020);
    init_cpu.set_sr(0x2000);
    init_cpu.pc = 0x1000;
    init_cpu.dar[0] = 0;
    init_cpu.dar[1] = 19; // 20 iterations * 48 = +960
    init_cpu.dar[2] = 14; // 15 iterations * 96 = +1440 => total 2400

    let mut golden_cpu = clone_cpu(&init_cpu);
    let mut golden_bus = bus.clone();
    let golden_res = golden_cpu.run_batch(&mut golden_bus, 10_000, &[]);
    assert_eq!(golden_res.exit, BatchExit::Stopped);
    assert_eq!(golden_cpu.dar[0], 2400);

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

    // Warm up cleanly for 4 full iterations (4 * 49 = 196 insns) so `cpu.pc`
    // returns to `0x1000`, then install both regions (1 and 2) so Phase 2
    // exercises direct region-1 -> region-2 chaining in one `run_batch` call.
    let warm = mgr.run_batch(&mut cpu, &mut b, 196, &[], |_, _, _, _, _| {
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
        10_000,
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
    assert_eq!(mgr.stats().region_instructions, 16 * 49 + 15 * 49);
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
