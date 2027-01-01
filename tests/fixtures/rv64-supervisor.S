# Shared supervisor gigapages at zero and the start of the high half.
# Separate user mappings above 4 GiB exercise all three Sv39 levels.
.option norelax
.option norvc
.equ HIGH, 0xffffffc000000000
.equ USER, 0x140000000
.equ RESULT_CALL, 0x4d495341

.macro map base, offset, target, flags
    la t0, \base
    la t1, \target
    # PC-relative addresses can have the high supervisor prefix.
    slli t1, t1, 34
    srli t1, t1, 36
    ori t1, t1, \flags
    sd t1, \offset(t0)
.endm

.macro root base, middle, table, code, dest
    la t0, \base
    li t1, 15
    sd t1, 0(t0)
    srli \dest, t0, 12
    li t2, 1 << 63
    or \dest, \dest, t2
    addi t0, t0, 1024
    sd t1, 1024(t0)
    map \base, 40, \middle, 1
    map \middle, 0, \table, 1
    map \table, 0, \code, 27
.endm

.section .text.entry,"ax"
.globl _start
_start:
    la sp, stack_top
    csrw sscratch, sp
    root root_a, middle_a, table_a, user_a, s7
    root root_b, middle_b, table_b, user_b, s1
    map table_a, 8, data_a, 23
    map table_b, 16, user_b, 23
    la t0, data_a
    li t1, 10
    sd t1, 0(t0)
    la t0, data_b
    li t1, 40
    lr.d t2, (t0)
    bnez t2, fail
    sc.d t2, t1, (t0)
    bnez t2, fail

    li a7, RESULT_CALL
    li s5, USER
    li s3, USER + 4096
    li s6, USER + 8192
    la t0, high_entry
    li t1, HIGH
    add t0, t0, t1
    csrw satp, s7
    sfence.vma
    jr t0

high_entry:
    la s4, trap
    bgez s4, fail
    csrw stvec, s4
    li t0, 1 << 13
    csrs sstatus, t0             # FS = Initial
    csrw sepc, s5
    sret

.balign 4
trap:
    csrr t0, sstatus
    andi t1, t0, 256
    bnez t1, fail                # all expected traps originated in U
    bgez t0, fail                # SD set by the first user FP write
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
    ecall
from_a:
    li t1, 8
    bne t0, t1, fail
    li t1, 11
    bne a0, t1, fail
    li s0, 1
    csrw satp, s1
    sfence.vma
    csrw sepc, s5
    sret
repair:
    li t1, 13
    bne t0, t1, fail
    csrr t0, stval
    bne t0, s3, fail
    csrr t0, sepc
    addi t1, s5, 2
    bne t0, t1, fail
    map table_b, 8, data_b, 23
    sfence.vma s3, zero
    li s0, 2
    sret                         # retry the halfword-aligned load
fail:
    li a0, -1
    li a7, RESULT_CALL
    ecall

.section .user_a,"ax"
user_a:
    ld a0, 0(s3)
    fcvt.d.l f0, a0
    fcvt.l.d a0, f0
    addi a0, a0, 1
    ecall

.section .user_b,"ax"
user_b:
    .option rvc
    c.nop
    .option norvc
retry:
    ld a0, 0(s3)
    .option rvc
    c.nop
    .option norvc
    addi a0, a0, 2
    bnez s2, done
    mv s2, a0
    li t0, 0x00350513            # addi a0,a0,3
    sw t0, 8(s6)
    fence.i
    j retry
done:
    ecall

.section .bss,"aw",@nobits
.balign 4096
root_a:   .skip 4096
root_b:   .skip 4096
middle_a: .skip 4096
middle_b: .skip 4096
table_a:  .skip 4096
table_b:  .skip 4096
data_a:   .skip 4096
data_b:   .skip 4096
          .skip 4096
stack_top:
