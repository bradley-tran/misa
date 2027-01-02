/* Both guest probes supply marker() and report_checksum(). */
static uint32_t next(uint32_t x)
{
    return x * 1664525u + 1013904223u;
}

#ifndef MISA_FILE_ONLY
#define PAGES 2048
static volatile uint32_t pages[PAGES][1024];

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
    report_checksum(x);
}
#endif
