.intel_syntax noprefix
.text
_start:
  mov ecx, 10
1:
  dec ecx
  jnz 1b
  jmp 2f
  nop
2:
  call 3f
  ret
3:
  ret
  test eax, eax
  jne 1b
  jg 2b
  jle 3b
