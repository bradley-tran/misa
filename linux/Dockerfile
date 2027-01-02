FROM debian:bookworm-20250630-slim@sha256:6ac2c08566499cc2415926653cf2ed7c3aedac445675a013cc09469c9e118fdd AS builder
RUN rm /etc/apt/sources.list.d/debian.sources && \
    echo "deb [check-valid-until=no] http://snapshot.debian.org/archive/debian/20250701T000000Z/ bookworm main" > /etc/apt/sources.list && \
    apt-get update && apt-get install -y --no-install-recommends \
    bc bison build-essential flex libelf-dev libssl-dev xz-utils

FROM builder AS sources
ADD --checksum=sha256:0e22e6982e42f40039ea32c2de45a49fb58800db2dc83f7838591f2c7fc8bea9 https://cdn.kernel.org/pub/tools/crosstool/files/bin/x86_64/14.2.0/x86_64-gcc-14.2.0-nolibc-riscv32-linux.tar.xz /toolchain.tar.xz
RUN tar xf /toolchain.tar.xz -C /opt
ADD --checksum=sha256:392e4f76ff9c70efabf4dc6d35ed340934b8b8c58e1c02fe8e19c53d842d37d5 https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-6.12.123.tar.xz /linux.tar.xz

FROM builder AS userspace
RUN apt-get install -y --no-install-recommends \
    ca-certificates cpio file gawk gzip patch python3 rsync unzip wget zip bzip2
COPY --from=archives /buildroot-2025.02.21.tar.xz /buildroot.tar.xz
WORKDIR /buildroot
RUN echo '858c945fd98894e68c0ee92ed70fe3f083eff32776da25c42605394993ac0a07  /buildroot.tar.xz' | sha256sum -c - && \
    tar xf /buildroot.tar.xz --strip-components=1
COPY --from=sources /linux.tar.xz /src/linux-6.12.123.tar.xz
ARG USER_CONFIG=buildroot.config
COPY $USER_CONFIG /buildroot.config
ENV FORCE_UNSAFE_CONFIGURE=1
RUN sed -i 's/\r$//' /buildroot.config && make BR2_DEFCONFIG=/buildroot.config defconfig
RUN --mount=type=cache,target=/buildroot/dl make source
RUN --mount=type=cache,target=/buildroot/dl make toolchain

FROM userspace AS busybox
ENV SOURCE_DATE_EPOCH=1751328000
# A clean stage may receive an empty download cache even though the
# toolchain layer contains the download stamp left by "make source".
RUN --mount=type=cache,target=/buildroot/dl make busybox-dirclean && make busybox-patch && \
    make -C output/build/busybox-1.37.0 allnoconfig
COPY busybox.config /misa-busybox.config
RUN --mount=type=cache,target=/buildroot/dl set -eu; \
    sed -i 's/\r$//' /misa-busybox.config; \
    bb=output/build/busybox-1.37.0; \
    support/kconfig/merge_config.sh -m -O "$bb" "$bb/.config" /misa-busybox.config; \
    cp "$bb/.config" /busybox.config; make busybox; \
    while read -r option; do grep -Fxq "$option" "$bb/.config" || { echo "Missing $option"; exit 1; }; done </misa-busybox.config; \
    mkdir /guest; cp .config /guest/buildroot.config; cp "$bb/.config" /guest/busybox.config; \
    cross=output/host/bin/riscv32-buildroot-linux-musl-; \
    if [ "$USER_CONFIG" = arm-buildroot.config ]; then cross=output/host/bin/arm-buildroot-linux-musleabi-; fi; \
    "$cross"strip -o /guest/busybox output/target/bin/busybox; \
    "$cross"readelf -hlA /guest/busybox > /guest/busybox.elf.txt
# Binutils also lists the multiply and atomic subsets implied by M and A.
RUN cd /guest && cat busybox.elf.txt && \
    grep -Eq 'Class: +ELF32' busybox.elf.txt && \
    grep -Eq 'Data: .*little endian' busybox.elf.txt && \
    grep -Eq 'Type: +EXEC ' busybox.elf.txt && \
    ! grep -Eq 'INTERP|DYNAMIC' busybox.elf.txt && \
    if [ "$USER_CONFIG" = arm-buildroot.config ]; then \
        grep -Eq 'Machine: +ARM' busybox.elf.txt && \
        grep -Eq 'Flags: .*Version5 EABI, soft-float ABI' busybox.elf.txt && \
        grep -Eq 'Tag_CPU_arch: v5TEJ?$' busybox.elf.txt && \
        ! grep -Eq 'Tag_FP_arch|Tag_ABI_VFP_args' busybox.elf.txt; \
    else \
        grep -Eq 'Machine: +RISC-V' busybox.elf.txt && \
        grep -Eq 'Flags: +0x0$' busybox.elf.txt && \
        grep -Fq 'Tag_RISCV_arch: "rv32i2p1_m2p0_a2p1_zicsr2p0_zifencei2p0_zmmul1p0_zaamo1p0_zalrsc1p0"' busybox.elf.txt; \
    fi

FROM builder AS arm-sources
ADD --checksum=sha256:11db633415164c2b99b1616b67cdc2ebdbe7a57e19f88734e2104dc8449c2642 https://cdn.kernel.org/pub/tools/crosstool/files/bin/x86_64/14.2.0/x86_64-gcc-14.2.0-nolibc-arm-linux-gnueabi.tar.xz /toolchain.tar.xz
RUN tar xf /toolchain.tar.xz -C /opt
ADD --checksum=sha256:392e4f76ff9c70efabf4dc6d35ed340934b8b8c58e1c02fe8e19c53d842d37d5 https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-6.12.123.tar.xz /linux.tar.xz
WORKDIR /linux
RUN tar xf /linux.tar.xz --strip-components=1

FROM arm-sources AS arm-kernel
ENV ARCH=arm CROSS_COMPILE=/opt/gcc-14.2.0-nolibc/arm-linux-gnueabi/bin/arm-linux-gnueabi- \
    KBUILD_BUILD_VERSION=1 KBUILD_BUILD_USER=misa KBUILD_BUILD_HOST=builder \
    KBUILD_BUILD_TIMESTAMP="2025-07-01 00:00:00 UTC" SOURCE_DATE_EPOCH=1751328000
COPY arm.config init initramfs.list /
COPY arm-inittab /inittab
RUN sed -i 's/\r$//' /arm.config /init /initramfs.list /inittab && make KCONFIG_ALLCONFIG=/arm.config allnoconfig && \
    for option in $(grep '=y$' /arm.config); do grep -qx "$option" .config || { echo "Missing $option"; exit 1; }; done && \
    for name in $(sed -n 's/=n$//p' /arm.config); do if grep -qx "$name=y" .config; then echo "Unexpected $name"; exit 1; fi; done
COPY --from=busybox /guest/ /out/
RUN grep -Fxq 'CONFIG_INITRAMFS_SOURCE="/initramfs.list"' .config && \
    cp /out/busybox /busybox && make -j"$(nproc)" Image && \
    cp arch/arm/boot/Image System.map /out/ && cp .config /out/kernel.config && \
    cd /out && sha256sum Image System.map kernel.config buildroot.config busybox.config busybox busybox.elf.txt > SHA256SUMS

FROM busybox AS arm-disk-base
RUN apt-get install -y --no-install-recommends genext2fs e2fsprogs
COPY initramfs.list init rootfs.sh /
COPY arm-inittab /inittab
RUN sed -i 's/\r$//' /init /initramfs.list /inittab /rootfs.sh && \
    mkdir /out && cp /guest/busybox /busybox

FROM arm-disk-base AS arm-disk
RUN sh /rootfs.sh

FROM arm-disk-base AS arm-benchmark
COPY workload.c memory.h /
RUN set -eu; cross=output/host/bin/arm-buildroot-linux-musleabi-; \
    "$cross"gcc -O2 -static -s -Wall -Werror -DMISA_FILE_ONLY /workload.c -o /workload; \
    "$cross"readelf -hlA /workload > /out/workload.elf.txt; \
    grep -Eq 'Class: +ELF32' /out/workload.elf.txt; \
    grep -Eq 'Data: .*little endian' /out/workload.elf.txt; \
    grep -Eq 'Machine: +ARM' /out/workload.elf.txt; \
    grep -Eq 'Type: +EXEC ' /out/workload.elf.txt; \
    grep -Eq 'Flags: .*Version5 EABI, soft-float ABI' /out/workload.elf.txt; \
    grep -Eq 'Tag_CPU_arch: v5TEJ?$' /out/workload.elf.txt; \
    if grep -Eq 'INTERP|DYNAMIC|Tag_FP_arch|Tag_ABI_VFP_args' /out/workload.elf.txt; then exit 1; fi; \
    sh /rootfs.sh; mv /out/rootfs.ext2 /out/benchmark.ext2

FROM arm-kernel AS arm-images
COPY --from=arm-disk /out/rootfs.ext2 /out/
COPY --from=arm-benchmark /out/ /out/
RUN cd /out && sha256sum rootfs.ext2 benchmark.ext2 workload.elf.txt >> SHA256SUMS

FROM scratch AS arm-artifacts
COPY --from=arm-images /out/ /

FROM sources AS kernel
WORKDIR /linux
RUN tar xf /linux.tar.xz --strip-components=1
ENV ARCH=riscv CROSS_COMPILE=/opt/gcc-14.2.0-nolibc/riscv32-linux/bin/riscv32-linux- \
    KBUILD_BUILD_VERSION=1 KBUILD_BUILD_USER=misa KBUILD_BUILD_HOST=builder \
    KBUILD_BUILD_TIMESTAMP="2025-07-01 00:00:00 UTC" SOURCE_DATE_EPOCH=1751328000
COPY misa.config init inittab initramfs.list /
RUN sed -i 's/\r$//' /misa.config /init /inittab /initramfs.list && make KCONFIG_ALLCONFIG=/misa.config allnoconfig && \
    for option in $(grep '=y$' /misa.config); do grep -qx "$option" .config || { echo "Missing $option"; exit 1; }; done && \
    for name in $(sed -n 's/=n$//p' /misa.config); do if grep -qx "$name=y" .config; then echo "Unexpected $name"; exit 1; fi; done && \
    grep -Fxq 'CONFIG_INITRAMFS_SOURCE="/initramfs.list"' .config
COPY --from=busybox /guest/ /out/
RUN cp /out/busybox /busybox && make -j"$(nproc)" Image && \
    cp arch/riscv/boot/Image System.map /out/ && cp .config /out/kernel.config && \
    cd /out && sha256sum Image System.map kernel.config buildroot.config busybox.config busybox busybox.elf.txt > SHA256SUMS

FROM busybox AS disk
RUN apt-get install -y --no-install-recommends genext2fs e2fsprogs
COPY workload.c memory.h initramfs.list init inittab rootfs.sh /
RUN set -eu; sed -i 's/\r$//' /init /initramfs.list /inittab /rootfs.sh; \
    cross=output/host/bin/riscv32-buildroot-linux-musl-; \
    "$cross"gcc -O2 -static -s -Wall -Werror /workload.c -o /workload; \
    mkdir /out; "$cross"readelf -hlA /workload > /out/workload.elf.txt; \
    grep -F "$(grep Tag_RISCV_arch /guest/busybox.elf.txt)" /out/workload.elf.txt; \
    grep -Eq 'Flags: +0x0$' /out/workload.elf.txt; \
    cp /guest/busybox /busybox; sh /rootfs.sh

FROM kernel AS artifacts
COPY --from=disk /out/ /out/
RUN cd /out && sha256sum rootfs.ext2 workload.elf.txt >> SHA256SUMS

FROM scratch
COPY --from=artifacts /out/ /
