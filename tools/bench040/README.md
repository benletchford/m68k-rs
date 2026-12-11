# Measurements on a 68040

The 68040 clocks come from section 10 of the MC68040 User's Manual. Two of them follow a real machine instead.

We did not take these readings. Andrew Hutchings recorded them on 2026-08-29 for
[Copperline](https://github.com/CopperlineHQ/Copperline) with the boot disk `timing-test/accelprobe.asm` (commit f1044d533) on an A4000
with a Commodore A3640 (68040 at 25 MHz). The disk takes the machine over, turns interrupts and DMA off and times each loop with CIA-A
timer A. Two runs gave the same ticks. No Copperline code is in this repository.

Clocks of one round: ticks * 35.242 / 4096.

| Loop (with `dbra`) | Ticks | Clocks | Manual | Model |
|---|---:|---:|---:|---:|
| `dbra` alone | $01D8 | 4.06 | 3 | 4 |
| `move.w d2,d0` | $01DA | 4.08 | 4 | 4 |
| `cpushl dc,(a0)`, `lea 16(a0),a0` | $06D9 | 15.08 | 11 + idle | 15 |
| `mulu.w #$5555,d5` | $065E | 14.02 | 17 | 17 |

- A `dbcc` loop takes at least four clocks for each round.
- `cpushl` takes ten clocks with nothing to write; the manual has "6 + Idle".
- `mulu.w` is open. The loop multiplies by zero (`d5` is the VBR that AmigaOS left, 0), and the manual has no clocks for that case. The
  model keeps the manual's 14 for each operand. A reading with other operands would decide it.

The other rows of the disk depend on the memory of that machine: `trap` and `rte`, `movem.l`, calls, and the reads and writes.
