static ULONG Check(const UCHAR *p)
{
    // CRC32C uses integer registers only. Checks are local to this driver load.
    if (HasCrc32) {
        ULONGLONG crc = 0xffffffffu;
        const ULONGLONG *words = (const ULONGLONG *)p;
        for (ULONG i = 0; i < BLOCK / sizeof(*words); ++i)
            crc = _mm_crc32_u64(crc, words[i]);
        return (ULONG)crc ^ 0xffffffffu;
    }
    ULONG value = 2166136261u;
    for (ULONG i = 0; i < BLOCK; ++i) value = (value ^ p[i]) * 16777619u;
    return value;
}

// The result is still one full checksum per block. Interleave independent
// integer CRC32C chains so the CPU need not wait for the previous word.
static ULONG CheckBatch(const UCHAR *data, ULONG left, ULONG sums[4])
{
    if (left < 4 || !HasCrc32) {
        sums[0] = Check(data);
        return 1;
    }
    const ULONGLONG *p = (const ULONGLONG *)data;
    const ULONG stride = BLOCK / sizeof(*p);
    ULONGLONG a = 0xffffffffu, b = a, c = a, d = a;
    for (ULONG i = 0; i < stride; ++i) {
        a = _mm_crc32_u64(a, p[i]);
        b = _mm_crc32_u64(b, p[i + stride]);
        c = _mm_crc32_u64(c, p[i + 2 * stride]);
        d = _mm_crc32_u64(d, p[i + 3 * stride]);
    }
    sums[0] = (ULONG)a ^ 0xffffffffu;
    sums[1] = (ULONG)b ^ 0xffffffffu;
    sums[2] = (ULONG)c ^ 0xffffffffu;
    sums[3] = (ULONG)d ^ 0xffffffffu;
    return 4;
}

static BOOLEAN ReadFileRange(DEVICE *d, LONG64 key, LONG64 epoch, ULONG count)
{
    LONG64 capacity = d->Stats.Bytes / BLOCK;
    LONG64 first = key % capacity, slot = first;
    for (ULONG i = 0; i < count; ++i) {
        SLOT *s = &d->Slots[slot];
        if (s->Epoch < d->State.Floor || s->Key != key + i) return FALSE;
        if (++slot == capacity) slot = 0;
    }
    if (!Transfer(d, key, count, FALSE, d->Lane[0].Buffer)) return FALSE;
    slot = first;
    for (ULONG i = 0; i < count;) {
        ULONG sums[4];
        ULONG n = CheckBatch(d->Lane[0].Buffer + i * BLOCK, count - i, sums);
        for (ULONG j = 0; j < n; ++j) {
            if (d->Slots[slot].Check != sums[j]) return FALSE;
            if (++slot == capacity) slot = 0;
        }
        i += n;
    }
    return Current(&d->State, epoch);
}

static void FillFileRange(DEVICE *d, LONG64 key, LONG64 epoch, ULONG count)
{
    LONG64 capacity = d->Stats.Bytes / BLOCK;
    LONG64 first = key % capacity, slot = first;
    BOOLEAN verify = d->Prior != NULL;
    for (ULONG i = 0; i < count; ++i) {
        SLOT *s = &d->Slots[slot];
        if (s->Filled) verify = FALSE;
        s->Epoch = 0;
        if (++slot == capacity) slot = 0;
    }
    PUCHAR source = d->Lane[0].Buffer;
    if (verify && !Transfer(d, key, count, FALSE, d->Prior)) return;
    if (!Current(&d->State, epoch)) return;
    if (verify && Reusable(&d->State, epoch, source, d->Prior, count * BLOCK)) {
        InterlockedExchangeAdd64(&d->Stats.ReusedBytes, count * BLOCK);
    } else {
        if (!Transfer(d, key, count, TRUE, source)) return;
        InterlockedExchangeAdd64(&d->Stats.L2FillBytes, count * BLOCK);
    }
    slot = first;
    for (ULONG i = 0; i < count;) {
        ULONG sums[4];
        ULONG n = CheckBatch(source + i * BLOCK, count - i, sums);
        for (ULONG j = 0; j < n; ++j) {
            SLOT *s = &d->Slots[slot];
            s->Filled = TRUE;
            InterlockedExchange64(&s->Epoch, -1);
            s->Key = key + i + j;
            s->Check = sums[j];
            InterlockedCompareExchange64(&s->Epoch, Current(&d->State, epoch) ? epoch : 0, -1);
            if (++slot == capacity) slot = 0;
        }
        i += n;
    }
}
