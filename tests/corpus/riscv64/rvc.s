# Automatic compression (C extension). Every instruction here has a shorter
# 16-bit form that GNU `as` under -march=rv64gc also picks.
.text
  nop
  addi a0, a0, 1
  addi a0, a0, 0
  addi a0, a1, 0
  addi a0, a0, -32
  addi a0, a0, 31
  addi a0, a0, 32
  addi a0, x0, 5
  li a0, 5
  li a0, 0
  lui a0, 1
  lui a0, 0x20
  # `li` expands to `lui` + `addiw`; each word is compressed on its own.
  li a0, 12345
  li a0, 0x800
  li a5, -2049
  jalr a0
  addiw a0, a0, -1
  sext.w a0, a0
  addi sp, sp, -32
  addi a0, sp, 16
  slli a0, a0, 3
  slli a0, a0, 40
  srli a0, a0, 63
  srai a5, a5, 7
  andi a0, a0, -32
  mv a0, a1
  add a0, a0, a1
  sub a0, a0, a1
  xor a0, a0, a1
  or a0, a0, a1
  and a0, a0, a1
  subw a0, a0, a1
  addw a0, a0, a1
  # Two-register ALU forms: `c.*` computes `rd = rd OP rs2`, so the source must
  # name `rd` on one side. The commutative ops fold either order, `sub`/`subw`
  # only `rd, rd, rs`.
  add s1, a0, s1
  add s1, s1, a0
  xor s1, a0, s1
  or s1, s1, a0
  and s1, a0, s1
  addw s1, a0, s1
  sub s1, s1, a0
  subw s1, s1, a0
  # These stay 32-bit: the compressed form cannot name the other operand.
  sub s1, a0, s1
  subw s1, a0, s1
  xor s1, a0, a1
  add s1, s1, x0
  ebreak
  ret
  j 1f
  beq a0, x0, 1f
  bnez a5, 1f
1:
  lw a0, 0(sp)
  lw a0, 4(a1)
  ld a0, 8(a1)
  ld a0, 504(sp)
  sw a0, 0(sp)
  sd a0, 248(a1)
  # These stay 32-bit: the immediate or the register pair is out of range.
  addi a0, a0, 33
  lui a1, 0x20
  ld a0, 512(sp)
  jal x0, 2f
  jalr x0, 0(a0)
2:
  ret
