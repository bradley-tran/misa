FROM debian:trixie-20261218-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS tools
RUN rm /etc/apt/sources.list.d/debian.sources && \
    echo "deb [check-valid-until=no] http://snapshot.debian.org/archive/debian/20261219T000000Z/ trixie main" > /etc/apt/sources.list && \
    apt-get update && apt-get install -y --no-install-recommends \
    qemu-system-riscv=1:10.0.13+ds-0+deb13u1 opensbi=1.6-1
RUN apt-get install -y --no-install-recommends makefs=20190105-3 fdisk python3-minimal

FROM tools AS reference
COPY reference.py /
CMD ["python3", "-u", "/reference.py"]

FROM tools AS cross
RUN apt-get install -y --no-install-recommends gcc-riscv64-unknown-elf=14.2.0+19 binutils-riscv64-unknown-elf=2.44-3+7+b1

FROM cross AS disk
COPY --from=archives rescue.tgz /
COPY --from=workload memory.h /
COPY image.sh workload.c start.S /
RUN sed -i 's/\r$//' /image.sh && sh /image.sh

FROM scratch
COPY --from=disk /out/ /
