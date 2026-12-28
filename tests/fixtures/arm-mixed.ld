PHDRS {
    code PT_LOAD FLAGS(5);
}
SECTIONS {
    . = 0x10000;
    .arm : { KEEP(*(.text.arm)) } :code
    . = 0x11000;
    .thumb : { KEEP(*(.text.thumb)) } :code
    /DISCARD/ : { *(.comment .eh_frame* .ARM.exidx* .ARM.extab*) }
}
