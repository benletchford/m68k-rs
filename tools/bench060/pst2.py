src=open("pst.py").read().split('print(\'\'\'#include')
C=[("empty","",1)]
def c(n,b,k=8): C.append((n,b,k))
X="tst.l (%2,%%d2.l)"; P="; add.l %%d3,%%d4"   # the pad keeps fetch from hiding a one-clock stall
for n,b in (("addq","addq.l #1,%%d2; subq.l #1,%%d2"),("subq","subq.l #1,%%d2; addq.l #1,%%d2"),("sub.l","sub.l %%d3,%%d2"),("add.l","add.l %%d3,%%d2"),("and.l","and.l %%d3,%%d2"),("or.l","or.l %%d3,%%d2"),("eor.l","eor.l %%d3,%%d2"),("neg.l","neg.l %%d2"),("lsl.l","lsl.l #1,%%d2"),("ext.l","ext.l %%d2"),("extb.l","extb.l %%d2"),("swap","swap %%d2"),("add.w","add.w %%d3,%%d2"),("move.w","move.w %%d3,%%d2"),("move.b","move.b %%d3,%%d2"),("and.l #255","and.l #255,%%d2"),("add.l #","add.l #0,%%d2"),("add.l mem","add.l 4(%2),%%d2"),("addx","addx.l %%d3,%%d2"),("clr.l","clr.l %%d2"),("move.l #","move.l #0,%%d2"),("move.l a","move.l %%a3,%%d2"),("not/not","not.l %%d2; not.l %%d2")): c("idx after "+n, b+"; "+X)
for n,b in (("suba.l","sub.l %%d3,%2"),("adda.l","add.l %%d3,%2"),("adda.w","add.w %%d3,%2"),("movea.w","move.w %%d3,%%a3; tst.l (%%a3,%1.l)"),("exg","exg %%a3,%2; exg %%a3,%2"),("addq x2","addq.l #4,%2; subq.l #4,%2"),("movea.l #","move.l #0,%%a3; tst.l (%%a3,%1.l)")): c("base after "+n, b+"; tst.l (%2)")
c("bsr/nop4/rts","bsr.s 8f; moveq #0,%%d2; moveq #0,%%d4; jra 9f; moveq #0,%%d2; moveq #0,%%d4; 8: moveq #0,%%d5; moveq #0,%%d6; rts; moveq #0,%%d2; 9: moveq #0,%%d2; moveq #0,%%d4",4)
c("jsr abs/rts","jsr 8f; moveq #0,%%d2; moveq #0,%%d4; jra 9f; moveq #0,%%d2; moveq #0,%%d4; 8: moveq #0,%%d5; moveq #0,%%d6; rts; moveq #0,%%d2; 9: moveq #0,%%d2; moveq #0,%%d4",4)
c("12 moveq","; ".join(["moveq #0,%%d2; moveq #0,%%d4"]*6),4)
for k in range(5): c(f"store, {k} mulu, load same","move.l %%d3,8(%2); "+"mulu.l %%d3,%%d4; "*k+"move.l 8(%2),%%d2")
for k in range(4): c(f"addq 8(a0), {k} mulu","addq.l #1,8(%2); "+"; ".join(["mulu.l %%d3,%%d4"]*k))
c("store.w/load.w same","move.w %%d3,8(%2); move.w 8(%2),%%d2"); c("store.b/load.b same","move.b %%d3,8(%2); move.b 8(%2),%%d2"); c("store.l/load.w same","move.l %%d3,8(%2); move.w 8(%2),%%d2"); c("store.l/load.w +2","move.l %%d3,8(%2); move.w 10(%2),%%d2"); c("store.b/load.b next","move.b %%d3,8(%2); move.b 9(%2),%%d2"); c("store.w/load.w next","move.w %%d3,8(%2); move.w 10(%2),%%d2")
c("fmove.s f0,m/fmove.s m,f1 same","fmove.s %%fp0,8(%2); fmove.s 8(%2),%%fp1"); c("fmove.d f0,m/fmove.d m,f1 same","fmove.d %%fp0,8(%2); fmove.d 8(%2),%%fp1"); c("store.l/fmove.s same","move.l %%d3,8(%2); fmove.s 8(%2),%%fp1"); c("fadd chain","fadd.x %%fp1,%%fp0"); c("fadd indep","fadd.x %%fp1,%%fp0; fadd.x %%fp1,%%fp2"); c("fmul chain","fmul.x %%fp1,%%fp0"); c("fmul/fadd dep","fmul.x %%fp1,%%fp0; fadd.x %%fp0,%%fp2"); c("fmove.s m/fadd dep","fmove.s 8(%2),%%fp1; fadd.x %%fp1,%%fp0"); c("fmove.x fp,fp","fmove.x %%fp1,%%fp0"); c("fadd.s m","fadd.s 8(%2),%%fp0"); c("fadd.l d3","fadd.l %%d3,%%fp0"); c("fmove.l fp0,d2","fmove.l %%fp0,%%d2"); c("fdiv","fdiv.x %%fp1,%%fp2"); c("fsqrt","fsqrt.x %%fp1,%%fp2"); c("fdiv/30 add","fdiv.x %%fp1,%%fp2; .rept 30; add.l %%d3,%%d4; add.l %%d3,%%d5; .endr",2); c("fcmp/fbne","fcmp.x %%fp1,%%fp0; fjne 9f; 9:")
c("divu.l alone","divu.l %1,%%d2"); c("divu.l 1e5/7","move.l #100000,%%d2; moveq #7,%%d4; divu.l %%d4,%%d2"); c("divu.w 1e5/7","move.l #100000,%%d2; moveq #7,%%d4; divu.w %%d4,%%d2"); c("divs.l 1e5/7","move.l #100000,%%d2; moveq #7,%%d4; divs.l %%d4,%%d2"); c("mulu.l #imm","mulu.l #100000,%%d2"); c("mulu.l 64","mulu.l %%d3,%%d4:%%d2",1)
c("misaligned load l+2","move.l 6(%2),%%d2"); c("misaligned load l+1","move.l 5(%2),%%d2"); c("misaligned store l+2","move.l %%d3,10(%2)"); c("line cross load","move.l 14(%2),%%d2"); c("misaligned load w+1","move.w 5(%2),%%d2")
# walks over 256 KB: a2 steps through the block
M=[("rd 16",16,"tst.l (%%a2); lea 16(%%a2),%%a2"),("rd 4",4,"tst.l (%%a2)+"),("rd 1",1,"tst.b (%%a2)+"),("rd 32",32,"tst.l (%%a2); lea 32(%%a2),%%a2"),("rd 16 last",16,"tst.l 12(%%a2); lea 16(%%a2),%%a2"),("rd 16 + 10 mulu",16,"tst.l (%%a2); lea 16(%%a2),%%a2; "+"; ".join(["mulu.l %%d3,%%d4"]*10)),("wr 16",16,"move.l %%d3,(%%a2); lea 16(%%a2),%%a2"),("wr 4",4,"move.l %%d3,(%%a2)+"),("wr 1",1,"move.b %%d3,(%%a2)+"),("wr 16 + 20 mulu",16,"move.l %%d3,(%%a2); lea 16(%%a2),%%a2; "+"; ".join(["mulu.l %%d3,%%d4"]*20)),("copy 4",4,"move.l 131072(%%a2),(%%a2)+"),("rmw 4",4,"addq.l #1,(%%a2)+"),("rd 16 10k",16,"tst.l (%%a2); lea 16(%%a2),%%a2")]
h=open("pst.c").read().split("int main(void) {")[0].replace('"a3", "memory"','"a3", "fp0", "fp1", "fp2", "memory"').replace("moveq #0,%%d6;","moveq #0,%%d6; suba.l %%a3,%%a3; fmove.l %%d3,%%fp0; fmove.s #0x3f800000,%%fp1; fmove.x %%fp1,%%fp2;")
print(h+'''static unsigned char *big;
#define W(name, step, body) do { struct EClockVal t0, t1; u32 best = ~0u, n = 262144u / (step) / 4; \\
  for (int k = 0; k < 5; k++) { timer_now(&t0); for (int r = 0; r < 4; r++) { register u32 d0 __asm("d0") = n; register unsigned char *a2 __asm("a2") = big; \\
      __asm volatile ("moveq #0,%%d3; moveq #0,%%d4; .balignw 16,0x4e71\\n 1:\\n .rept 4\\n" body "\\n .endr\\n subq.l #1,%0\\n jne 1b" : "+d"(d0), "+a"(a2) : : "d3", "d4", "memory", "cc"); } \\
    timer_now(&t1); u32 us = eclock_micros(&t0, &t1); if (us < best) best = us; } \\
  unsigned long long ps = ((unsigned long long)best * 1000000u) / ((unsigned long long)n * 16); \\
  printf("%s|-1|%lu\\n", name, (u32)ps); } while (0)
#include <stdlib.h>
int main(void) {
  if (!timer_open()) return 20;
  big = (unsigned char *)(((u32)malloc(262144 + 140000 + 64) + 15) & ~15ul);''')
fix=lambda b:"\\n ".join(x.strip() for x in b.split(";"))
for n,b,k in C: print(f'  T("{n}", {k}, "{fix(b)}");')
for n,s,b in M: print(f'  W("{n}", {s}, "{fix(b).replace("%2","%1")}");')
print("  timer_close(); return 0;\n}")
