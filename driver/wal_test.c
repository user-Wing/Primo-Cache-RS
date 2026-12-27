// Fault injection at the same I/O boundaries used by the lab-only WDM path.
#include <windows.h>
#include <stdio.h>
#include <assert.h>
#include <string.h>
#define BLOCK 4096u
#define RtlCompareMemory(a,b,n) (memcmp(a,b,n) == 0 ? (n) : 0u)
typedef struct { BYTE source[16][BLOCK], log[18][BLOCK]; } MEDIA;
static MEDIA media, saved;
static int fail, calls;
static BOOLEAN WalPage(PVOID unused, BOOLEAN log, BOOLEAN write, ULONG index, UCHAR *data)
{
    (void)unused;
    assert(index < (log ? 18u : 16u));
    BYTE *disk = log ? media.log[index] : media.source[index];
    if (++calls == fail) {
        if (write) memcpy(disk, data, 147);
        return FALSE;
    }
    if (write) memcpy(disk, data, BLOCK);
    else memcpy(data, disk, BLOCK);
    return TRUE;
}
static BOOLEAN WalSync(PVOID unused, BOOLEAN log)
{
    (void)unused;
    (void)log;
    return ++calls != fail;
}
#include "wal.h"
static WAL_PAGES work;
static WAL_PAIR ids = {{1,2,3,4},{5,6,7,8}};
static BYTE buf[BLOCK];
static BOOLEAN Run(ULONG op, ULONG block, int value, int cut)
{
    calls = 0;
    fail = cut;
    memset(&work, 0, sizeof(work));
    memset(buf, value, BLOCK);
    return WalRun(NULL, &ids, &work, op, block, buf);
}
int main(void)
{
    assert(!Run(WAL_FLUSH,0,0,0));
    assert(Run(WAL_CREATE,0,0,0));
    assert(!Run(WAL_CREATE,0,0,0));
    assert(!Run(WAL_APPEND,16,1,0));
    assert(Run(WAL_APPEND,2,4,0));
    assert(Run(WAL_APPEND,3,7,0));
    assert(Run(WAL_APPEND,2,9,0));
    assert(media.source[2][0] == 0);
    assert(Run(WAL_READ,2,0,0) && buf[0] == 9);
    saved = media;
    for (ULONG op = WAL_APPEND; op <= WAL_THROUGH; ++op) {
        media = saved;
        assert(Run(op,5,12,0));
        int n = calls;
        if (op != WAL_APPEND) assert(media.source[2][0] == 9 && media.source[3][0] == 7);
        if (op == WAL_THROUGH) assert(media.source[5][0] == 12);
        for (int cut = 1; cut <= n; ++cut) {
            media = saved;
            assert(!Run(op,5,12,cut));
            assert(Run(WAL_FLUSH,0,0,0));
            assert(Run(WAL_FLUSH,0,0,0));
            for (int j = 0; j < 4096; ++j) {
                assert(media.source[2][j] == 9 && media.source[3][j] == 7);
                assert(media.source[5][j] == media.source[5][0]);
            }
            assert(media.source[5][0] == 0 || media.source[5][0] == 12);
        }
        printf("WAL operation %lu: %d interruption points, repeated recovery OK\n",op,n);
    }
    media = saved;
    ids.Source[2]++;
    assert(!Run(WAL_FLUSH,0,0,0));
    ids.Source[2]--;
    media.log[0][7] ^= 1;
    assert(Run(WAL_READ,3,0,0) && buf[0] == 7);
    media.log[4][27] ^= 1;
    assert(!Run(WAL_FLUSH,0,0,0) && !memcmp(saved.source,media.source,sizeof(media.source)));
    media = saved;
    for (int j = 3; j < 16; ++j) assert(Run(WAL_APPEND,1,j,0));
    assert(!Run(WAL_APPEND,1,99,0));
    assert(Run(WAL_FLUSH,0,0,0) && media.source[1][0] == 15);
    puts("WAL identity, corruption, ordered overwrite, capacity and flush passed");
}
