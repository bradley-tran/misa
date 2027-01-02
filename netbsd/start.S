/* Static NetBSD/riscv64 application. The kernel supplies a user stack.
 * See NetBSD sys/arch/riscv/riscv/syscall.c and lib/libc/arch/riscv/SYS.h.
 */
    .section .note.netbsd.ident,"a",@note
    .balign 4
    .long 7, 4, 1
    .asciz "NetBSD"
    .balign 4
    .long 1101000000

    .text
    .globl _start
_start:
    call workload
exit:
    li t6, 1                  /* SYS_exit */
    ecall
    ebreak

    .globl output
output:
    mv a2, a1
    mv a1, a0
    li a0, 1
    li t6, 4                  /* SYS_write */
    ecall
    /* Success skips an eight-byte error branch. Keep its width fixed. */
    .option push
    .option norvc
    j failed
    nop
    .option pop
    bne a0, a2, failed
    ret
failed:
    li a0, 1
    j exit
