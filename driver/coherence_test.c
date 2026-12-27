#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <assert.h>
#include <stdio.h>
#define RtlCompareMemory(a,b,n) (memcmp((a),(b),(n)) == 0 ? (n) : 0u)
#include "coherence.h"
#include "tiers.h"
#include "topology.h"
#include "write_queue.h"

static void TestWriteQueue(void)
{
    WRITE_RECORD records[10] = {0};
    WRITE_FIFO q = {records, 10, 6, 4, 9, 0, 0, 1000, 0, 100};
    for (ULONG i = 0; i < 9; ++i) {
        records[(i+4)%10].Offset = i * BLOCK;
        records[(i+4)%10].Since = 100;
    }
    assert(FitsWrite(0, BLOCK, BLOCK, 1));
    assert(!FitsWrite(0, BLOCK, BLOCK-1, 1));
    assert(!FitsWrite(1, BLOCK, 2*BLOCK, 1));
    assert(!FitsWrite(-4096, BLOCK, BLOCK, 1));
    assert(!FitsWrite(0, 2*BLOCK, 2*BLOCK, 1));
    assert(!FitsWrite(0, BLOCK-1, BLOCK, 1));
    assert(!FitsWrite(0x7ffffffffffff000ll, BLOCK, 0x7fffffffffffffffll, 1));
    assert(!DueWrites(&q, 1099) && DueWrites(&q, 1100) == 9);
    q.Mode = 1;
    assert(!DueWrites(&q, 349) && DueWrites(&q, 350) == 1);
    q.Flags = 1;
    assert(DueWrites(&q, 101) == 1);
    q.Mode = 2;
    assert(!DueWrites(&q, 349) && DueWrites(&q, 350) == 9);
    q.Mode = 3;
    assert(DueWrites(&q, 110) == 7);
    q.Mode = 4;
    assert(DueWrites(&q, 600) == 4);
    assert(WriteRun(&q, 9) == 2);
    assert(!ConsumeWrites(&q, 2, FALSE, 8192, 700));
    assert(!ConsumeWrites(&q, 2, TRUE, 4096, 700));
    assert(q.Head == 4 && q.Count == 9);
    assert(ConsumeWrites(&q, 2, TRUE, 8192, 700));
    assert(WriteRun(&q, 7) == 4);
    assert(ConsumeWrites(&q, 4, TRUE, 16384, 700));
    records[2].Offset = records[0].Offset;
    assert(WriteRun(&q, 3) == 2);
    assert(ConsumeWrites(&q, 2, TRUE, 8192, 701));
    assert(WriteRun(&q, 1) == 1 && records[q.Head].Offset == 6 * BLOCK);
    assert(ConsumeWrites(&q, 1, TRUE, 4096, 702));
    assert(!q.Head && !q.Count && !DueWrites(&q, 2000));
    puts("Deferred write bounds, five schedules, short I/O, overwrite order and tier wrap passed");
}

static void TestTopology(void)
{
    CACHE_ROUTE *head = NULL;
    CACHE_ROUTE a = {0}, b = {0}, c = {0};
    assert(!LinkRoute(&head, &a, NO_CACHE_DISK, 2));
    assert(!LinkRoute(&head, &a, 1, 1));
    assert(LinkRoute(&head, &a, 1, 2));
    assert(!LinkRoute(&head, &b, 1, 3));
    assert(!LinkRoute(&head, &b, 2, 1));
    assert(!LinkRoute(&head, &b, 2, 3));
    assert(!LinkRoute(&head, &b, 3, 1));
    assert(!LinkRoute(&head, &b, 2, NO_CACHE_DISK));
    assert(LinkRoute(&head, &b, 3, 2));
    UnlinkRoute(&head, &a);
    UnlinkRoute(&head, &a);
    assert(!LinkRoute(&head, &a, 2, 4));
    assert(LinkRoute(&head, &a, 1, NO_CACHE_DISK));
    assert(!LinkRoute(&head, &c, 4, 1));
    UnlinkRoute(&head, &b);
    assert(LinkRoute(&head, &b, 2, 4));
    UnlinkRoute(&head, &b);
    UnlinkRoute(&head, &a);
    assert(!head);
    puts("Shared L2, conflicting sources, cyclic dependencies and route release passed");
}

static void TestWrites(void)
{
    COHERENCE state = {0};
    static MEMORY_SLOT ram[4];
    SLOT file[4] = {0};
    UCHAR in[BLOCK] = {7}, out[BLOCK];
    Online(&state, 1);
    LONG64 old = state.Epoch;
    memcpy(out, in, BLOCK);
    assert(Reusable(&state, old, in, out, BLOCK));
    out[BLOCK - 1] ^= 1;
    assert(!Reusable(&state, old, in, out, BLOCK));
    assert(in[BLOCK - 1] == 0);
    for (int i = 0; i < 4; ++i) {
        FillL1(&ram[i], &state, old, i, in);
        file[i].Epoch = old;
        file[i].Key = i;
    }
    // A partial FUA write straddles the first two blocks. Failed writes fence too.
    BeginWrite(&state, ram, 4, file, 4, BLOCK - 1, 2);
    assert(!Reusable(&state, old, in, in, BLOCK));
    assert(!Current(&state, old));
    EndChange(&state);
    assert(!file[0].Epoch && !file[1].Epoch && file[2].Epoch && file[3].Epoch);
    assert(!ReadRange(ram, 4, &state, state.Epoch, 0, 1, out));
    assert(!ReadRange(ram, 4, &state, state.Epoch, 1, 1, out));
    assert(ReadRange(ram, 4, &state, state.Epoch, 2, 1, out) && out[0] == 7);
    FillL1(&ram[0], &state, old, 0, in);
    assert(!ram[0].Epoch);
    // A concurrent fill must not publish after its slot was invalidated.
    InterlockedExchange64(&ram[1].Epoch, -1);
    BeginWrite(&state, ram, 4, NULL, 0, BLOCK, BLOCK);
    BeginWrite(&state, ram, 4, file, 4, 6 * BLOCK, BLOCK);
    EndChange(&state);
    assert(!Current(&state, state.Epoch));
    EndChange(&state);
    assert(InterlockedCompareExchange64(&ram[1].Epoch, old, -1) == 0);
    assert(ReadRange(ram, 4, &state, state.Epoch, 2, 1, out));
    BeginChange(&state); // TRIM with unspecified extents.
    EndChange(&state);
    assert(!ReadRange(ram, 4, &state, state.Epoch, 2, 1, out));
    FillL1(&ram[2], &state, state.Epoch, 2, in);
    BeginWrite(&state, ram, 4, NULL, 0, -1, BLOCK);
    EndChange(&state);
    assert(!ReadRange(ram, 4, &state, state.Epoch, 2, 1, out));
    FillL1(&ram[0], &state, state.Epoch, 0, in);
    FillL1(&ram[1], &state, state.Epoch, 17, in);
    BeginBlockWrite(&state, ram, 4, NULL, 0, 15 * BLOCK, 512, 65536);
    EndChange(&state);
    assert(!ReadRange(ram, 4, &state, state.Epoch, 0, 1, out));
    assert(ReadRange(ram, 4, &state, state.Epoch, 17, 1, out));
    volatile LONG64 reserved = 0;
    LONG64 charge = CacheCharge(32ull << 20, 0);
    assert(Reserve(&reserved, charge, 2 * charge));
    assert(Reserve(&reserved, charge, 2 * charge));
    assert(!Reserve(&reserved, 1, 2 * charge));
    assert(reserved == 2 * charge);
    puts("Range invalidation, competing writes, stale fills, TRIM fallback and shared budget passed");
}

static void TestTiers(void)
{
    const ULONGLONG mib = 1024 * 1024;
    const ULONGLONG ram = 4096 * mib;
    assert(FitsMemory(64 * mib, 0, ram));
    assert(FitsMemory(0, 4096 * mib, ram));
    assert(FitsMemory(64 * mib, 4096 * mib, ram));
    assert(!FitsMemory(0, 0, ram));
    assert(!FitsMemory(1, BLOCK, ram));
    assert(!FitsMemory(BLOCK, 4097, ram));
    assert(!FitsMemory(256 * mib, 0, ram));
    assert(!FitsMemory(0, 65536 * mib, ram));
    assert(!FitsMemory(0, ~0ull - BLOCK + 1, ram));

    COHERENCE state = {0};
    MEMORY_SLOT slot = {0};
    UCHAR source[BLOCK] = {1}, out[BLOCK] = {0};
    Online(&state, 1);
    LONG64 pending = state.Epoch;
    assert(!ReadRange(NULL, 0, &state, pending, 3, 1, out));
    assert(!ReadRange(&slot, 1, &state, pending, 3, 1, out));
    FillL1(&slot, &state, pending, 3, source);
    source[0] = 2;
    assert(ReadRange(&slot, 1, &state, pending, 3, 1, out) && out[0] == 1);
    FillL1(&slot, &state, pending, 5, source);
    assert(!ReadRange(&slot, 1, &state, pending, 3, 1, out));
    assert(ReadRange(&slot, 1, &state, pending, 5, 1, out) && out[0] == 2);
    BeginChange(&state);
    assert(!ReadRange(&slot, 1, &state, pending, 5, 1, out));
    EndChange(&state);
    FillL1(&slot, &state, pending, 5, source);
    assert(!ReadRange(&slot, 1, &state, state.Epoch, 5, 1, out));
    FillL1(&slot, &state, state.Epoch, 5, source);
    Online(&state, 0);
    Online(&state, 1);
    assert(!ReadRange(&slot, 1, &state, state.Epoch, 5, 1, out));
    volatile LONG gate = 0;
    assert(EnterShared(&gate) && EnterShared(&gate));
    assert(InterlockedCompareExchange(&gate, -1, 0) == 2);
    InterlockedDecrement(&gate);
    InterlockedDecrement(&gate);
    assert(!InterlockedCompareExchange(&gate, -1, 0) && !EnterShared(&gate));
    enum { N = MAX_READ / BLOCK };
    static MEMORY_SLOT slots[N];
    static UCHAR range[MAX_READ];
    for (int i = 0; i < N; ++i) {
        source[0] = (UCHAR)i;
        FillL1(&slots[(i+3)%N], &state, state.Epoch, i+3, source);
    }
    assert(ReadRange(slots, N, &state, state.Epoch, 3, N, range));
    for (int i = 0; i < N; ++i) assert(range[i*BLOCK] == (UCHAR)i);
    assert(!ReadRange(slots, N, &state, state.Epoch, 3, N+1, range));
    slots[2].Epoch = 0;
    memset(range, 0x55, sizeof(range));
    assert(!ReadRange(slots, N, &state, state.Epoch, 3, N, range) && range[0] == 0x55);
    puts("Concurrent gate and wrapped 1 MiB ranges passed");
    puts("L1/L2 memory budget, private copies, collisions, stale fills and reconnect passed");
}

enum { MODEL_SLOTS = 4, MODEL_BLOCKS = 16 };
typedef struct {
    COHERENCE State;
    MEMORY_SLOT Ram[MODEL_SLOTS];
    SLOT File[MODEL_SLOTS];
    UCHAR Source[MODEL_BLOCKS * BLOCK];
    ULONG Expected[MODEL_SLOTS]; // Key plus one. Zero means invalid.
} MODEL;

static BOOLEAN Probe(MODEL *m, ULONG key, ULONG count)
{
    UCHAR data[2 * BLOCK];
    LONG64 epoch = m->State.Epoch;
    BOOLEAN expected = TRUE;
    for (ULONG k = key; k < key + count; ++k) {
        ULONG slot = k % MODEL_SLOTS;
        BOOLEAN valid = m->Expected[slot] == k + 1;
        SLOT *file = &m->File[slot];
        assert(valid == (file->Epoch >= m->State.Floor && file->Key == k));
        if (!valid) expected = FALSE;
    }
    BOOLEAN hit = ReadRange(m->Ram, MODEL_SLOTS, &m->State, epoch, key, count, data);
    assert(hit == expected);
    if (!hit) {
        for (ULONG k = key; k < key + count; ++k) {
            ULONG slot = k % MODEL_SLOTS;
            FillL1(&m->Ram[slot], &m->State, epoch, k, m->Source + k * BLOCK);
            m->File[slot].Key = k;
            m->File[slot].Epoch = epoch;
            m->Expected[slot] = k + 1;
        }
        assert(ReadRange(m->Ram, MODEL_SLOTS, &m->State, epoch, key, count, data));
    }
    assert(!memcmp(data, m->Source + key * BLOCK, count * BLOCK));
    return hit;
}

static void TestMixedRanges(void)
{
    static MODEL m;
    ULONG random = 0x9521A9u, hits = 0, writes = 0;
    UCHAR prior[BLOCK], out[BLOCK];
    Online(&m.State, 1);
    for (ULONG k = 0; k < MODEL_BLOCKS; ++k) memset(m.Source + k * BLOCK, (int)k, BLOCK);
    for (ULONG i = 0; i < 1000000; ++i) {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        ULONG key = (random >> 8) % (MODEL_BLOCKS - 1);
        ULONG op = random & 15;
        LONG64 old = m.State.Epoch;
        if (op < 6) {
            memcpy(prior, m.Source + key * BLOCK, BLOCK);
            if (op < 4) {
                // Full, partial straddling, failed and two overlapping writes.
                ULONG offset = key * BLOCK, length = BLOCK;
                if (op) {
                    offset += BLOCK - 1 - ((random >> 16) & 255);
                    length = 512;
                }
                BeginWrite(&m.State, m.Ram, MODEL_SLOTS, m.File, MODEL_SLOTS, offset, length);
                if (op == 3) {
                    BeginWrite(&m.State, m.Ram, MODEL_SLOTS, m.File, MODEL_SLOTS, offset + 1, length - 1);
                    EndChange(&m.State);
                }
                assert(!ReadRange(m.Ram, MODEL_SLOTS, &m.State, m.State.Epoch, key, 1, out));
                if (op != 2) memset(m.Source + offset, (int)(random >> 24), length);
                for (ULONG k = key; k <= (offset + length - 1) / BLOCK; ++k)
                    if (m.Expected[k % MODEL_SLOTS] == k + 1) m.Expected[k % MODEL_SLOTS] = 0;
                EndChange(&m.State);
                ++writes;
            } else {
                if (op == 4) {
                    BeginChange(&m.State); // Unknown TRIM extents.
                    memset(m.Source + key * BLOCK, 0, BLOCK);
                    EndChange(&m.State);
                } else {
                    Online(&m.State, 0);
                    assert(!ReadRange(m.Ram, MODEL_SLOTS, &m.State, m.State.Epoch, key, 1, out));
                    memset(m.Source + key * BLOCK, (int)(random >> 24), BLOCK);
                    Online(&m.State, 1);
                }
                memset(m.Expected, 0, sizeof(m.Expected));
            }
            FillL1(&m.Ram[key % MODEL_SLOTS], &m.State, old, key, prior);
        } else if (op == 6) {
            Probe(&m, key ^ MODEL_SLOTS, 1); // Force an alias before the next read.
        }
        hits += Probe(&m, key, 1 + ((random >> 4) & 1));
    }
    assert(hits && writes && !m.State.Writes);
    printf("1000000 modeled range operations passed, %lu write cases, %lu initial hits\n", writes, hits);
}

int main(void)
{
    TestTopology();
    TestWriteQueue();
    TestWrites();
    TestTiers();
    TestMixedRanges();
    COHERENCE state = {0};
    LONG64 cachedEpoch = 0;
    ULONG cached = 0, source = 0, hits = 0;
    ULONG random = 17;
    Online(&state, 1);
    for (ULONG i = 0; i < 1000000; ++i) {
        random = random * 1664525u + 1013904223u;
        LONG64 pending = state.Epoch;
        ULONG data = source;
        if (cachedEpoch == pending && Current(&state, pending)) {
            assert(cached == source);
            ++hits;
        }
        switch (random >> 29) {
        case 0: // A stale fill tries to publish after two overlapping writes.
            BeginChange(&state);
            BeginChange(&state);
            ++source;
            EndChange(&state);
            assert(!Current(&state, state.Epoch));
            EndChange(&state);
            break;
        case 1: // A reconnect may have an identical drive letter and new data.
            Online(&state, 0);
            assert(!Current(&state, state.Epoch));
            ++source;
            Online(&state, 1);
            break;
        case 2: // A fill started during a write must fail even after completion.
            BeginChange(&state);
            pending = state.Epoch;
            source = 0;
            EndChange(&state);
            break;
        case 3: // Failed transfer, trim or a non-data control request.
            BeginChange(&state);
            EndChange(&state);
            break;
        default:
            assert(Current(&state, pending));
            cached = data;
            cachedEpoch = pending;
            continue;
        }
        assert(!Current(&state, pending));
        assert(!Current(&state, cachedEpoch));
    }
    assert(hits > 0 && state.Writes == 0);
    state.Special = 1;
    assert(!Current(&state, state.Epoch));
    printf("1000000 modeled interleavings passed, %lu verified hits\n", hits);
    return 0;
}
