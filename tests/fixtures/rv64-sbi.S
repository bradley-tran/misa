# One image for Misa and QEMU virt with OpenSBI. The stack is unused.
.option norelax
.option norvc
.equ TIME, 0x54494d45
.equ DBCN, 0x4442434e
.equ SRST, 0x53525354
.equ HIGH, 0xffffffc000000000

.macro probe eid
    li a0, \eid
    li a6, 3
    li a7, 0x10
    ecall
    bnez a0, fail
    beqz a1, fail
.endm

.section .rodata
mapped_msg: .ascii "Sv39 active\n"
.equ mapped_len, . - mapped_msg
timer_msg: .ascii "Timer handled\n"
.equ timer_len, . - timer_msg

.section .text.entry,"ax"
.globl _start
_start:
    bnez a0, fail
    li t0, 0x87e00000
    bne a1, t0, fail
    lwu t0, 0(a1)
    li t1, 0xedfe0dd0
    bne t0, t1, fail
    csrr t0, satp
    bnez t0, fail
    csrci sstatus, 2
    csrw sie, zero
    la t0, fail
    csrw stvec, t0
    probe TIME
    probe DBCN
    probe SRST

    # Keep physical buffers across the transition to a high virtual PC.
    la s1, mapped_msg
    la s2, timer_msg
    la t0, root
    ld t1, 16(t0)
    bnez t1, fail
    li t1, 0x200000cf           # 1 GiB leaf at PA 0x80000000, RWXAD
    sd t1, 16(t0)               # identity, VPN[2] = 2
    addi t2, t0, 1024
    sd t1, 1024(t2)             # high half, VPN[2] = 256
    la t2, mapped
    li t1, HIGH - 0x80000000
    add t2, t2, t1
    srli t0, t0, 12
    li t1, 1 << 63
    or t0, t0, t1
    csrw satp, t0
    sfence.vma
    jr t2

mapped:
    auipc t0, 0
    bgez t0, fail
    la t0, trap
    csrw stvec, t0
    mv a1, s1
    li a0, mapped_len
    jal ra, print
    li s0, 0
    la s3, after_enable
    rdtime s4
    li t0, 100000
    add s4, s4, t0
    mv a0, s4
    li a6, 0
    li a7, TIME
    ecall
    bnez a0, fail

    # Wait with global delivery masked. Even an early expiry or a spurious
    # wakeup must deliver at the same PC once SIE is set.
    li t0, 32
    csrs sie, t0
wait:
    wfi
    csrr t0, sip
    andi t0, t0, 32
    beqz t0, wait
    csrsi sstatus, 2
after_enable:
    li t0, 1
    bne s0, t0, fail
    mv a1, s2
    li a0, timer_len
    jal ra, print
    li a0, 0
    li a1, 0
    li a6, 0
    li a7, SRST
    ecall
    # A normal shutdown cannot return. If it does, make the reference
    # check time out instead of letting a failure reset look successful.
1:  j 1b
fail:
    li a0, 0
    li a1, 1
    li a6, 0
    li a7, SRST
    ecall
    j fail

print:
    mv t0, a0
    mv t1, a1
    li a2, 0
    li a6, 0
    li a7, DBCN
    ecall
    bnez a0, fail
    bltu t0, a1, fail
    beqz a1, fail
    beq t0, a1, 1f
    # Retry a partial write with the remaining physical buffer.
    sub a0, t0, a1
    add a1, t1, a1
    j print
1:
    ret

trap:
    csrr t0, scause
    li t1, 0x8000000000000005
    bne t0, t1, fail
    csrr t0, sepc
    bne t0, s3, fail
    rdtime t0
    bltu t0, s4, fail
    addi s0, s0, 1
    li a0, -1
    li a6, 0
    li a7, TIME
    ecall
    bnez a0, fail
    sret

.section .bss,"aw",@nobits
.balign 4096
root: .space 4096
