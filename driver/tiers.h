// One worker owns L2. Multiple readers share L1, with nonblocking exclusive fills.
#define BLOCK 4096u
#define MAX_READ (1024u * 1024u)
#define LANES 4u
typedef struct { volatile LONG64 Epoch, Key; ULONG Check; BOOLEAN Filled; } SLOT;
typedef struct { volatile LONG64 Epoch, Key; UCHAR Data[BLOCK]; } MEMORY_SLOT;

// A previous session's bytes are only a write-saving hint. The original
// private source buffer must be retained even if the comparison fails.
static BOOLEAN Reusable(COHERENCE *state, LONG64 epoch, UCHAR *source, UCHAR *prior, ULONG bytes)
{
    return RtlCompareMemory(source, prior, bytes) == bytes && Current(state, epoch);
}

static LONG64 CacheCharge(ULONGLONG ram, ULONGLONG file)
{
    return LANES * MAX_READ + ram / BLOCK * sizeof(MEMORY_SLOT) + file / BLOCK * sizeof(SLOT);
}

static BOOLEAN Reserve(volatile LONG64 *used, LONG64 charge, LONG64 limit)
{
    LONG64 seen = *used;
    while (seen <= limit - charge) {
        LONG64 prev = InterlockedCompareExchange64(used, seen + charge, seen);
        if (prev == seen) return TRUE;
        seen = prev;
    }
    return FALSE;
}

static BOOLEAN FitsMemory(ULONGLONG ram, ULONGLONG file, ULONGLONG physical)
{
    ULONGLONG budget = physical / 16;
    if (!(ram || file) || ram % BLOCK || file % BLOCK ||
        file > 0x7fffffffffffffffull || budget < LANES * MAX_READ) return FALSE;
    budget -= LANES * MAX_READ; // private I/O pages
    if (ram / BLOCK > budget / sizeof(MEMORY_SLOT)) return FALSE;
    budget -= ram / BLOCK * sizeof(MEMORY_SLOT);
    return file / BLOCK <= budget / sizeof(SLOT);
}

// -1 is exclusive. Never spin or block an incoming read on a slow path.
static BOOLEAN EnterShared(volatile LONG *gate)
{
    LONG readers = *gate;
    return readers >= 0 && InterlockedCompareExchange(gate, readers + 1, readers) == readers;
}

// Readers see the write fence before any slot is touched. A publisher reserves
// Epoch=-1; revoking the reservation also prevents publishing a late fill.
static void BeginWrite(COHERENCE *state, MEMORY_SLOT *ram, LONG64 nram,
    SLOT *file, LONG64 nfile, LONG64 offset, ULONG bytes)
{
    if (offset < 0 || !bytes || bytes > MAX_READ || offset > 0x7fffffffffffffffll - bytes) {
        BeginChange(state);
        return;
    }
    InterlockedIncrement(&state->Writes);
    InterlockedIncrement64(&state->Epoch);
    LONG64 last = (offset + bytes - 1) / BLOCK;
    for (LONG64 key = offset / BLOCK; key <= last; ++key) {
        if (nram) {
            MEMORY_SLOT *slot = &ram[key % nram];
            if (slot->Epoch == -1 || slot->Key == key) InterlockedExchange64(&slot->Epoch, 0);
        }
        if (nfile) {
            SLOT *slot = &file[key % nfile];
            if (slot->Epoch == -1 || slot->Key == key) InterlockedExchange64(&slot->Epoch, 0);
        }
    }
}

// A logical cache block may contain several individually valid 4 KiB sectors.
// Revoke the entire block even for an unaligned or partial overwrite.
static void BeginBlockWrite(COHERENCE *state, MEMORY_SLOT *ram, LONG64 nram,
    SLOT *file, LONG64 nfile, LONG64 offset, ULONG bytes, ULONG block)
{
    if (block > BLOCK && offset >= 0 && bytes && bytes <= MAX_READ) {
        ULONG prefix = (ULONG)(offset % block);
        offset -= prefix;
        bytes = (prefix + bytes + block - 1) & ~(block - 1);
    }
    BeginWrite(state, ram, nram, file, nfile, offset, bytes);
}

static BOOLEAN ReadRange(MEMORY_SLOT *slots, LONG64 capacity, COHERENCE *state,
    LONG64 epoch, LONG64 key, ULONG count, UCHAR *buffer)
{
    if (!slots || !count || count > capacity || !Current(state, epoch)) return FALSE;
    LONG64 start = key % capacity;
    for (ULONG i = 0; i < count; ++i) {
        MEMORY_SLOT *slot = &slots[(start + i) % capacity];
        if (slot->Epoch < state->Floor || slot->Key != key + i) return FALSE;
    }
    for (ULONG i = 0; i < count; ++i)
        RtlCopyMemory(buffer + i * BLOCK, slots[(start + i) % capacity].Data, BLOCK);
    return Current(state, epoch);
}

static void FillL1(MEMORY_SLOT *slot, COHERENCE *state, LONG64 epoch,
    LONG64 key, const UCHAR *buffer)
{
    if (!slot || !Current(state, epoch)) return;
    InterlockedExchange64(&slot->Epoch, -1);
    RtlCopyMemory(slot->Data, buffer, BLOCK);
    slot->Key = key;
    InterlockedCompareExchange64(&slot->Epoch, Current(state, epoch) ? epoch : 0, -1);
}
