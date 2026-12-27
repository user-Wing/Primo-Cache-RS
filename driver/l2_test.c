// User-mode L2 validation. Same index, checksum and publication code, with in-memory transfers.
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <intrin.h>
#define RtlCompareMemory(a,b,n) (memcmp((a),(b),(n)) == 0 ? (n) : 0u)
#pragma warning(push)
#pragma warning(disable:4505) // Unused L1 and memory budgeting helpers.
#include "coherence.h"
#include "tiers.h"
#pragma warning(pop)

#define CAPACITY (MAX_READ / BLOCK + 1)
typedef struct {
    COHERENCE State;
    struct { LONG64 Bytes, ReusedBytes, L2FillBytes; } Stats;
    struct { PUCHAR Buffer; } Lane[1];
    PUCHAR Prior;
    SLOT Slots[CAPACITY];
} DEVICE;

static BOOLEAN HasCrc32, Fail, Change;
static ULONG Reads;
static UCHAR File[CAPACITY * BLOCK], Buffer[MAX_READ], Source[MAX_READ], Prior[MAX_READ];

static BOOLEAN Transfer(DEVICE *d, LONG64 key, ULONG count, BOOLEAN write, PUCHAR data)
{
    if (!write) ++Reads;
    if (Fail) return FALSE;
    if (Change) {
        BeginChange(&d->State);
        EndChange(&d->State);
    }
    ULONG first = (ULONG)(key % (d->Stats.Bytes / BLOCK));
    ULONG bytes = min(CAPACITY - first, count) * BLOCK;
    if (write) {
        memcpy(File + first * BLOCK, data, bytes);
        memcpy(File, data + bytes, count * BLOCK - bytes);
    } else {
        memcpy(data, File + first * BLOCK, bytes);
        memcpy(data + bytes, File, count * BLOCK - bytes);
    }
    return TRUE;
}

#include "l2.h"

#include "../tools/l2-serial.h"

static void Verify(void)
{
    DEVICE d = {0};
    d.Stats.Bytes = sizeof(File);
    d.Lane[0].Buffer = Buffer;
    Online(&d.State, 1);
    LONG64 key = (1ll << 38) * CAPACITY + CAPACITY - 2;
    LONG64 epoch = d.State.Epoch;
    for (ULONG n = 1; n <= MAX_READ / BLOCK; ++n) {
        memcpy(Buffer, Source, n * BLOCK);
        FillFileRange(&d, key, epoch, n);
        for (ULONG i = 0; i < n; ++i) {
            SLOT *s = &d.Slots[(key + i) % CAPACITY];
            assert(s->Key == key + i && s->Epoch == epoch && s->Filled);
            assert(s->Check == Check(Source + i * BLOCK));
        }
        assert(Serial(&d, key, epoch, n));
        memset(Buffer, 0, n * BLOCK);
        assert(ReadFileRange(&d, key, epoch, n));
        assert(!memcmp(Buffer, Source, n * BLOCK));
    }
    for (ULONG i = 0; i < 9; ++i) {
        ULONG pos = (ULONG)((key + i) % CAPACITY) * BLOCK + BLOCK - 1;
        File[pos] ^= 1;
        assert(!ReadFileRange(&d, key, epoch, 9));
        File[pos] ^= 1;
    }
    Reads = 0;
    assert(!ReadFileRange(&d, key + CAPACITY, epoch, 9) && !Reads);
    BeginWrite(&d.State, NULL, 0, d.Slots, CAPACITY, (key + 2) * BLOCK + 7, 1);
    EndChange(&d.State);
    epoch = d.State.Epoch;
    assert(!ReadFileRange(&d, key, epoch, 9) && !Reads);
    assert(ReadFileRange(&d, key, epoch, 2));
    Fail = TRUE;
    assert(!ReadFileRange(&d, key, epoch, 2));
    FillFileRange(&d, key, epoch, 2);
    Fail = FALSE;
    assert(!ReadFileRange(&d, key, epoch, 2));
    memset(d.Slots, 0, sizeof(d.Slots));
    d.Prior = Prior;
    memcpy(Buffer, Source, 9 * BLOCK);
    FillFileRange(&d, key, epoch, 9);
    assert(d.Stats.ReusedBytes == 9 * BLOCK);
    Change = TRUE;
    assert(!ReadFileRange(&d, key, epoch, 9));
    epoch = d.State.Epoch;
    FillFileRange(&d, key, epoch, 9);
    Change = FALSE;
    assert(!ReadFileRange(&d, key, d.State.Epoch, 9));
    Online(&d.State, 0);
    assert(!ReadFileRange(&d, key, d.State.Epoch, 9));
    printf("%s: 1..256 blocks, wrap, corrupt data, collision, invalidation, transfer errors and reuse passed\n",
        HasCrc32 ? "CRC32C" : "FNV");
}

typedef BOOLEAN (*READER)(DEVICE *, LONG64, LONG64, ULONG);

static double TimeReads(DEVICE *d, READER read, ULONG count)
{
    LARGE_INTEGER begin, end, frequency;
    ULONG loops = (64 * 1024 * 1024 / BLOCK) / count;
    QueryPerformanceFrequency(&frequency);
    QueryPerformanceCounter(&begin);
    for (ULONG i = 0; i < loops; ++i) {
        if (!read(d, 13, d->State.Epoch, count)) abort();
    }
    QueryPerformanceCounter(&end);
    return 64.0 * (double)frequency.QuadPart / (double)(end.QuadPart - begin.QuadPart);
}

int main(void)
{
    int cpu[4];
    __cpuid(cpu, 1);
    ULONG seed = 11;
    for (ULONG i = 0; i < MAX_READ; ++i) {
        seed = seed * 1664525u + 1013904223u;
        Source[i] = (UCHAR)(seed >> 24);
    }
    Verify();
    HasCrc32 = (cpu[2] & (1 << 20)) != 0;
    if (!HasCrc32) return 0;
    Verify();
    DEVICE d = {0};
    d.Stats.Bytes = sizeof(File);
    d.Lane[0].Buffer = Buffer;
    Online(&d.State, 1);
    memcpy(Buffer, Source, MAX_READ);
    FillFileRange(&d, 13, d.State.Epoch, MAX_READ / BLOCK);
    puts("KiB,round,serial_MiB_s,current_MiB_s");
    for (ULONG n = 1; n <= MAX_READ / BLOCK; n *= 16) {
        for (ULONG r = 0; r <= 7; ++r) {
            double before, after;
            if (r % 2 == 0) {
                before = TimeReads(&d, Serial, n);
                after = TimeReads(&d, ReadFileRange, n);
            } else {
                after = TimeReads(&d, ReadFileRange, n);
                before = TimeReads(&d, Serial, n);
            }
            if (r) printf("%lu,%lu,%.2f,%.2f\n", n * BLOCK / 1024, r, before, after);
        }
    }
    return 0;
}
