// Shared by the WDM path and the deterministic interleaving test.
// Epoch fences in-flight reads. Floor invalidates all previously published slots.
typedef struct {
    volatile LONG Started, Writes, Special;
    volatile LONG64 Epoch, Floor;
} COHERENCE;

static void InvalidateAll(COHERENCE *state)
{
    LONG64 next = InterlockedIncrement64(&state->Epoch);
    LONG64 seen = state->Floor;
    while (seen < next) {
        LONG64 prev = InterlockedCompareExchange64(&state->Floor, next, seen);
        if (prev == seen) break;
        seen = prev;
    }
}

static void Online(COHERENCE *state, LONG online)
{
    if (!online) InterlockedExchange(&state->Started, 0);
    InvalidateAll(state);
    if (online) InterlockedExchange(&state->Started, 1);
}

static void BeginChange(COHERENCE *state)
{
    InterlockedIncrement(&state->Writes);
    InvalidateAll(state);
}

static void EndChange(COHERENCE *state)
{
    InterlockedIncrement64(&state->Epoch);
    InterlockedDecrement(&state->Writes);
}

static BOOLEAN Current(COHERENCE *state, LONG64 epoch)
{
    return state->Started && !state->Special && !state->Writes && state->Epoch == epoch;
}
