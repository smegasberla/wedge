.text
.globl _start
_start:
  movq $1, %rax
  movl %eax, %ebx
  addq %rax, %rbx
  leaq 8(%rax,%rbx,4), %rcx
  movzbl (%rax), %eax
  cmpq $0, %rax
  je done
  call fn
done:
  ret
fn:
  ret
