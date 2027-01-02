"""Run the single-user workload through the reference machine's serial port."""
import os
import select
import subprocess
import sys
import time

bench = sys.argv[1:] == ["--bench"]
command = (b"/bin/misa-workload && echo 'MISA workload ok'\r" if bench else
           b"echo shell=$$ && /bin/sh -c 'echo child=$$' && echo child-ok\r")
expected = [b"MISA memory begin", b"MISA memory end",
            b"MISA memory ba250d9a", b"MISA workload ok"]

subprocess.run(["sha256sum", "/kernel", "/rootfs.img"], check=True)
subprocess.run(["qemu-system-riscv64", "--version"], check=True)
cmd = [
    "qemu-system-riscv64", "-machine", "virt", "-cpu", "rv64,sstc=false",
    # Use an instruction clock so host scheduling delays do not advance
    # the guest timer while NetBSD is polling the final virtio flush.
    "-icount", "shift=3",
    "-smp", "1", "-m", "128M", "-display", "none", "-monitor", "none",
    "-serial", "stdio", "-nic", "none", "-kernel", "/kernel",
    "-bios", "/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin",
    "-global", "virtio-mmio.force-legacy=false",
    "-drive", "if=none,id=root,format=raw,snapshot=on,file=/rootfs.img",
    "-device", "virtio-blk-device,drive=root", "-append", "root=dk0 -s",
]
with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as vm:
    try:
        deadline = time.monotonic() + 30
        stage = 0
        data = bytearray()
        while select.select([vm.stdout], [], [], max(0, deadline - time.monotonic()))[0]:
            chunk = os.read(vm.stdout.fileno(), 4096)
            if not chunk:
                break
            sys.stdout.buffer.write(chunk)
            data.extend(chunk)
            if len(data) > 16 << 20 or time.monotonic() > deadline:
                raise RuntimeError("QEMU exceeded session limit")
            if any(marker in data for marker in (b"panic:", b"fatal trap",
                                                 b"fatal exception", b"Stopped in ")):
                raise RuntimeError(f"NetBSD kernel failure at stage {stage}")
            if stage == 0 and b"Enter pathname of shell" in data and data.endswith(b": "):
                vm.stdin.write(b"\r")
                stage = 1
            elif stage == 1 and data.endswith(b"# "):
                vm.stdin.write(command)
                stage = 2
            elif stage == 2 and data.endswith(b"# "):
                lines = data.splitlines()
                if bench:
                    if [s for s in lines if s.startswith(b"MISA ")] != expected:
                        raise RuntimeError("missing or incorrect memory workload output")
                elif b"child-ok" not in lines:
                    raise RuntimeError("child check failed")
                vm.stdin.write(b"/rescue/halt -pq\r")
                stage = 3
            vm.stdin.flush()
        if stage != 3 or vm.wait(timeout=2) != 0 or b"power off..." not in data:
            raise RuntimeError(f"reference failed at stage {stage}")
    finally:
        if vm.poll() is None:
            vm.kill()
