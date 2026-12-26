# Two user address spaces share the same code and data VAs. Each root
# also has a supervisor-only identity megapage for the low 4 MiB.
.option norvc
.option norelax
.equ USER_PC, 0x40000000
.equ USER_DATA, 0x40001000
.equ RESULT_CALL, 0x4d495341

.macro map base, offset, target, flags
    la t0, \base
    la t1, \target
    srli t1, t1, 2
    ori t1, t1, \flags
    sw t1, \offset(t0)
.endm

.macro switch root
    la t0, \root
    srli t0, t0, 12
    li t1, 0x80000000
    or t0, t0, t1
    csrw satp, t0
    sfence.vma
    li t0, USER_PC
    csrw sepc, t0
    sret
.endm

.section .text.entry,"ax"
.globl _start
_start:
    la sp, stack_top
    la t0, trap
    csrw stvec, t0
    csrw sscratch, sp
    li t0, 15
    la t1, root_a
    sw t0, 0(t1)
    la t1, root_b
    sw t0, 0(t1)
    map root_a, 1024, table_a, 1
    map root_b, 1024, table_b, 1
    map table_a, 0, user_a, 27   # U RX
    map table_a, 4, data_a, 23   # U RW
    map table_b, 0, user_b, 27
    map table_b, 8, user_b, 23   # writable code alias
    la t0, data_a
    li t1, 10
    sw t1, 0(t0)
    la t0, data_b
    li t2, 4
    mul t2, t1, t2
    lr.w t3, (t0)
    bnez t3, fail
    sc.w t3, t2, (t0)
    bnez t3, fail
    li s0, 0
    li s2, 0
    li a7, RESULT_CALL
    switch root_a

.balign 4
trap:
    csrr t0, sstatus
    andi t0, t0, 256
    bnez t0, fail              # expected a trap from U
    csrr t0, sscratch
    bne t0, sp, fail
    csrr t0, scause
    beqz s0, from_a
    li t1, 1
    beq s0, t1, repair
    li t1, 8
    bne t0, t1, fail
    li t1, 42
    bne s2, t1, fail
    li t1, 43
    bne a0, t1, fail
    ecall                      # only S can report the result
from_a:
    li t1, 8
    bne t0, t1, fail
    li t1, 11
    bne a0, t1, fail
    li s0, 1
    switch root_b
repair:
    li t1, 13
    bne t0, t1, fail
    csrr t0, stval
    li t1, USER_DATA
    bne t0, t1, fail
    csrr t0, sepc
    li t1, USER_PC + 4
    bne t0, t1, fail
    map table_b, 4, data_b, 23
    li t0, USER_DATA
    sfence.vma t0, zero
    li s0, 2
    sret                       # retry the exact load
fail:
    li a0, -1
    li a7, RESULT_CALL
    ecall

.section .user_a,"ax"
user_a:
    lui t3, 0x40001
    lw a0, 0(t3)
    addi a0, a0, 1
    ecall

.section .user_b,"ax"
user_b:
    lui t3, 0x40001
retry:
    lw a0, 0(t3)               # faults once, then reads 40
    addi a0, a0, 2
    bnez s2, done
    mv s2, a0
    lui t4, 0x40002
    li t5, 0x00350513          # addi a0,a0,3
    sw t5, 8(t4)
    fence.i
    j retry                    # cached PC, no intervening trap or SFENCE
done:
    ecall

.section .bss,"aw",@nobits
.balign 4096
root_a:  .skip 4096
root_b:  .skip 4096
table_a: .skip 4096
table_b: .skip 4096
data_a:  .skip 4096
data_b:  .skip 4096
         .skip 4096
stack_top:
