.text
.globl _start
_start:
  add x0, x1, x2
  add x0, x1, #16
  add x0, x1, #0x1000
  sub x0, x1, x2
  sub sp, sp, #32
  adds x0, x1, x2
  subs x0, x1, #1
  cmp x0, x1
  cmp x0, #5
  cmn x0, x1
  and x0, x1, x2
  orr x0, x1, x2
  eor x0, x1, x2
  ands x0, x1, #0xff
  orr x0, xzr, #0x5555555555555555
  tst x0, #1
  mov x0, x1
  mov x0, #1
  mov x0, #0
  mov x0, #-1
  mov x0, #0x1234
  movz x0, #0x5678
  movk x0, #0x1234, lsl #16
  movz x0, #0x1234
  movz x0, #0x1234, lsl #16
  movk x0, #1, lsl #32
  movn x0, #0
  add x0, x1, x2, lsl #3
  lsl x0, x1, #4
  lsr x0, x1, #4
  asr x0, x1, #4
  lsl x0, x1, x2
  neg x0, x1
  mvn x0, x1
  mul x0, x1, x2
  madd x0, x1, x2, x3
  msub x0, x1, x2, x3
  sdiv x0, x1, x2
  udiv x0, x1, x2
  ldr x0, [x1]
  ldr x0, [x1, #8]
  str x0, [x1, #16]
  ldr w0, [x1, #4]
  strb w0, [x1]
  ldrh w0, [x1, #2]
  ldrsw x0, [x1]
  ldr x0, [x1, #-8]
  ldr x0, [sp, #8]
  ldr x0, [x1, x2]
  ldr x0, [x1, #8]!
  ldr x0, [x1], #8
  stp x29, x30, [sp, #-16]!
  ldp x29, x30, [sp], #16
  stp x0, x1, [x2]
  b target
  bl func
  b.eq target
  cbz x0, target
  cbnz x0, target
  cbz w0, target
  cbnz w0, target
  cbz w7, target
  cbnz w19, target
  tbz x0, #3, target
  tbnz x0, #3, target
  ret
  br x0
  blr x1
  nop
  svc #0
target:
  ret
func:
  ret
