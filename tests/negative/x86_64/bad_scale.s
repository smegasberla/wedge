.intel_syntax noprefix
.text
  add eax, [rax+rcx*3] # expect: E2007
