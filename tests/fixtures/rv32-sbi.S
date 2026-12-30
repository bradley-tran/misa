# An S-mode guest of the diskless RV32 SBI machine. No stack or firmware.
.option norvc
.option norelax
.equ ALIAS, 0x40000000
.equ TIME, 0x54494d45
.equ DBCN, 0x4442434e
.equ SRST, 0x53525354

.section .rodata
mapped_msg: .ascii "Sv32 active\n"
.equ mapped_len, . - mapped_msg
timer_msg: .ascii "Timer handled\n"
.equ timer_len, . - timer_msg

.section .text.entry,"ax"
.globl _start
_start:
    bnez a0, fail
    li t0, 0x07e00000
    bne a1, t0, fail
    lw t0, 0(a1)
    li t1, 0xedfe0dd0         # FDT magic, read as little-endian
    bne t0, t1, fail
    csrr t0, satp
    bnez t0, fail

    # Keep the handler and DBCN physical buffers in the identity mapping.
    la t0, trap
    csrw stvec, t0
    la s1, mapped_msg
    la s2, timer_msg
    la t0, root
    lw t1, 0(t0)
    bnez t1, fail             # BSS must be fresh on every boot
    li t1, 15                 # supervisor RWX megapage at VA 0
    sw t1, 0(t0)
    li t1, 11                 # RX alias of the same PA at VA 0x40000000
    sw t1, 1024(t0)
    srli t0, t0, 12
    li t1, 0x80000000
    or t0, t0, t1
    csrw satp, t0
    sfence.vma
    la t0, mapped
    li t1, ALIAS
    add t0, t0, t1
    jr t0

mapped:
    auipc t0, 0
    bltu t0, t1, fail
    mv a1, s1
    li a0, mapped_len
    jal ra, print

    la s3, after_wait
    li s0, 0
    rdtimeh a1
    bnez a1, fail
    rdtime a0
    addi a0, a0, 1000
    mv s4, a0
    li a6, 0
    li a7, TIME
    ecall
    bnez a0, fail
    li t0, 32
    csrs sie, t0
    csrsi sstatus, 2
    wfi
after_wait:
    li t0, 1
    bne s0, t0, fail
    mv a1, s2
    li a0, timer_len
    jal ra, print
    li a0, 1                  # cold reboot
    li a1, 0
    li a6, 0
    li a7, SRST
    ecall

fail:
    li a0, 0
    li a1, 1                  # system failure
    li a6, 0
    li a7, SRST
    ecall
    j fail

print:
    mv t0, a0
    li a2, 0
    li a6, 0
    li a7, DBCN
    ecall
    bnez a0, fail
    bne a1, t0, fail
    ret

.balign 4
trap:
    csrr t0, scause
    li t1, 0x80000005
    bne t0, t1, fail
    csrr t0, sepc
    bne t0, s3, fail
    rdtime t0
    bltu t0, s4, fail
    addi s0, s0, 1
    li a0, -1                 # disarm TIME before returning to the alias
    li a1, -1
    li a6, 0
    li a7, TIME
    ecall
    bnez a0, fail
    sret

.section .bss,"aw",@nobits
.balign 4096
root: .space 4096
