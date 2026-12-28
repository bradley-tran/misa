ENTRY(_start)
PHDRS {
    vectors PT_LOAD FLAGS(5);
    code PT_LOAD FLAGS(5);
    data PT_LOAD FLAGS(6);
}
SECTIONS {
    . = 0;
    .vectors : { KEEP(*(.vectors)) } :vectors
    . = 0x10000;
    .text : { KEEP(*(.text.entry)) } :code
    . = ALIGN(4096);
    .user_a : { KEEP(*(.user_a)) } :code
    . = ALIGN(4096);
    .user_b : { KEEP(*(.user_b)) } :code
    . = ALIGN(16384);
    .bss (NOLOAD) : { *(.bss .bss.*) } :data
    /DISCARD/ : { *(.comment .eh_frame* .ARM.exidx* .ARM.extab*) }
}
