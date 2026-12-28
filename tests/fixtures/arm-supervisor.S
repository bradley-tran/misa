.syntax unified
.arch armv5te
.arm
.equ USER_PC,   0x40000000
.equ USER_DATA, 0x40001000
.equ RESULT,    0x4d495341

.section .vectors,"ax"
    b _start
    b fail
    b service
    b fail
    b repair
    b fail
    b fail
    b fail

.section .text.entry,"ax"
.global _start
_start:
    ldr sp, =stack_top
    ldr r2, =table
    ldr r3, =root
    ldr r0, =0x412                @ low section, domain 0, privileged RW
    str r0, [r3]
    ldr r0, =table + 0x31        @ domain 1, coarse
    add r6, r3, #4096
    str r0, [r6]
    ldr r0, =user_a + 0xaa2      @ user RO
    str r0, [r2]
    ldr r0, =data_page + 0x572   @ only the first quarter allows user access
    str r0, [r2, #4]
    ldr r1, =data_page
    mov r0, #1
    str r0, [r1]
    mov r0, #40
    str r0, [r1, #1024]
    mcr p15, 0, r3, c2, c0, 0
    mov r0, #5                   @ domains 0 and 1 are clients
    mcr p15, 0, r0, c3, c0, 0
    mrc p15, 0, r0, c1, c0, 0
    orr r0, r0, #1
    mcr p15, 0, r0, c1, c0, 0
    b translated
translated:
    ldr r1, =USER_DATA
    mov r4, #0
    ldr r7, =RESULT
    ldr lr, =USER_PC
    msr spsr_cxsf, #0xd0
    movs pc, lr

repair:
    cmp r4, #0
    bne fail
    mrs r6, spsr
    and r6, r6, #31
    cmp r6, #16
    bne fail
    mrc p15, 0, r6, c5, c0, 0
    cmp r6, #0x1f                @ page permission fault in domain 1
    bne fail
    mrc p15, 0, r6, c6, c0, 0
    add r8, r1, #1024
    cmp r6, r8
    bne fail
    ldr r8, =USER_PC + 12        @ second LDR + 8
    cmp lr, r8
    bne fail
    ldr r8, =data_page + 0x5f2
    str r8, [r2, #4]
    mcr p15, 0, r6, c8, c7, 1
    mov r4, #1
    subs pc, lr, #8

service:
    mrs r6, spsr
    and r6, r6, #31
    cmp r6, #16
    bne fail
    cmp r4, #2
    beq patched
    cmp r4, #1
    bne fail
    cmp r0, #41
    bne fail
    ldr r6, =user_b + 0xaa2
    str r6, [r2]
    mov r6, #0
    mcr p15, 0, r6, c8, c7, 0
    mov r4, #2
    ldr lr, =USER_PC
    movs pc, lr

patched:
    cmp r0, #42
    bne fail
    @ Execute the same function twice in SVC without a mode change.
    ldr r6, =USER_PC + 256
    blx r6
    cmp r0, #42
    bne fail
    ldr r5, =user_b + 256
    ldr r8, =0xe3a0002b          @ mov r0, #43 via the writable low alias
    str r8, [r5]
    mov r5, #0
    mcr p15, 0, r5, c7, c10, 4
    mcr p15, 0, r5, c7, c5, 0
    blx r6
    cmp r0, #43
    bne fail
    svc #0
fail:
    msr cpsr_c, #0xd3
    mvn r0, #0
    ldr r7, =RESULT
    svc #0
.ltorg

.section .user_a,"ax"
user_a:
    ldr r5, [r1]
    ldr r0, [r1, #1024]          @ faults once
    add r0, r0, r5
    svc #0                       @ magic r7 in User mode must still vector

.section .user_b,"ax"
user_b:
    add r0, r0, #1
    svc #0
    .org 256
    mov r0, #42
    bx lr

.section .bss,"aw",%nobits
.balign 16384
root: .skip 16384
table: .skip 1024
.balign 4096
data_page: .skip 4096
    .skip 4096
stack_top:
