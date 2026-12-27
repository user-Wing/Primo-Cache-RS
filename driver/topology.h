// Disk numbers are valid for the lifetime of this attachment only.
// The caller serializes the active routes. An L1-only task has no cache disk.
#define NO_CACHE_DISK ((ULONG)~0u)
typedef struct _CACHE_ROUTE {
    struct _CACHE_ROUTE *Next;
    ULONG Source, Cache;
} CACHE_ROUTE;

static BOOLEAN LinkRoute(CACHE_ROUTE **head, CACHE_ROUTE *route, ULONG source, ULONG cache)
{
    if (source == NO_CACHE_DISK || source == cache) return FALSE;
    for (CACHE_ROUTE *p = *head; p; p = p->Next) {
        // No disk may be both a source and an L2 host. Distinct sources may
        // put separate exclusive files on the same non-target disk.
        if (p == route || p->Source == source || p->Cache == source || p->Source == cache)
            return FALSE;
    }
    route->Source = source;
    route->Cache = cache;
    route->Next = *head;
    *head = route;
    return TRUE;
}

static void UnlinkRoute(CACHE_ROUTE **head, CACHE_ROUTE *route)
{
    while (*head && *head != route) head = &(*head)->Next;
    if (*head) *head = route->Next;
    route->Next = NULL;
}
