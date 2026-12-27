// Fixed-size, exclusive file pair for the journal lab. Log pages 0 and 1
// are independently flushed commit records. Slots are reused only after
// both heads advertise a durable source and zero pending pages.
#define WAL_CAP 16u
#define WAL_MAGIC 0x314c41574f4d5250ull
enum { WAL_CREATE, WAL_APPEND, WAL_FLUSH, WAL_THROUGH, WAL_READ };
typedef struct { ULONGLONG Source[4], Log[4]; } WAL_PAIR;
typedef struct {
    ULONGLONG Magic, Generation, Count;
    WAL_PAIR Pair;
    struct { ULONGLONG Block, Sum; } Entries[WAL_CAP];
    ULONGLONG Sum;
} WAL_HEAD;
typedef union { WAL_HEAD Head; UCHAR Bytes[BLOCK]; } WAL_HEADER;
typedef struct { WAL_HEADER Headers[2]; UCHAR Slots[WAL_CAP][BLOCK]; } WAL_PAGES;
C_ASSERT(sizeof(WAL_HEADER) == BLOCK);

// Stable on machines with and without SSE4.2. For detecting torn data only.
static ULONGLONG WalSum(const UCHAR *bytes, ULONG length)
{
    ULONGLONG hash = 14695981039346656037ull;
    for (ULONG i = 0; i < length; ++i) hash = (hash ^ bytes[i]) * 1099511628211ull;
    return hash;
}

static BOOLEAN WalValid(const WAL_HEAD *h)
{
    return h->Magic == WAL_MAGIC && h->Generation && h->Count <= WAL_CAP &&
        h->Sum == WalSum((const UCHAR *)h, FIELD_OFFSET(WAL_HEAD, Sum));
}

static BOOLEAN WalCommit(PVOID io, WAL_HEADER *page)
{
    WAL_HEAD *h = &page->Head;
    if (!++h->Generation) return FALSE;
    h->Sum = WalSum(page->Bytes, FIELD_OFFSET(WAL_HEAD, Sum));
    for (ULONG i = 0; i < 2; ++i)
        if (!WalPage(io, TRUE, TRUE, i, page->Bytes) || !WalSync(io, TRUE)) return FALSE;
    return TRUE;
}

static BOOLEAN WalRun(PVOID io, const WAL_PAIR *pair, WAL_PAGES *w, ULONG op, ULONG block, UCHAR *buf)
{
    if (op > WAL_READ || block >= WAL_CAP) return FALSE;
    for (ULONG i = 0; i < 2; ++i)
        if (!WalPage(io, TRUE, FALSE, i, w->Headers[i].Bytes)) return FALSE;
    if (op == WAL_CREATE) {
        for (ULONG i = 0; i < 2; ++i)
            for (ULONG j = 0; j < BLOCK; ++j)
                if (w->Headers[i].Bytes[j]) return FALSE;
        w->Headers[0].Head.Magic = WAL_MAGIC;
        w->Headers[0].Head.Pair = *pair;
        return WalCommit(io, &w->Headers[0]);
    }

    WAL_HEAD *a = &w->Headers[0].Head, *b = &w->Headers[1].Head;
    BOOLEAN va = WalValid(a), vb = WalValid(b);
    if (!va && !vb) return FALSE;
    if (va && vb && a->Generation == b->Generation &&
        RtlCompareMemory(a, b, sizeof(*a)) != sizeof(*a)) return FALSE;
    ULONG best = !va || (vb && b->Generation > a->Generation);
    WAL_HEADER *page = &w->Headers[best];
    WAL_HEAD *h = &page->Head;
    if (RtlCompareMemory(&h->Pair, pair, sizeof(*pair)) != sizeof(*pair)) return FALSE;
    // Validate the entire committed prefix before touching the source.
    for (ULONG i = 0; i < h->Count; ++i) {
        if (h->Entries[i].Block >= WAL_CAP || !WalPage(io, TRUE, FALSE, 2+i, w->Slots[i]) ||
            WalSum(w->Slots[i], BLOCK) != h->Entries[i].Sum) return FALSE;
    }
    if (op == WAL_READ) {
        for (ULONG i = (ULONG)h->Count; i; --i) {
            if (h->Entries[i-1].Block == block) {
                RtlCopyMemory(buf, w->Slots[i-1], BLOCK);
                return TRUE;
            }
        }
        if (!WalPage(io, FALSE, FALSE, block, w->Slots[0])) return FALSE;
        RtlCopyMemory(buf, w->Slots[0], BLOCK);
        return TRUE;
    }

    // Repair the other head first. Never overwrite the sole good head.
    if (!va || !vb || a->Generation != b->Generation) {
        if (!WalPage(io, TRUE, TRUE, best ^ 1u, page->Bytes) || !WalSync(io, TRUE)) return FALSE;
    }
    if (op == WAL_APPEND || op == WAL_THROUGH) {
        ULONG n = (ULONG)h->Count;
        if (n == WAL_CAP) return FALSE;
        RtlCopyMemory(w->Slots[n], buf, BLOCK);
        if (!WalPage(io, TRUE, TRUE, 2+n, w->Slots[n]) || !WalSync(io, TRUE)) return FALSE;
        h->Entries[n].Block = block;
        h->Entries[n].Sum = WalSum(w->Slots[n], BLOCK);
        h->Count++;
        if (!WalCommit(io, page)) return FALSE;
        if (op == WAL_APPEND) return TRUE;
    }

    for (ULONG i = 0; i < h->Count; ++i)
        if (!WalPage(io, FALSE, TRUE, (ULONG)h->Entries[i].Block, w->Slots[i])) return FALSE;
    if (!WalSync(io, FALSE)) return FALSE;
    if (!h->Count) return TRUE;
    h->Count = 0;
    return WalCommit(io, page);
}
