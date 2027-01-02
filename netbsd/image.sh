#!/bin/sh
set -eu
mkdir -p root/bin root/sbin root/dev root/etc root/tmp root/var/run out
tar -xzf /rescue.tgz -C root ./rescue
ln root/rescue/init root/sbin/init
ln root/rescue/sh root/bin/sh
cross=riscv64-unknown-elf-
"${cross}gcc" -O2 -Wall -Werror -march=rv64gc -mabi=lp64d -ffreestanding \
    -nostdlib -static -s -Wl,--no-relax -o root/bin/misa-workload start.S workload.c
"${cross}readelf" -hln root/bin/misa-workload >out/workload.elf.txt
grep -Eq 'Type: +EXEC ' out/workload.elf.txt
grep -Eq 'Class: +ELF64' out/workload.elf.txt
grep -Eq 'Machine: +RISC-V' out/workload.elf.txt
grep -Eq 'NetBSD.*IDENT' out/workload.elf.txt
if grep -Eq 'INTERP|DYNAMIC|RWE' out/workload.elf.txt; then exit 1; fi
printf 'console "/usr/libexec/getty std.9600" vt100 on secure\n' >root/etc/ttys
# The riscv port uses sys/conf/majors.std. Create devices in the image only.
cat >devices <<'EOF'
. type=dir uid=0 gid=0 mode=0755
dev type=dir uid=0 gid=0 mode=0755
console type=char device=netbsd,240,0 uid=0 gid=0 mode=0600
tty type=char device=netbsd,241,0 uid=0 gid=0 mode=0666
null type=char device=netbsd,242,2 uid=0 gid=0 mode=0666
zero type=char device=netbsd,242,12 uid=0 gid=0 mode=0666
..
..
EOF
makefs -t ffs -B little -T 1700000000 -s 30m -F devices root.ffs root
# makefs 20190105-3 stores two process pointers in the in-core section
# of each FFS superblock. Clear the unused 64-bit slots in both copies.
for offset in 8192 16384; do
    dd if=/dev/zero of=root.ffs bs=1 seek=$((offset+832)) count=16 conv=notrunc
done
truncate -s 0 out/rootfs.img
truncate -s 32M out/rootfs.img
sfdisk out/rootfs.img <<'EOF'
label: gpt
label-id: a43f50be-016a-4afa-b42a-dc5a5c13c7a6
start=2048,size=61440,type=49f48d5a-b10e-11dc-b99b-0019d1879648,uuid=7ab86211-f86a-469b-ae57-f003c1f0ba21,name="netbsd-root"
EOF
dd if=root.ffs of=out/rootfs.img conv=notrunc bs=1M seek=1
cd out
sha256sum rootfs.img workload.elf.txt >SHA256SUMS
