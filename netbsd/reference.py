"""Run the single-user workload through the reference machine's serial port."""
import os
import select
import subprocess
import sys
import time

bench = sys.argv[1:] == ["--bench"]
reboot = sys.argv[1:] == ["--reboot"]
mount = (b"/rescue/mount_tmpfs tmpfs /tmp && /rescue/mknod -m 600 /tmp/dk0 b 168 0 "
         b"&& /rescue/mount_ffs -o update,rw /tmp/dk0 / && /rescue/mount\r")
save = (b"test ! -e /misa-file && echo 'Misa NetBSD 0105' >/misa-file "
        b"&& echo temporary >/tmp/misa-file && /rescue/sync && echo 'MISA saved'\r")
read = (b"test ! -e /tmp/misa-file && echo 'MISA read' && /rescue/cat /misa-file "
        b"&& echo 'MISA verified'\r")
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
        deadline = time.monotonic() + 60
        stage = "boot"
        second = False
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
            if stage == "boot" and data.endswith(b"RETURN for /rescue/sh: "):
                if second and not (b"unmounting done" in data and b"rebooting..." in data):
                    raise RuntimeError("missing clean guest reboot")
                vm.stdin.write(b"/rescue/sh\r" if reboot else b"\r")
                stage = "mount" if reboot else "shell"
            elif stage == "mount" and data.endswith(b"# "):
                vm.stdin.write(mount)
                stage = "shell"
            elif stage == "shell" and data.endswith(b"# "):
                if reboot and not (b"/tmp/dk0 on / type ffs (local)" in data.splitlines()
                                   and b"tmpfs on /tmp type tmpfs (local)" in data.splitlines()):
                    raise RuntimeError("missing writable root or tmpfs")
                vm.stdin.write(command)
                stage = "workload"
            elif stage == "workload" and data.endswith(b"# "):
                lines = data.splitlines()
                if bench:
                    if [s for s in lines if s.startswith(b"MISA ")] != expected:
                        raise RuntimeError("missing or incorrect memory workload output")
                elif b"child-ok" not in lines:
                    raise RuntimeError("child check failed")
                if reboot:
                    vm.stdin.write(read if second else save)
                    stage = "file"
                else:
                    vm.stdin.write(b"/rescue/halt -pq\r")
                    stage = "shutdown"
            elif stage == "file" and data.endswith(b"# "):
                lines = data.splitlines()
                if second:
                    if lines[-4:-1] != [b"MISA read", b"Misa NetBSD 0105", b"MISA verified"]:
                        raise RuntimeError("persisted file mismatch or stale tmpfs")
                    vm.stdin.write(b"/rescue/halt -pq\r")
                    stage = "shutdown"
                else:
                    if lines[-2] != b"MISA saved":
                        raise RuntimeError("write or sync failed")
                    # Keep the same process and QEMU overlay across the reset.
                    vm.stdin.write(b"/rescue/reboot -q\r")
                    data.clear()
                    stage = "boot"
                    second = True
            vm.stdin.flush()
        if (stage != "shutdown" or vm.wait(timeout=2) != 0 or b"power off..." not in data
                or (reboot and (not second or b"unmounting done" not in data))):
            raise RuntimeError(f"reference failed at stage {stage}")
    finally:
        if vm.poll() is None:
            vm.kill()
