.text
  and x0, x1, #0xff00ff00ff00ff00
  and w0, w1, #0xff00ff00
  orr x0, x1, #0x1
  ands x0, x1, #0x0f0f0f0f0f0f0f0f
  orr w0, w1, #0x55555555
  eor w0, w1, #0x80000000
  tst x0, #0x8000000000000000
  mov x0, #0xffffffffffffffff
  mov w0, #0xffff0000
  lsl x0, x1, #63
  lsr w0, w1, #31
  asr x0, x1, #1
  movz x0, #0xabcd, lsl #48
  movk x0, #0x1234, lsl #32
  movn x0, #0x1234
  neg x0, x1
  mvn w0, w1
  mul x0, x1, x2
  sdiv w0, w1, w2
