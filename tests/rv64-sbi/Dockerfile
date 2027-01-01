FROM debian:trixie-20261218-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
RUN rm /etc/apt/sources.list.d/debian.sources && \
    echo "deb [check-valid-until=no] http://snapshot.debian.org/archive/debian/20261219T000000Z/ trixie main" > /etc/apt/sources.list && \
    apt-get update && apt-get install -y --no-install-recommends \
    qemu-system-riscv=1:10.0.13+ds-0+deb13u1 opensbi=1.6-1
COPY fixtures/rv64-sbi.elf /guest.elf
CMD ["sh", "-ec", "qemu-system-riscv64 --version && sha256sum /guest.elf && exec timeout -k 2 30 qemu-system-riscv64 -machine virt -smp 1 -m 128M -display none -monitor none -serial stdio -nic none -bios /usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin -kernel /guest.elf"]
