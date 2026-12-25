//! Shared by the Windows host, generated code and the freestanding runtime.
#![allow(dead_code)]

pub const PAGE: usize = 4096;
pub const HIGH: usize = 1 << 32;
pub const GDT: usize = 0x8000;
pub const IDT: usize = 0x9000;
pub const STATE: usize = 0xa000;
pub const STACK_TOP: usize = 0x1_0000;
pub const RUNTIME: usize = STACK_TOP;
pub const DISPATCH_TABLE: usize = 0x8_0000;
pub const CODE_CACHE: usize = 0x10_0000;
pub const SHADOW: usize = 0x20_0000;
// One 8-byte x64 leaf entry for each of the 2^20 RV32 virtual pages.
pub const SHADOW_SIZE: usize = (1 << 20) * 8;
pub const RAM: usize = SHADOW + SHADOW_SIZE;
pub const RAM_SIZE: usize = 4 << 20;
pub const MEMORY_SIZE: usize = RAM + RAM_SIZE;

// The experiment executes from one fixed RV32 instruction page.
pub const CODE_VA: u32 = 0x1000;
pub const TRANSLATE: u8 = 0xe0;
pub const BREAK: u8 = 0xe1;
pub const BUG: u8 = 0xe3;
pub const BUDGET: u8 = 0xe4;

#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct Cpu {
    pub x: [u32; 32],
    pub pc: u32,
    pub satp: u32,
    pub stvec: u32,
    pub sepc: u32,
    pub scause: u32,
    pub stval: u32,
    pub faults: u32,
    pub blocks_left: u32,
}

pub const BLOCK_LIMIT: u32 = 100_000;
pub const PC: usize = core::mem::offset_of!(Cpu, pc);
pub const LEFT: usize = core::mem::offset_of!(Cpu, blocks_left);
