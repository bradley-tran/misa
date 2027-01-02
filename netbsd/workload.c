/* Static NetBSD probe. All host interaction goes through the guest kernel. */
#include <stdint.h>

extern void output(const char *bytes, unsigned length);

static void marker(const char *s)
{
    unsigned n = 0;
    while (s[n])
        n++;
    output(s, n);
    output("\n", 1);
}

static int status;
static void report_checksum(uint32_t sum)
{
    static char line[] = "MISA memory 00000000\n";
    for (unsigned i = 0; i < 8; i++)
        line[sizeof(line) - 3 - i] = "0123456789abcdef"[(sum >> (4 * i)) & 15];
    output(line, sizeof(line) - 1);
    status = sum != 0xba250d9a;
}

#include "memory.h"

int workload(void)
{
    memory();
    return status;
}
