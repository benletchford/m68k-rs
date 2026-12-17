import { performance } from 'node:perf_hooks';

// Layout constants matching src/jit_wasm/abi.rs.
const STATE_SIZE = 104;
const CTX_SIZE = 48;
const OFF_BUDGET = 0;
const OFF_RAM_PTR = 4;
const OFF_RAM_BASE = 8;
const OFF_RAM_LEN = 12;
const OFF_STORE_FILTER_PTR = 16;
const OFF_RAM_READONLY = 20;
const OFF_STOP_PC = 24;
const OFF_STOPPED = 28;
const OFF_CALLED_MEMORY = 32;
const OFF_EPOCH = 40;

const FAULT = 1n << 32n;

// Linear memory map inside WebAssembly.Memory (initial = 32 pages = 2 MiB):
//   0x001000: WasmCpuState (104 B)
//   0x001200: WasmExecCtx  (48 B)
//   0x002000: tracked_store_filter bytes (up to 56 KiB)
//   0x010000: Guest RAM window
const STATE_PTR = 0x1000;
const CTX_PTR = 0x1200;
const FILTER_PTR = 0x2000;
const GUEST_LINEAR_BASE = 0x10000;

function readPayload() {
  return new Promise((resolve, reject) => {
    const chunks = [];
    process.stdin.on('data', (c) => chunks.push(c));
    process.stdin.on('end', () => {
      try {
        resolve(JSON.parse(Buffer.concat(chunks).toString('utf8')));
      } catch (err) {
        reject(err);
      }
    });
    process.stdin.on('error', reject);
  });
}

function fromHex(hex) {
  return new Uint8Array(Buffer.from(hex, 'hex'));
}

function makeHostEnv(memory, config) {
  const view = new DataView(memory.buffer);
  const u8 = new Uint8Array(memory.buffer);
  const guestBase = (config.guestBase ?? 0) >>> 0;
  const guestLen = config.guestLen >>> 0;
  const faultAddr = config.faultAddr === undefined || config.faultAddr === null
    ? null
    : (config.faultAddr >>> 0);
  const codePages = new Set(config.codePages ?? []);
  let currentEpoch = BigInt(config.epoch ?? 0);
  let readCalls = 0;
  let writeCalls = 0;
  let codeChangedCalls = 0;
  const writeLog = [];

  function guestOffset(addr, size) {
    const a = addr >>> 0;
    if (a < guestBase) return -1;
    const rel = a - guestBase;
    if (rel + size > guestLen) return -1;
    return GUEST_LINEAR_BASE + rel;
  }

  function readHelper(size, readFn) {
    return (ctx, addr) => {
      readCalls += 1;
      const a = addr >>> 0;
      if (faultAddr !== null && a === faultAddr) {
        return FAULT;
      }
      const off = guestOffset(a, size);
      if (off < 0) {
        return FAULT;
      }
      return BigInt(readFn(off) >>> 0);
    };
  }

  function writeHelper(size, writeFn) {
    return (ctx, addr, val) => {
      writeCalls += 1;
      const a = addr >>> 0;
      if (faultAddr !== null && a === faultAddr) {
        return FAULT;
      }
      const off = guestOffset(a, size);
      if (off < 0) {
        return FAULT;
      }
      writeFn(off, val >>> 0);
      if (config.logWrites) {
        writeLog.push(`${a}:${size}:${val >>> 0}`);
      }
      const firstPage = a >>> 12;
      const lastPage = ((a + size - 1) >>> 0) >>> 12;
      if (codePages.has(firstPage) || codePages.has(lastPage)) {
        currentEpoch += 1n;
      }
      return 0n;
    };
  }

  function code_changed(ctx) {
    codeChangedCalls += 1;
    view.setUint32(ctx + OFF_CALLED_MEMORY, 0, true);
    const entered = view.getBigUint64(ctx + OFF_EPOCH, true);
    return currentEpoch !== entered ? 1 : 0;
  }

  return {
    imports: {
      env: {
        memory,
        read_u8: readHelper(1, (off) => u8[off]),
        read_u16: readHelper(2, (off) => view.getUint16(off, false)),
        read_u32: readHelper(4, (off) => view.getUint32(off, false)),
        write_u8: writeHelper(1, (off, v) => { u8[off] = v & 0xff; }),
        write_u16: writeHelper(2, (off, v) => { view.setUint16(off, v & 0xffff, false); }),
        write_u32: writeHelper(4, (off, v) => { view.setUint32(off, v >>> 0, false); }),
        code_changed,
      },
    },
    getMetrics() {
      return {
        readCalls,
        writeCalls,
        codeChangedCalls,
        writeLog,
        currentEpoch: Number(currentEpoch),
      };
    },
  };
}

function configureCtx(memory, payload, guestLen) {
  const view = new DataView(memory.buffer);
  new Uint8Array(memory.buffer, CTX_PTR, CTX_SIZE).fill(0);
  view.setUint32(CTX_PTR + OFF_BUDGET, payload.budget >>> 0, true);

  const memMode = payload.memMode ?? 'fastmem';
  if (memMode === 'fastmem') {
    view.setUint32(CTX_PTR + OFF_RAM_PTR, GUEST_LINEAR_BASE, true);
    view.setUint32(CTX_PTR + OFF_RAM_BASE, (payload.guestBase ?? 0) >>> 0, true);
    view.setUint32(CTX_PTR + OFF_RAM_LEN, guestLen >>> 0, true);
    view.setUint32(CTX_PTR + OFF_STORE_FILTER_PTR, 0, true);
    view.setUint32(CTX_PTR + OFF_RAM_READONLY, 0, true);
  } else if (memMode === 'tracked-filter') {
    const filterBytes = fromHex(payload.filterHex ?? '');
    new Uint8Array(memory.buffer, FILTER_PTR, filterBytes.length).set(filterBytes);
    view.setUint32(CTX_PTR + OFF_RAM_PTR, GUEST_LINEAR_BASE, true);
    view.setUint32(CTX_PTR + OFF_RAM_BASE, 0, true);
    view.setUint32(CTX_PTR + OFF_RAM_LEN, guestLen >>> 0, true);
    view.setUint32(CTX_PTR + OFF_STORE_FILTER_PTR, FILTER_PTR, true);
    view.setUint32(CTX_PTR + OFF_RAM_READONLY, 0, true);
  } else if (memMode === 'tracked-readonly') {
    view.setUint32(CTX_PTR + OFF_RAM_PTR, GUEST_LINEAR_BASE, true);
    view.setUint32(CTX_PTR + OFF_RAM_BASE, (payload.guestBase ?? 0) >>> 0, true);
    view.setUint32(CTX_PTR + OFF_RAM_LEN, guestLen >>> 0, true);
    view.setUint32(CTX_PTR + OFF_STORE_FILTER_PTR, 0, true);
    view.setUint32(CTX_PTR + OFF_RAM_READONLY, 1, true);
  } else if (memMode === 'helpers-only') {
    // Matches `WasmExecCtx::clear_direct_ram()` (`ram_len = 0, ram_readonly = 1`).
    view.setUint32(CTX_PTR + OFF_RAM_PTR, 0, true);
    view.setUint32(CTX_PTR + OFF_RAM_BASE, 0, true);
    view.setUint32(CTX_PTR + OFF_RAM_LEN, 0, true);
    view.setUint32(CTX_PTR + OFF_STORE_FILTER_PTR, 0, true);
    view.setUint32(CTX_PTR + OFF_RAM_READONLY, 1, true);
  } else {
    throw new Error(`Unknown memMode: ${memMode}`);
  }

  const stopPc = payload.stopPc === undefined || payload.stopPc === null
    ? 0xffff_ffff
    : (payload.stopPc >>> 0);
  view.setUint32(CTX_PTR + OFF_STOP_PC, stopPc, true);
  view.setUint32(CTX_PTR + OFF_STOPPED, 0, true);
  view.setUint32(CTX_PTR + OFF_CALLED_MEMORY, 0, true);
  view.setBigUint64(CTX_PTR + OFF_EPOCH, BigInt(payload.epoch ?? 0), true);
}

const mode = process.argv[2];
const payload = await readPayload();

if (mode === 'run-once') {
  const wasmBytes = fromHex(payload.wasmHex);
  if (!WebAssembly.validate(wasmBytes)) {
    throw new Error('WebAssembly.validate rejected generated 68k module');
  }
  const guestInit = fromHex(payload.guestHex);
  const pages = Math.max(32, Math.ceil((GUEST_LINEAR_BASE + guestInit.length + 65536) / 65536));
  const memory = new WebAssembly.Memory({ initial: pages });
  new Uint8Array(memory.buffer, GUEST_LINEAR_BASE, guestInit.length).set(guestInit);
  new Uint8Array(memory.buffer, STATE_PTR, STATE_SIZE).set(fromHex(payload.stateHex));
  configureCtx(memory, payload, guestInit.length);

  const env = makeHostEnv(memory, {
    guestBase: payload.guestBase ?? 0,
    guestLen: guestInit.length,
    epoch: payload.epoch ?? 0,
    codePages: payload.codePages ?? [],
    faultAddr: payload.faultAddr ?? null,
    logWrites: Boolean(payload.logWrites),
  });
  const mod = await WebAssembly.compile(wasmBytes);
  const inst = await WebAssembly.instantiate(mod, env.imports);
  const retired = inst.exports.run(STATE_PTR, CTX_PTR) >>> 0;
  const view = new DataView(memory.buffer);
  const stopped = view.getUint32(CTX_PTR + OFF_STOPPED, true);
  const m = env.getMetrics();
  const out = [
    `retired=${retired}`,
    `stopped=${stopped}`,
    `stateHex=${Buffer.from(new Uint8Array(memory.buffer, STATE_PTR, STATE_SIZE)).toString('hex')}`,
    `guestHex=${Buffer.from(new Uint8Array(memory.buffer, GUEST_LINEAR_BASE, guestInit.length)).toString('hex')}`,
    `readCalls=${m.readCalls}`,
    `writeCalls=${m.writeCalls}`,
    `codeChangedCalls=${m.codeChangedCalls}`,
    `writeLog=${m.writeLog.join(',')}`,
    `epoch=${m.currentEpoch}`,
  ].join('\n');
  process.stdout.write(out);
} else if (mode === 'bench') {
  const wasmBytes = fromHex(payload.wasmHex);
  if (!WebAssembly.validate(wasmBytes)) {
    throw new Error('WebAssembly.validate rejected generated 68k module');
  }
  const guestInit = fromHex(payload.guestHex);
  const stateInit = fromHex(payload.stateHex);
  const pages = Math.max(32, Math.ceil((GUEST_LINEAR_BASE + guestInit.length + 65536) / 65536));
  const memory = new WebAssembly.Memory({ initial: pages });
  new Uint8Array(memory.buffer, GUEST_LINEAR_BASE, guestInit.length).set(guestInit);
  configureCtx(memory, payload, guestInit.length);

  const env = makeHostEnv(memory, {
    guestBase: payload.guestBase ?? 0,
    guestLen: guestInit.length,
    epoch: payload.epoch ?? 0,
    codePages: payload.codePages ?? [],
  });
  const mod = await WebAssembly.compile(wasmBytes);
  const inst = await WebAssembly.instantiate(mod, env.imports);
  const warmup = payload.warmup ?? 5;
  const iters = payload.iters ?? 50;
  for (let i = 0; i < warmup; i++) {
    new Uint8Array(memory.buffer, STATE_PTR, STATE_SIZE).set(stateInit);
    inst.exports.run(STATE_PTR, CTX_PTR);
  }
  let totalRetired = 0;
  const t0 = performance.now();
  for (let i = 0; i < iters; i++) {
    new Uint8Array(memory.buffer, STATE_PTR, STATE_SIZE).set(stateInit);
    totalRetired += inst.exports.run(STATE_PTR, CTX_PTR) >>> 0;
  }
  const elapsedMs = performance.now() - t0;
  const out = [
    `elapsedMs=${elapsedMs.toFixed(4)}`,
    `totalRetired=${totalRetired}`,
    `stateHex=${Buffer.from(new Uint8Array(memory.buffer, STATE_PTR, STATE_SIZE)).toString('hex')}`,
  ].join('\n');
  process.stdout.write(out);
} else {
  throw new Error(`Unsupported mode: ${mode}`);
}
