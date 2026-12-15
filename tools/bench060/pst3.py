src=open("pst.py").read().split('print(\'\'\'#include')
C=[("empty","",1)]
def c(n,b,k=8): C.append((n,b,k))
X="tst.l (%2,%%d2.l)"; P="; add.l %%d3,%%d4"   # the pad keeps fetch from hiding a one-clock stall
A="; add.l %%d3,%%d4"
c("jsr fn4","jsr pstf4"); c("bsr.w fn4","bsr.w pstf4"); c("jsr fn4/4 add","jsr pstf4"+A*4); c("bsr.w fn4/4 add","bsr.w pstf4"+A*4); c("jsr (a3) fn4","lea pstf4,%%a3; jsr (%%a3)"+A*4); c("jsr fn0","jsr pstf0"); c("jsr fn0/8 add","jsr pstf0"+A*8); c("pea/jsr/addq","pea 4(%2); jsr pstf4; addq.l #4,%%sp"+A*3); c("jsr link fn","jsr pstfl"+A*4); c("jsr movem fn","jsr pstfm"+A*4); c("8 add",A[2:]+A*7)
c("jra/4 add","jra 9f"+A*3+"; 9:"+A[1:]+A*3); c("jra","jra 9f"+A*3+"; 9:"); c("beq taken/4 add","tst.l %%d3; jeq 9f"+A*3+"; 9:"+A[1:]+A*3); c("beq taken","tst.l %%d3; jeq 9f"+A*3+"; 9:"); c("bne not taken/4 add","tst.l %%d3; jne 9f"+A*3+"; 9:"+A[1:]+A*3)
c("alternating","not.l %%d2; tst.l %%d2; jeq 9f"+A*2+"; 9:"+A[1:]); c("period 4","addq.l #1,%%d2; moveq #3,%%d5; and.l %%d2,%%d5; jeq 9f"+A*2+"; 9:"+A[1:])
c("dbra 4 x add","moveq #3,%%d6; 8: add.l %%d3,%%d4; add.l %%d3,%%d5; dbra %%d6,8b",4); c("subq/bne 4 x add","moveq #4,%%d6; 8: add.l %%d3,%%d4; add.l %%d3,%%d5; subq.l #1,%%d6; jne 8b",4); c("subq/bne 8 x 3 add","moveq #8,%%d6; 8: add.l %%d3,%%d4; add.l %%d3,%%d5; add.l %%d3,%%d2; subq.l #1,%%d6; jne 8b",4)
c("exg same","exg %%d4,%%d5"); c("exg other","exg %%d4,%%d5; exg %%d2,%%d6"); c("exg a","exg %%a3,%2; exg %%a3,%2"); c("scc/neg.b/ext","tst.l %%d3; seq %%d2; neg.b %%d2; extb.l %%d2"); c("move.b/move.l dep","move.b 4(%2),%%d2; move.l %%d2,%%d4"); c("move.b d/and #","move.b %%d3,%%d2; and.l #255,%%d2"); c("mvz","moveq #0,%%d2; move.b 4(%2),%%d2; add.l %%d2,%%d4"); c("movem 8 load","movem.l (%2),%%d2/%%d4-%%d6/%%a3"); c("cmp m/bne","cmp.l (%2),%1; jne 9f; 9:"); c("cmpi.b m/beq","cmp.b #65,4(%2); jeq 9f; 9:"); c("load/tst dep","move.l 4(%2),%%d2; tst.l %%d2"); c("load byte/cmp #","move.b 4(%2),%%d2; cmp.b #65,%%d2"); c("addq m +4","addq.l #1,8(%2); move.l 12(%2),%%d2"); c("rmw + store other","addq.l #1,8(%2); move.l %%d3,32(%2)")
MU="; ".join(["mulu.l %%d3,%%d4"]*10)
M=[]
for o in (0,4,8,12): M+=[(f"rd +{o}",16,f"tst.l {o}(%%a2); lea 16(%%a2),%%a2"),(f"rd +{o} 10 mulu",16,f"tst.l {o}(%%a2); lea 16(%%a2),%%a2; {MU}"),(f"wr +{o}",16,f"move.l %%d3,{o}(%%a2); lea 16(%%a2),%%a2"),(f"wr +{o} 10 mulu",16,f"move.l %%d3,{o}(%%a2); lea 16(%%a2),%%a2; {MU}")]
M+=[("rd back 4",4,"tst.l -(%%a2)"),("rd +2 w",16,"tst.w 2(%%a2); lea 16(%%a2),%%a2"),("rd +14 w",16,"tst.w 14(%%a2); lea 16(%%a2),%%a2"),("rd 1040",1040,"tst.l (%%a2); lea 1040(%%a2),%%a2"),("rd 4112",4112,"tst.l (%%a2); lea 4112(%%a2),%%a2"),("rd +0 +4",16,"tst.l (%%a2); tst.l 4(%%a2); lea 16(%%a2),%%a2"),("rd +0 +12",16,"tst.l (%%a2); tst.l 12(%%a2); lea 16(%%a2),%%a2"),("copy 16",16,"move.l 131072(%%a2),(%%a2); lea 16(%%a2),%%a2"),("wr 1040",1040,"move.l %%d3,(%%a2); lea 1040(%%a2),%%a2")]
h=open("pst.c").read().split("int main(void) {")[0].replace('"a3", "memory"','"a3", "fp0", "fp1", "fp2", "memory"').replace("moveq #0,%%d6;","moveq #0,%%d6; suba.l %%a3,%%a3; fmove.l %%d3,%%fp0; fmove.s #0x3f800000,%%fp1; fmove.x %%fp1,%%fp2;")
print(h+'''__asm(".text\\n .even\\npstf0: rts\\n nop\\npstf4: add.l d3,d4\\n add.l d3,d5\\n add.l d3,d4\\n add.l d3,d5\\n rts\\n nop\\npstfl: link a3,#-8\\n add.l d3,d4\\n add.l d3,d5\\n unlk a3\\n rts\\n nop\\npstfm: movem.l d2-d5,-(sp)\\n add.l d3,d4\\n add.l d3,d5\\n movem.l (sp)+,d2-d5\\n rts\\n nop\\n");
static unsigned char *big;
#define W(name, step, body) do { u32 off = name[3] == 'b' ? 262144u : 0; struct EClockVal t0, t1; u32 best = ~0u, n = 262144u / (step) / 4; \\
  for (int k = 0; k < 5; k++) { timer_now(&t0); for (int r = 0; r < 4; r++) { register u32 d0 __asm("d0") = n; register unsigned char *a2 __asm("a2") = big + off; \\
      __asm volatile ("moveq #0,%%d3; moveq #0,%%d4; .balignw 16,0x4e71\\n 1:\\n .rept 4\\n" body "\\n .endr\\n subq.l #1,%0\\n jne 1b" : "+d"(d0), "+a"(a2) : : "d3", "d4", "memory", "cc"); } \\
    timer_now(&t1); u32 us = eclock_micros(&t0, &t1); if (us < best) best = us; } \\
  unsigned long long ps = ((unsigned long long)best * 1000000u) / ((unsigned long long)n * 16); \\
  printf("%s|-1|%lu\\n", name, (u32)ps); } while (0)
#define I(name, count, n) do { struct EClockVal t0, t1; u32 best = ~0u; \\
  for (int k = 0; k < 5; k++) { timer_now(&t0); register u32 d0 __asm("d0") = n; \\
      __asm volatile ("moveq #0,%%d3; moveq #0,%%d4; moveq #0,%%d5; .balignw 16,0x4e71\\n 1:\\n .rept " #count "/2\\n add.l %%d3,%%d4; add.l %%d3,%%d5\\n .endr\\n subq.l #1,%0\\n jne 1b" : "+d"(d0) : : "d3", "d4", "d5", "cc"); \\
    timer_now(&t1); u32 us = eclock_micros(&t0, &t1); if (us < best) best = us; } \\
  unsigned long long ps = ((unsigned long long)best * 1000000u) / ((unsigned long long)(n) * (count)); \\
  printf("%s|-1|%lu\\n", name, (u32)ps); } while (0)
#include <stdlib.h>
int main(void) {
  if (!timer_open()) return 20;
  big = (unsigned char *)(((u32)malloc(262144 + 140000 + 64) + 15) & ~15ul);''')
fix=lambda b:"\\n ".join(x.strip() for x in b.split(";"))
for n,b,k in C: print(f'  T("{n}", {k}, "{fix(b)}");')
for n,s,b in M: print(f'  W("{n}", {s}, "{fix(b).replace("%2","%1")}");')
for k in (2,4,6,12,16,32): print(f'  I("code {k}K", {k*512}, {3000//k});')
print("  timer_close(); return 0;\n}")
