# Measurements on a 68060

`pst.py`, `pst2.py` and `pst3.py` write C programs (`python3 pst.py > pst.c`; `pst2.py` and `pst3.py` read `pst.py` and `pst.c` in the
current directory). Each program times short instruction sequences with the E clock. `timer.h` and `timer.c` are from
https://github.com/codewiz/benchwork. Build: `m68k-amigaos-gcc -m68060 -O2 -fomit-frame-pointer -std=gnu17`.

`a3000-*.txt` are the results of 2026-12-10 on an A3000 with a TF4060 (68060 at 50 MHz, caches, branch cache and superscalar dispatch on):
name, copies of the sequence in the loop (-1: one step of a walk through memory), picoseconds for each round of the loop.
Clocks of a sequence: (picoseconds / 20475 - 1) / copies. The machine was running AmigaOS with a network stack, which adds about 2 %.

The memory walks belong to this board: a line fill takes 15 clocks from the start of the line and 37 from another longword, the first
longword is there after about 10 and 17, and the write of a modified line takes 4.5.
