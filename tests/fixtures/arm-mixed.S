    .syntax unified
    .arch armv5te
    .section .text.arm,"ax"
    .arm
    .globl arm_start
    .type arm_start,%function
arm_start:
    mov r4, #7
    mov r0, #0
    blx thumb_sum
    cmp r4, #7
    movne r0, #0
    ldr r7, =0x4d495341
    svc #0

    .type arm_outer,%function
arm_outer:
    push {r4, lr}
    mov r4, #0
    ldr r3, =thumb_sum
    blx r3
    pop {r4, pc}

    .type arm_double,%function
arm_double:
    str lr, [sp, #-4]!
    add r0, r0, r0
    ldr pc, [sp], #4
    .ltorg

    .section .text.thumb,"ax"
    .thumb
    .globl thumb_start
    .thumb_func
thumb_start:
    movs r4, #7
    movs r0, #0
    blx arm_outer
    cmp r4, #7
    beq 1f
    movs r0, #0
1:
    ldr r7, =0x4d495341
    svc #0
    .ltorg

    @ Both entries compute 2 * (6 + 5 + ... + 1) across two code pages.
    .thumb_func
thumb_sum:
    push {r4, lr}
    movs r4, #6
2:
    adds r0, r0, r4
    subs r4, #1
    bne 2b
    blx arm_double
    pop {r4, pc}
