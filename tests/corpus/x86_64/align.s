# Alignment inside .text: GNU `as` pads with its multi-byte NOP sequences, and
# so does wedge.
.text
  nop
  .align 16
  ret
  .align 32
  nop
  .align 64
  ret
  .align 8
  nop
  .align 4
  nop
  .align 2
  nop
