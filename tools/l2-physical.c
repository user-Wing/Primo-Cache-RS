// Only run via l2-physical.ps1, which checks D: and F: before starting this benchmark.
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <intrin.h>
#include <stdio.h>
#include <stdlib.h>
#define RtlCompareMemory(a,b,n) (memcmp((a),(b),(n)) == 0 ? (n) : 0u)
#pragma warning(push)
#pragma warning(disable:4505)
#include "../driver/coherence.h"
#include "../driver/tiers.h"
#pragma warning(pop)

#define SIZE_BYTES (32u * MAX_READ)
#define CAPACITY (SIZE_BYTES / BLOCK)
typedef struct {
    COHERENCE State;
    struct { LONG64 Bytes, ReusedBytes, L2FillBytes; } Stats;
    struct { PUCHAR Buffer; } Lane[1];
    PUCHAR Prior;
    SLOT Slots[CAPACITY];
} DEVICE;

static DEVICE Device;
static HANDLE Source, Cache;
static BOOLEAN HasCrc32;
static UCHAR Expected[SIZE_BYTES];
static LARGE_INTEGER Frequency;

static void Require(int ok, const char *stage)
{
    if (!ok) {
        fprintf(stderr, "%s failed (last Win32 error %lu)\n", stage, GetLastError());
        exit(1); // kernel closes both delete-on-close handles
    }
}

static HANDLE Scratch(WCHAR *path, WCHAR drive)
{
    swprintf_s(path, MAX_PATH, L"%c:\\primocche-l2-%lu-%llu.tmp",
        drive, GetCurrentProcessId(), GetTickCount64());
    HANDLE file = CreateFileW(path, GENERIC_READ | GENERIC_WRITE | DELETE, 0, NULL,
        CREATE_NEW, FILE_FLAG_NO_BUFFERING | FILE_FLAG_DELETE_ON_CLOSE, NULL);
    Require(file != INVALID_HANDLE_VALUE, "Exclusive temporary file creation");
    return file;
}

static void Io(HANDLE file, BOOLEAN write, ULONG offset, ULONG bytes, PUCHAR data)
{
    LARGE_INTEGER pos;
    pos.QuadPart = offset;
    Require(SetFilePointerEx(file, pos, NULL, FILE_BEGIN), "Seek");
    DWORD done = 0;
    BOOL ok = write ? WriteFile(file, data, bytes, &done, NULL) : ReadFile(file, data, bytes, &done, NULL);
    Require(ok && done == bytes, write ? "File write" : "File read");
}

// The fixed-size file covers the complete address space of this experiment.
static BOOLEAN Transfer(DEVICE *d, LONG64 key, ULONG count, BOOLEAN write, PUCHAR data)
{
    Require(key >= 0 && (key + count) * BLOCK <= d->Stats.Bytes, "L2 range");
    Io(Cache, write, (ULONG)key * BLOCK, count * BLOCK, data);
    return TRUE;
}

#include "../driver/l2.h"
#include "l2-serial.h"

static int Compare(const void *a, const void *b)
{
    LONGLONG x = *(const LONGLONG *)a, y = *(const LONGLONG *)b;
    return (x > y) - (x < y);
}

static void Run(ULONG round, ULONG order, ULONG mode, BOOLEAN random, ULONG bytes,
    ULONG *offsets, ULONG count)
{
    static const char *names[] = {"source_F", "serial_D", "batch_D"};
    LONGLONG elapsed = 0, ticks[CAPACITY];
    PUCHAR data = Device.Lane[0].Buffer;
    for (ULONG i = 0; i < count; ++i) {
        ULONG at = offsets[i], key = at / BLOCK;
        LARGE_INTEGER begin, end;
        BOOLEAN ok = TRUE;
        QueryPerformanceCounter(&begin);
        if (!mode) Io(Source, FALSE, at, bytes, data);
        else if (mode == 1) ok = Serial(&Device, key, Device.State.Epoch, bytes / BLOCK);
        else ok = ReadFileRange(&Device, key, Device.State.Epoch, bytes / BLOCK);
        QueryPerformanceCounter(&end);
        Require(ok && !memcmp(data, Expected + at, bytes), "Full byte comparison");
        ticks[i] = end.QuadPart - begin.QuadPart;
        elapsed += ticks[i];
    }
    qsort(ticks, count, sizeof(*ticks), Compare);
    double us = 1e6 / (double)Frequency.QuadPart;
    double seconds = (double)elapsed / (double)Frequency.QuadPart;
    printf("%lu,%lu,%s,%lu,%s,%lu,%lu,%.4f,%.2f,%.2f,%.2f,%.2f\n",
        round + 1, order + 1, random ? "random" : "sequential", bytes / 1024, names[mode],
        count, mode ? count : 0, seconds * 1000.0, ticks[(count - 1) / 2] * us,
        ticks[(count * 95 - 1) / 100] * us, ticks[(count * 99 - 1) / 100] * us,
        count * bytes / 1048576.0 / seconds);
}

int main(int argc, char **argv)
{
    if (argc != 2 || strcmp(argv[1], "--scratch-D-F")) return 2;
    int cpu[4];
    __cpuid(cpu, 1);
    HasCrc32 = (cpu[2] & (1 << 20)) != 0;
    Require(HasCrc32, "SSE4.2 support");
    Require(QueryPerformanceFrequency(&Frequency), "Timer");
    PUCHAR data = VirtualAlloc(NULL, MAX_READ, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    Require(data != NULL, "Aligned allocation");
    WCHAR sourcePath[MAX_PATH], cachePath[MAX_PATH];
    Source = Scratch(sourcePath, L'F');
    Cache = Scratch(cachePath, L'D');
    Device.Stats.Bytes = SIZE_BYTES;
    Device.Lane[0].Buffer = data;
    Online(&Device.State, 1);
    ULONG seed = 17;
    for (ULONG i = 0; i < SIZE_BYTES; ++i) {
        seed = 1664525u * seed + 1013904223u;
        Expected[i] = (UCHAR)(seed >> 24);
    }
    for (ULONG at = 0; at < SIZE_BYTES; at += MAX_READ) {
        memcpy(data, Expected + at, MAX_READ);
        Io(Source, TRUE, at, MAX_READ, data);
    }
    Require(FlushFileBuffers(Source), "Source sync");
    for (ULONG at = 0; at < SIZE_BYTES; at += MAX_READ) {
        Io(Source, FALSE, at, MAX_READ, data);
        Require(!memcmp(data, Expected + at, MAX_READ), "Source initialization");
        FillFileRange(&Device, at / BLOCK, Device.State.Epoch, MAX_READ / BLOCK);
    }
    Require(Device.Stats.L2FillBytes == SIZE_BYTES && FlushFileBuffers(Cache), "Cache sync");
    for (ULONG at = 0; at < SIZE_BYTES; at += MAX_READ) {
        Require(ReadFileRange(&Device, at / BLOCK, Device.State.Epoch, MAX_READ / BLOCK)
            && !memcmp(data, Expected + at, MAX_READ), "Cache initialization");
    }
    puts("round,position,access,KiB,path,requests,hits,total_ms,p50_us,p95_us,p99_us,MiB_s");
    // Exercise all six orders so no arm has a systematic first/last bias.
    static const ULONG orders[6][3] = {{0,1,2},{2,1,0},{1,2,0},{0,2,1},{2,0,1},{1,0,2}};
    for (ULONG r = 0; r < 6; ++r) {
        for (ULONG bytes = BLOCK; bytes <= MAX_READ; bytes *= 16) {
            for (BOOLEAN random = 0; random < 2; ++random) {
                ULONG offsets[CAPACITY], n = SIZE_BYTES / bytes;
                for (ULONG i = 0; i < n; ++i) offsets[i] = i * bytes;
                if (random) {
                    for (ULONG i = n - 1; i > 0; --i) {
                        seed = 1664525u * seed + 1013904223u;
                        ULONG j = (ULONG)(((ULONGLONG)seed * (i + 1)) >> 32);
                        ULONG t = offsets[i];
                        offsets[i] = offsets[j];
                        offsets[j] = t;
                    }
                }
                ULONG count = min(n, random ? 256u : 2048u);
                for (ULONG j = 0; j < 3; ++j) Run(r, j, orders[r][j], random, bytes, offsets, count);
            }
        }
    }
    Require(CloseHandle(Source) && CloseHandle(Cache), "Scratch handle close");
    Require(GetFileAttributesW(sourcePath) == INVALID_FILE_ATTRIBUTES && GetLastError() == ERROR_FILE_NOT_FOUND,
        "Source automatic cleanup");
    Require(GetFileAttributesW(cachePath) == INVALID_FILE_ATTRIBUTES && GetLastError() == ERROR_FILE_NOT_FOUND,
        "Cache automatic cleanup");
    return 0;
}
