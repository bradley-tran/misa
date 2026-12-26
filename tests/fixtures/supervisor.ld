ENTRY(_start)
PHDRS {
    code PT_LOAD FLAGS(5);
    data PT_LOAD FLAGS(6);
}
SECTIONS {
    . = 0x10000;
    .text : { KEEP(*(.text.entry)) *(.text .text.*) } :code
    . = ALIGN(4096);
    .user_a : { KEEP(*(.user_a)) } :code
    . = ALIGN(4096);
    .user_b : { KEEP(*(.user_b)) } :code
    . = ALIGN(4096);
    .bss (NOLOAD) : { *(.bss .bss.*) } :data
    /DISCARD/ : { *(.comment .eh_frame*) }
}
