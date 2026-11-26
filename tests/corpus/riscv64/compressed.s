.text
c.addi a0, 1
c.addi a0, -1
c.li a0, 5
c.li a0, -5
c.lui a0, 0x10
c.mv a0, a1
c.add a0, a1
c.sub a0, a1
c.xor a0, a1
c.or a0, a1
c.and a0, a1
c.subw a0, a1
c.addw a0, a1
c.slli a0, 3
c.srli a0, 3
c.srai a0, 3
c.andi a0, 3
c.andi a0, -3
c.addi4spn a0, sp, 16
c.addi4spn s0, sp, 8
c.addi16sp sp, -32
c.addi16sp sp, 16
c.lw a0, 4(a1)
c.ld a0, 8(a1)
c.sw a0, 4(a1)
c.sd a0, 8(a1)
c.lwsp a0, 4(sp)
c.ldsp a0, 8(sp)
c.swsp a0, 4(sp)
c.sdsp a0, 8(sp)
c.j target
c.beqz a0, target
c.bnez a0, target
c.jr a0
c.jalr a1
c.nop
c.ebreak
c.jr ra
target:
c.nop
