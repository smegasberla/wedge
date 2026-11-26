.intel_syntax noprefix
# XMM registers belong to the SSE mnemonics only. An integer instruction must
# reject them instead of silently encoding the general-purpose register
# numbers they overlap (`add xmm0, xmm1` used to emit `01 c1`).
.text
  add xmm0, xmm1        # expect: E2012
  imul xmm2, xmm3       # expect: E2012
  push xmm4             # expect: E2012
  sub xmm5, [rax]       # expect: E2012
