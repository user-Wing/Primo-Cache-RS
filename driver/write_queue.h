// FIFO of private 4 KiB copies. Only the volume's writer advances the cursors.
// An unsuccessful or short lower write never consumes a record.
typedef struct {
    LONG64 Offset;
    ULONGLONG Since;
    ULONG Check;
} WRITE_RECORD;

typedef struct {
    WRITE_RECORD *Records;
    ULONG Capacity, Ram, Head, Count, Mode, Flags;
    ULONGLONG Delay, LastDrain, LastWrite;
} WRITE_FIFO;

static ULONG WriteRun(const WRITE_FIFO *q, ULONG limit)
{
    if (!limit || !q->Count) return 0;
    ULONG start = q->Head, n = 1;
    ULONG end = start < q->Ram ? q->Ram : q->Capacity;
    while (n < limit && n < q->Count && n < MAX_READ / BLOCK && start + n < end &&
        q->Records[start+n].Offset == q->Records[start].Offset + n * BLOCK) ++n;
    return n;
}

static BOOLEAN ConsumeWrites(WRITE_FIFO *q, ULONG n, BOOLEAN ok, ULONG_PTR bytes, ULONGLONG now)
{
    if (!ok || bytes != n * BLOCK) return FALSE;
    q->Count -= n;
    q->Head = q->Count ? (q->Head + n) % q->Capacity : 0;
    q->LastDrain = now;
    return TRUE;
}

static ULONG DueWrites(const WRITE_FIFO *q, ULONGLONG now)
{
    if (!q->Count) return 0;
    ULONGLONG n = q->Count, capacity = q->Capacity;
    ULONGLONG first = q->Records[q->Head].Since;
    ULONGLONG age = now - first;
    BOOLEAN idle = now - q->LastWrite >= 250;
    if (age >= q->Delay || (q->Mode == 2 && idle)) return q->Count;
    if (q->Mode == 4) {
        ULONGLONG elapsed = now - max(first, q->LastDrain);
        return (ULONG)(n * elapsed / (q->Delay - age + elapsed));
    }
    if (!idle && !(q->Flags & 1)) return 0;
    if (q->Mode == 1 && n * 10 >= capacity * 9) return (ULONG)((capacity + 9) / 10);
    if (q->Mode == 3 && n * 10 >= capacity * 4) return (ULONG)(n - capacity / 5);
    return 0;
}

static BOOLEAN FitsWrite(LONG64 offset, ULONG length, LONG64 volume, ULONG capacity)
{
    return offset >= 0 && !(offset % BLOCK) && length && !(length % BLOCK) &&
        length <= MAX_READ && length / BLOCK <= capacity && volume >= length && offset <= volume - length;
}
