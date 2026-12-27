// Original single-chain 4 KiB implementation and index walk, kept for the A/B run.
static __declspec(noinline) BOOLEAN Serial(DEVICE *d, LONG64 key, LONG64 epoch, ULONG count)
{
    LONG64 capacity = d->Stats.Bytes / BLOCK;
    for (ULONG i = 0; i < count; ++i) {
        SLOT *s = &d->Slots[(key + i) % capacity];
        if (s->Epoch < d->State.Floor || s->Key != key + i) return FALSE;
    }
    if (!Transfer(d, key, count, FALSE, d->Lane[0].Buffer)) return FALSE;
    for (ULONG i = 0; i < count; ++i)
        if (d->Slots[(key + i) % capacity].Check != Check(d->Lane[0].Buffer + i * BLOCK))
            return FALSE;
    return Current(&d->State, epoch);
}
