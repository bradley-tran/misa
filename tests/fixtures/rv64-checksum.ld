ENTRY(_start)
PHDRS {
    code PT_LOAD FLAGS(5);
    data PT_LOAD FLAGS(6);
}
SECTIONS {
    . = 0x100010000;
    .entry : { KEEP(*(.text.entry)) } :code
    . = 0x100011000;
    .text : { *(.text.checksum) *(.text .text.*) *(.rodata .rodata.*) } :code
    . = ALIGN(4096);
    .data : { *(.data .data.* .sdata .sdata.*) } :data
    .bss (NOLOAD) : { *(.bss .bss.* .sbss .sbss.*) } :data
    /DISCARD/ : { *(.comment .eh_frame*) }
}
