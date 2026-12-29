/* Static Linux userspace probe. Flush serial markers at timing boundaries. */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#define PAGES 2048
#define BYTES (1 << 20)
#ifndef MISA_FILE_ONLY
static volatile uint32_t pages[PAGES][1024];
#endif
static uint32_t data[BYTES / 4];

static void marker(const char *s)
{
    puts(s);
    fflush(stdout);
}

static uint32_t next(uint32_t x)
{
    return x * 1664525u + 1013904223u;
}

#ifndef MISA_FILE_ONLY
static void memory(void)
{
    unsigned order[PAGES];
    uint32_t x = 0x4d495341;
    for (unsigned i = 0; i < PAGES; i++) {
        pages[i][0] = i;
        order[i] = i;
    }
    for (unsigned i = PAGES - 1; i; i--) {
        x = next(x);
        unsigned j = x % (i + 1);
        unsigned tmp = order[i];
        order[i] = order[j];
        order[j] = tmp;
    }
    marker("MISA memory begin");
    for (unsigned pass = 0; pass < 256; pass++)
        for (unsigned i = 0; i < PAGES; i++) {
            volatile uint32_t *p = pages[order[i]];
            x = next(x ^ *p);
            *p = x;
        }
    marker("MISA memory end");
    for (unsigned i = 0; i < PAGES; i++)
        x = next(x ^ pages[i][0]);
    printf("MISA memory %08x\n", x);
}
#endif

int main(int argc, char **argv)
{
    int writing = argc == 2 && !strcmp(argv[1], "write");
    if (!writing && (argc != 2 || strcmp(argv[1], "read")))
        return 1;
    uint32_t x = 42;
    if (writing) {
#ifndef MISA_FILE_ONLY
        memory();
#endif
        for (unsigned i = 0; i < BYTES / 4; i++)
            data[i] = x = next(x);
    } else {
        memset(data, 0xff, sizeof data);
    }
    marker(writing ? "MISA write begin" : "MISA read begin");
    int fd = open("/misa-io", writing ? O_WRONLY | O_CREAT | O_TRUNC : O_RDONLY, 0600);
    if (fd < 0)
        return 1;
    for (unsigned off = 0; off < BYTES; off += 4096) {
        void *p = data + off / 4;
        if ((writing ? write(fd, p, 4096) : read(fd, p, 4096)) != 4096)
            return 1;
    }
    if ((writing && fsync(fd)) || close(fd))
        return 1;
    marker(writing ? "MISA write end" : "MISA read end");
    if (!writing)
        for (unsigned i = 0; i < BYTES / 4; i++) {
            x = next(x);
            if (data[i] != x)
                return 1;
        }
    marker("MISA workload ok");
    return 0;
}
