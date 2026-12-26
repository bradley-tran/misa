FROM debian:bookworm-20250630-slim@sha256:6ac2c08566499cc2415926653cf2ed7c3aedac445675a013cc09469c9e118fdd AS builder
RUN rm /etc/apt/sources.list.d/debian.sources && \
    echo "deb [check-valid-until=no] http://snapshot.debian.org/archive/debian/20250701T000000Z/ bookworm main" > /etc/apt/sources.list && \
    apt-get update && apt-get install -y --no-install-recommends \
    bc bison build-essential flex libelf-dev libssl-dev xz-utils

ADD --checksum=sha256:0e22e6982e42f40039ea32c2de45a49fb58800db2dc83f7838591f2c7fc8bea9 https://cdn.kernel.org/pub/tools/crosstool/files/bin/x86_64/14.2.0/x86_64-gcc-14.2.0-nolibc-riscv32-linux.tar.xz /toolchain.tar.xz
RUN tar xf /toolchain.tar.xz -C /opt
ADD --checksum=sha256:392e4f76ff9c70efabf4dc6d35ed340934b8b8c58e1c02fe8e19c53d842d37d5 https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-6.12.123.tar.xz /linux.tar.xz
WORKDIR /linux
RUN tar xf /linux.tar.xz --strip-components=1
ENV ARCH=riscv CROSS_COMPILE=/opt/gcc-14.2.0-nolibc/riscv32-linux/bin/riscv32-linux- \
    KBUILD_BUILD_VERSION=1 KBUILD_BUILD_USER=misa KBUILD_BUILD_HOST=builder \
    KBUILD_BUILD_TIMESTAMP="2025-07-01 00:00:00 UTC" SOURCE_DATE_EPOCH=1751328000
COPY misa.config /misa.config
RUN sed -i 's/\r$//' /misa.config && make KCONFIG_ALLCONFIG=/misa.config allnoconfig && \
    for option in $(grep '=y$' /misa.config); do grep -qx "$option" .config || { echo "Missing $option"; exit 1; }; done && \
    for name in $(sed -n 's/=n$//p' /misa.config); do if grep -qx "$name=y" .config; then echo "Unexpected $name"; exit 1; fi; done && \
    make -j"$(nproc)" Image && mkdir /out && \
    cp arch/riscv/boot/Image System.map /out/ && cp .config /out/kernel.config && \
    cd /out && sha256sum Image System.map kernel.config > SHA256SUMS

FROM scratch
COPY --from=builder /out/ /
