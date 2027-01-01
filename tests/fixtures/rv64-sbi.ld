ENTRY(_start)
PHDRS {
    code PT_LOAD FLAGS(5);
    data PT_LOAD FLAGS(6);
}
SECTIONS {
    . = 0x80200000;
    .text : { KEEP(*(.text.entry)) *(.text .text.*) *(.rodata .rodata.*) } :code
    . = ALIGN(4096);
    .bss (NOLOAD) : { *(.bss .bss.*) } :data
    /DISCARD/ : { *(.comment .eh_frame*) }
}
