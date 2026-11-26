// Alignment inside .text: NOP fill, with the sub-instruction remainder zeroed.
.text
  nop
  .align 4
  ret
  .align 3
  nop
  .align 5
  ret
  .align 2
  nop
