    .syntax unified
    .arch armv5te
    .section .text.arm,"ax"
    .arm
    .globl arm_start
    .type arm_start,%function
arm_start:
    @ Pack two signed vectors on the stack and copy them in Thumb state.
    sub sp, sp, #16
    mov r0, sp
    ldr r2, =0xfffc0003
    ldr r3, =0xfffa0006
    stmia r0!, {r2, r3}
    mov r1, r0
    mov r0, sp
    blx thumb_copy
    ldmdb r1!, {r6, r8}
    add sp, sp, #16

    @ 3*6 + (-4)*(-6) = 42. Only the doubling in QDSUB saturates.
    smulbb r0, r6, r8
    smlatt r0, r6, r8, r0
    mov r1, #0x40000000
    qdsub r0, r0, r1
    ldr r7, =0x4d495341
    svc #0
    .ltorg

    .section .text.thumb,"ax"
    .thumb
    .thumb_func
thumb_copy:
    ldmia r0!, {r4, r5}
    stmia r1!, {r4, r5}
    bx lr
