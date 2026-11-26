.option norvc
.text
  lui a0, 0
  lui a0, 0xfffff
  auipc a0, 0x12345
  li a0, 0
  li a0, -2048
  li a0, 2047
  li a0, 0x7fffffff
  li a0, -2147483648
  li a0, 0x1000
  li a0, -0x1000
  li a0, 0x7ffff800
