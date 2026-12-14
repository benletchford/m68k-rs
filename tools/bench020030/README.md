# Measurements on a 68020 and a 68030

The 68020 and 68030 clocks come from the MC68020 and MC68030 User's Manuals. The readings below are from real machines. They confirm
the 68030's tables, correct the 68020's in two places, and give the rule for writes to memory.

## Where they come from

We did not take these readings. Andrew Hutchings recorded them for [Copperline](https://github.com/CopperlineHQ/Copperline) with the
boot disks in its `timing-test` directory, and the numbers are in the headers of the disks' sources. A disk takes the machine over,
turns interrupts and DMA off and times each loop with CIA-A timer A. No Copperline code is in this repository.

| Machine | Disk | Recorded | Copperline commit |
|---|---|---|---|
| A1200, 68EC020 at 14.19 MHz, 2 MB chip RAM, Kickstart 3.2.3 | `timing-test` (`compare-a1200.py`) | 2026-08-01 | 8a623f9bf, e3b1d07a3 |
| the same | `fwdprobe.asm` | 2026-08-02 | b0c6211c4 |
| the same | `rdprobe.asm` | 2026-08-02 | 442e04255 |
| the same | `bfprobe.asm` | 2026-08-03 | 7b9037af0 |
| A4000, Commodore 68030 board at 25 MHz, 2 MB motherboard RAM, ZZ9000 for Zorro III RAM | `accelprobe.asm` | 2026-08-29 | f1044d533 |

The A1200 rows were read from photos of the screen. The `accelprobe` disk sends its rows to the serial port too. Each is one machine.

Clocks of one round: ticks * 20.006 / 8192 on the A1200, ticks * 35.242 / 4096 on the A4000 (1024 rounds for `movem.l` and `trap`).

## 68EC020

| Loop (with `dbra`) | Ticks | Clocks | Manual |
|---|---:|---:|---:|
| `dbra` alone, on a longword boundary | $0B38 | 7.01 | 6 |
| `dbra` alone, not on a boundary | $099D | 6.01 | 6 |
| one `move.w`, on / not on a boundary | $0E6A / $0CD0 | 9.01 / 8.01 | 8 |
| two `move`, on / not on a boundary | $119F / $1004 | 11.02 / 10.01 | 10 |
| three `move.w`, on a boundary | $14D0 | 13.01 | 12 |
| `lsl.l #8,d3`, on a boundary | $119D | 11.01 | 10 |
| `bfset d1{0:1}`, not on a boundary | $2004 | 20.02 | 18 |

So a taken `dbra` takes one clock more on a longword boundary, and `bfset` two clocks more than the manual. Only `dbcc` was measured;
the model assumes the same for `bcc` and `bsr`.

The loops with a bit field in chip RAM (`bfset` 28.10, `bftst` 24.12, `bfextu` and `bfins` 28.10, five-byte `bfset` 44.32) agree with
the manual's clocks plus four for the wait of each chip RAM read, if `bfins` takes two clocks more as `bfset` does. With that, all 61
rows of the four disks come out within 0.7 % in Copperline. That needs a change in Copperline too: it takes the whole chip access off
the instruction's clocks, where only six of the ten are in the tables.

## 68030

| Loop (with `dbra`) | Ticks | Clocks | Model | Memory |
|---|---:|---:|---:|---|
| `dbra` alone | $02BB | 6.01 | 6 | |
| `move.w d2,d0` | $03A5 | 8.03 | 8 | |
| `mulu.w #$5555,d5` | $105A | 36.02 | 36 | |
| `bsr` to an `rts` | $0992 | 21.08 | 21 | stack in chip RAM |
| `movem.l` of 11 registers to the stack and back | $0DA1 | 120.08 | 120 | motherboard |
| `move.l (a0),d0`, `lea 16(a0),a0` | $082E | 18.02 | 18 | motherboard |
| the same | $0AA9 | 23.48 | 23.5 | Zorro III |
| the same | $0CDE | 28.34 | 28.3 | chip RAM |
| `move.l d1,(a0)`, `lea 16(a0),a0` | $0573 | 12.00 | 12 | motherboard, Zorro III |
| the same | $0671 | 14.19 | 14 | chip RAM |

"Model" is the clocks of this crate plus the wait of the memory, which the host knows and the crate does not.

The wait for one longword is fitted: 3 clocks for a read and a write of motherboard RAM, 8.5 for a Zorro III read, 13.3 and 12 for chip
RAM. The read loops give the read waits, `movem.l` and the chip RAM write loop the write waits. The other rows are predictions.

- A single write costs nothing beyond the tables. The next access to the bus waits for it.
- `bsr` and `rts` take the manual's clocks with the stack in chip RAM: the written longword is in the data cache (write allocation).

Not explained: `trap #0` with `rte` takes 64.1 clocks with the stack in motherboard RAM and 128.0 in chip RAM. Not covered by these readings: bursts, and
code that is not in the instruction cache.
