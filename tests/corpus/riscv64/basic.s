.option norvc
.text
.globl _start
_start:
  addi a0, a0, 1
  addi a0, a0, -1
  addi a0, a0, 2047
  add a0, a1, a2
  sub a0, a1, a2
  sll a0, a1, a2
  slt a0, a1, a2
  sltu a0, a1, a2
  xor a0, a1, a2
  srl a0, a1, a2
  sra a0, a1, a2
  or a0, a1, a2
  and a0, a1, a2
  slti a0, a1, 5
  sltiu a0, a1, 5
  xori a0, a1, 0xff
  ori a0, a1, 0x7f
  andi a0, a1, 0x3f
  slli a0, a1, 4
  srli a0, a1, 4
  srai a0, a1, 4
  slli a0, a1, 40
  addw a0, a1, a2
  subw a0, a1, a2
  sllw a0, a1, a2
  srlw a0, a1, a2
  sraw a0, a1, a2
  addiw a0, a1, -5
  slliw a0, a1, 5
  srliw a0, a1, 5
  sraiw a0, a1, 5
  mul a0, a1, a2
  mulh a0, a1, a2
  mulhsu a0, a1, a2
  mulhu a0, a1, a2
  div a0, a1, a2
  divu a0, a1, a2
  rem a0, a1, a2
  remu a0, a1, a2
  mulw a0, a1, a2
  divw a0, a1, a2
  divuw a0, a1, a2
  remw a0, a1, a2
  remuw a0, a1, a2
  lb a0, 0(sp)
  lh a0, 2(sp)
  lw a0, 4(sp)
  ld a0, 8(sp)
  lbu a0, 1(sp)
  lhu a0, 2(sp)
  lwu a0, 4(sp)
  sb a0, 0(sp)
  sh a0, 2(sp)
  sw a0, 4(sp)
  sd a0, 8(sp)
  lw a0, -4(s0)
  sd ra, 8(sp)
  beq a0, a1, target
  bne a0, a1, target
  blt a0, a1, target
  bge a0, a1, target
  bltu a0, a1, target
  bgeu a0, a1, target
  beqz a0, target
  bnez a0, target
  bltz a0, target
  bgez a0, target
  blez a0, target
  bgtz a0, target
  bgt a0, a1, target
  ble a0, a1, target
  bgtu a0, a1, target
  bleu a0, a1, target
  jal target
  jal ra, target
  jalr a0
  jalr a0, a1, 0
  jalr a0, 4(a1)
  j target
  jr a0
  ret
  nop
  li a0, 0
  li a0, 1
  li a0, -1
  li a0, 2047
  li a0, -2048
  li a0, 0x12345678
  li a0, 0x800
  li a0, 0x7ff
  lui a0, 0x12345
  auipc a0, 1
  mv a0, a1
  not a0, a1
  neg a0, a1
  negw a0, a1
  sext.w a0, a1
  seqz a0, a1
  snez a0, a1
  sltz a0, a1
  sgtz a0, a1
  sgt a0, a1, a2
  sgtu a0, a1, a2
  csrr a0, 0x300
  csrw 0x300, a0
  csrrs a0, 0x300, a1
  ecall
  ebreak
  fence
  fence.i
  mret
  sret
  wfi


target:
  ret
func:
  ret
