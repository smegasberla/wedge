.intel_syntax noprefix
.text
mov rax, 5
mov eax, 5
mov al, 0x41
mov rbx, rax
mov rax, rbx
mov r8, r9
mov rax, 0x1122334455667788
add rax, 5
add rax, 0x1234
add eax, 0x1234
sub eax, 1
and rbx, rcx
or rdx, 1
xor eax, eax
cmp rax, rbx
cmp byte ptr [rax], 0
test rax, rax
test eax, 1
mov qword ptr [rax], 1
mov rax, qword ptr [rbx]
mov qword ptr [rbx+8], rax
mov rax, qword ptr [rbx+rcx*4+16]
mov dword ptr [rbp-4], 7
lea rax, [rbx+rcx*4+16]
lea rdi, [rip+0]
push rbp
pop rbp
push 5
push 0x1234
pop rax
inc rax
dec dword ptr [rax]
neg rax
not eax
imul rax, rbx
imul rax, rbx, 7
imul eax, dword ptr [rbx], 300
mul rbx
div rcx
shl rax, 1
shr eax, 3
sar rax, cl
call fn
fn:
ret
jmp done
je done2
done:
nop
done2:
ret 8
movzx eax, byte ptr [rbx]
movsx rax, word ptr [rbx]
movsxd rax, dword ptr [rbx]
setne al
cmovg rax, rbx
syscall
int3
hlt
ud2
endbr64
leave
cqo
