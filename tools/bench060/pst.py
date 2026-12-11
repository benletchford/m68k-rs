"""pst.py: writes pst.c, clocks of short 68060 sequences. d1 = address of slot, d3 = 0, a0 = a1 = slot, slot[0] = its own address."""
C = [("empty", "", 1)]
def c(name, body): C.append((name, body, 8))
Z = "(%2)"
# a base register changed by the instruction before
c("movea.l d1,a0/tst", "move.l %1,%2; tst.l (%2)"); c("movea.l a1,a0/tst", "move.l %%a1,%2; tst.l (%2)"); c("movea.l (a1),a0/tst", "move.l (%%a1),%2; tst.l (%2)"); c("lea (a1),a0/tst", "lea (%%a1),%2; tst.l (%2)")
c("addq,tst,subq,tst", "addq.l #4,%2; tst.l -4(%2); subq.l #4,%2; tst.l (%2)"); c("adda.l d3,a0/tst", "add.l %%d3,%2; tst.l (%2)"); c("adda.l #,a0 x2", "add.l #400,%2; tst.l -400(%2); sub.l #400,%2; tst.l (%2)"); c("lea 4,tst,lea -4,tst", "lea 4(%2),%2; tst.l -4(%2); lea -4(%2),%2; tst.l (%2)")
c("movea d1,a0/add/tst", "move.l %1,%2; add.l %%d3,%%d4; tst.l (%2)"); c("movea d1,a0/add/add/tst", "move.l %1,%2; add.l %%d3,%%d4; add.l %%d3,%%d4; tst.l (%2)"); c("movea (a1),a0/add/tst", "move.l (%%a1),%2; add.l %%d3,%%d4; tst.l (%2)"); c("adda d3,a0/add/tst", "add.l %%d3,%2; add.l %%d3,%%d4; tst.l (%2)")
c("tst (a0)+/tst -(a0)", "tst.l (%2)+; tst.l -(%2)"); c("strlen", "move.l %1,%2; add.l %%d3,%1; tst.b (%2)"); c("utf8", "lea 1(%2),%%a1; move.b (%2),%%d4; move.l %%d3,%%d2; move.l %1,%2; add.l %%d3,%%d5; cmp.l %2,%%d4")
# an index register
for s, n in (("%%d2:l", "l"), ("%%d2:l:4", "l*4"), ("%%d2:l:2", "l*2"), ("%%d2:l:8", "l*8"), ("%%d2:w", "w")):
    i = f"(%2,{s.replace(':l',  '.l').replace(':w', '.w').replace(':', '*')})"
    c(f"move.l d3,d2/idx.{n}", f"move.l %%d3,%%d2; tst.l {i}"); c(f"add.l d3,d2/idx.{n}", f"add.l %%d3,%%d2; tst.l {i}"); c(f"moveq,d2/idx.{n}", f"moveq #0,%%d2; tst.l {i}")
c("idx alone", "tst.l (%2,%%d3.l)"); c("move.l 4(a0),d2/idx.l", "move.l 4(%2),%%d2; tst.l (%2,%%d2.l)"); c("move.b 4(a0),d2/idx.l", "move.b 4(%2),%%d2; tst.l (%2,%%d2.l)"); c("and.l d3,d2/add/idx.l*4", "and.l %%d3,%%d2; add.l %%d3,%%d4; tst.l (%2,%%d2.l*4)"); c("lsr #8,d2/idx.l*4", "lsr.l #8,%%d2; tst.l (%2,%%d2.l*4)")
# multiply and divide
c("mulu.l chain", "mulu.l %%d3,%%d2"); c("mulu.l independent", "mulu.l %%d3,%%d2; mulu.l %%d3,%%d4"); c("mulu.w chain", "mulu.w %%d3,%%d2"); c("mulu.l/add result", "mulu.l %%d3,%%d2; add.l %%d2,%%d4"); c("mulu.l/add other", "mulu.l %%d3,%%d2; add.l %%d3,%%d4"); c("eor/mulu.l", "eor.l %%d3,%%d2; mulu.l %%d3,%%d2"); c("mulu.l/idx", "mulu.l %%d3,%%d2; tst.l (%2,%%d2.l)"); c("mulu.l (a0)", "mulu.l 4(%2),%%d2"); c("muls.w 4(a0)", "muls.w 4(%2),%%d2")
c("divu.l", "move.l #100000,%%d2; divu.l #7,%%d2"); c("divu.w", "move.l #100000,%%d2; divu.w #7,%%d2"); c("djb", "moveq #33,%%d4; and.l #255,%%d5; muls.l %%d4,%%d2; add.l %%d5,%%d2; move.b 4(%2),%%d5"); c("fnv", "moveq #0,%%d4; move.b 4(%2),%%d4; eor.l %%d4,%%d2; mulu.l #16777619,%%d2")
# pairs
c("add/add", "add.l %%d3,%%d4; add.l %%d3,%%d5"); c("add/add dep", "add.l %%d3,%%d4; add.l %%d4,%%d5"); c("moveq/moveq same", "moveq #0,%%d2; moveq #1,%%d2"); c("moveq/move dep", "moveq #0,%%d2; move.l %%d2,%%d4"); c("move.l/add dep", "move.l %%d3,%%d2; add.l %%d2,%%d4"); c("load/add dep", "move.l 4(%2),%%d2; add.l %%d2,%%d4"); c("move.b load/and.l", "move.b 4(%2),%%d2; and.l #255,%%d2"); c("load/add other", "move.l 4(%2),%%d2; add.l %%d3,%%d4"); c("add/load", "add.l %%d3,%%d4; move.l 4(%2),%%d2"); c("load/load", "move.l 4(%2),%%d2; move.l 8(%2),%%d4")
c("lsl/lsr", "lsl.l #1,%%d2; lsr.l #1,%%d4"); c("swap/swap", "swap %%d2; swap %%d4"); c("ext/extb", "ext.l %%d2; extb.l %%d4"); c("cmp/beq nt", "cmp.l %%d3,%1; jeq 9f; 9:"); c("tst/seq", "tst.l %%d3; seq %%d2"); c("addx", "addx.l %%d3,%%d2"); c("and.l #imm/and.l #imm", "and.l #65535,%%d2; and.l #65535,%%d4"); c("add.l #/move", "add.l #0,%%d4; move.l %%d3,%%d2"); c("move #16/#32", "move.l #100000,%%d2; move.l #100000,%%d4"); c("idx/add", "move.l (%2,%%d3.l),%%d2; add.l %%d3,%%d4"); c("add/idx", "add.l %%d3,%%d4; move.l (%2,%%d3.l),%%d2"); c("sub/neg dep store", "add.l %%d3,%%d2; move.l %%d2,8(%2)")
# memory destinations
c("store", "move.l %%d3,8(%2)"); c("store/add", "move.l %%d3,8(%2); add.l %%d3,%%d4"); c("addq 8(a0)", "addq.l #1,8(%2)"); c("addq 8,12,16,20", "addq.l #1,8(%2); addq.l #1,12(%2); addq.l #1,16(%2); addq.l #1,20(%2)"); c("add.l d3,8(a0)/add", "add.l %%d3,8(%2); add.l %%d3,%%d4"); c("mem-mem", "move.l 4(%2),8(%2)"); c("mem-mem/add", "move.l 4(%2),8(%2); add.l %%d3,%%d4"); c("clr 8(a0)", "clr.l 8(%2)"); c("move #,8(a0)", "move.l #1,8(%2)"); c("store b", "move.b %%d3,8(%2)"); c("store b x4", "move.b %%d3,8(%2); move.b %%d3,9(%2); move.b %%d3,10(%2); move.b %%d3,11(%2)"); c("store/load 4 apart", "move.l %%d3,8(%2); move.l 4(%2),%%d2"); c("store/load 16 apart", "move.l %%d3,24(%2); move.l 4(%2),%%d2"); c("store/load same", "move.l %%d3,8(%2); move.l 8(%2),%%d2"); c("store b/load l same", "move.b %%d3,8(%2); move.l 8(%2),%%d2"); c("movem 4", "movem.l 4(%2),%%d2/%%d4-%%d6"); c("movem 4 push pop", "movem.l %%d2-%%d5,-(%%sp); movem.l (%%sp)+,%%d2-%%d5")
# flow
c("bsr/rts", "bsr.s 8f; jra 9f; 8: rts; 9:"); c("bra", "jra 9f; nop; 9:"); c("jsr (a)/rts", "lea 8f(%%pc),%%a1; jsr (%%a1); jra 9f; 8: rts; 9:"); c("dbra over", "moveq #1,%%d6; 8: dbra %%d6,8b")
c("bfextu", "bfextu %%d3{#4:#8},%%d2"); c("link/unlk", "link %%a3,#-8; unlk %%a3"); c("pea/addq sp", "pea 4(%2); addq.l #4,%%sp"); c("nop", "nop")
print('''#include <stdio.h>
#include <exec/types.h>
#include "timer.h"
typedef unsigned long u32;
#define N 4000u
#define REP 60
static u32 slotmem[68];
#define T(name, count, body) do { struct EClockVal t0, t1; u32 best = ~0u; u32 *slot = (u32 *)(((u32)slotmem + 15) & ~15ul); \\
  for (int k = 0; k < 7; k++) { slot[0] = (u32)slot; slot[1] = 0; timer_now(&t0); for (int r = 0; r < REP; r++) { \\
      register u32 d0 __asm("d0") = N, d1 __asm("d1") = (u32)slot; register u32 *a0 __asm("a0") = slot; \\
      __asm volatile ("move.l %2,%%a1; moveq #0,%%d3; moveq #0,%%d2; moveq #0,%%d4; moveq #0,%%d5; moveq #0,%%d6; .balignw 16,0x4e71\\n 1:\\n .rept " #count "\\n" body "\\n .endr\\n subq.l #1,%0\\n jne 1b" : "+d"(d0), "+d"(d1), "+a"(a0) : : "d2", "d3", "d4", "d5", "d6", "a1", "a3", "memory", "cc"); } \\
    timer_now(&t1); u32 us = eclock_micros(&t0, &t1); if (us < best) best = us; } \\
  unsigned long long ps = ((unsigned long long)best * 1000000u) / ((unsigned long long)N * REP); \\
  printf("%s|%d|%lu\\n", name, count, (u32)ps); } while (0)
int main(void) {
  if (!timer_open()) return 20;''')
for n, b, k in C:
    b = "\\n ".join(x.strip() for x in b.split(";")); print(f'  T("{n}", {k}, "{b}");')
print("  timer_close(); return 0;\n}")
