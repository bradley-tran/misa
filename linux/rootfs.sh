#!/bin/sh
set -eu
# Share the RAM image's files and applet links. devtmpfs supplies disk /dev.
mkdir /rootfs
while read -r kind path src mode rest; do
    case "$kind" in
        dir) install -d -m "$src" "/rootfs$path" ;;
        file)
            if [ "$path" = /ram-init ]; then path=/init; fi
            install -m "$mode" "$src" "/rootfs$path" ;;
        slink) ln -s "$src" "/rootfs$path" ;;
        nod) ;;
        *) exit 1 ;;
    esac
done </initramfs.list
if [ -f /workload ]; then
    install -m 0755 /workload /rootfs/bin/misa-workload
fi
# Fixed metadata and directory ordering, independent of the Docker storage driver.
tar --sort=name --mtime="@$SOURCE_DATE_EPOCH" --owner=0 --group=0 \
    --format=gnu -cf /tree.tar -C /rootfs .
genext2fs -B 4096 -b 8192 -N 2048 -a /tree.tar /out/rootfs.ext2
e2fsck -fn /out/rootfs.ext2
