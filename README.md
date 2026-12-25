# Misa

Misa (Multiple ISA) emulator is a CPU emulation engine using dynamic binary translation on Windows Hypervisor Platform (WHP) to run non-native Linux distros on Windows.

This is primarily an experimental project to test out several WHP capabilities.

There are currently two main targets:

1. RV32IMA
Trying to leverage hardware-assisted memory virtualization to accelerate a foreign ISA's MMU.

2. ARMv5TE
To measure the effectivness of a direct 1:1 GPR mapping with WHP's Virtual Processor Registers.
