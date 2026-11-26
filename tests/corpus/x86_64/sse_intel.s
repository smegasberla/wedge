# The same SSE subset written in Intel syntax: the parser normalises operand
# order, so the bytes must match GNU `as` exactly.
.intel_syntax noprefix
.text
  movss xmm0, xmm1
  movsd xmm2, [rax]
  movaps [rax], xmm3
  addsd xmm0, xmm1
  mulss xmm4, [rdi+8]
  xorps xmm0, xmm0
  ucomisd xmm1, xmm0
  cvtsi2sd xmm0, rax
  cvttsd2si rax, xmm0
  movdqa xmm1, xmm2
  pxor xmm0, xmm0
