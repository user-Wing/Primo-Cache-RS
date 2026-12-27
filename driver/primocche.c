// Experimental, per-device WDM filter. The default build accepts only virtual disks.
#include <ntifs.h>
#include <ntdddisk.h>
#include <ntddstor.h>
#include <ntddvol.h>
#include <intrin.h>
#include "coherence.h"
#include "tiers.h"
#include "topology.h"

#define TAG 'cCrP'
#define CONTROL(n) CTL_CODE(FILE_DEVICE_UNKNOWN, n, METHOD_BUFFERED, FILE_READ_ACCESS | FILE_WRITE_ACCESS)
#define CONFIG CONTROL(0x901)
#define STATS CONTROL(0x902)
#define PERSIST CONTROL(0x903)
#define DATA_VOLUME CONTROL(0x904)
#define DATA_PERSIST CONTROL(0x905)
#define WRITE_STATS CONTROL(0x906)
#ifdef PRIMO_JOURNAL_LAB
#define JOURNAL CONTROL(0x907)
#endif

typedef struct {
    LONG64 Writes, Through, Completed, Short, Failed, Flushes, Flushed, FlushFailed;
} WRITE_COUNTERS;

typedef struct { ULONGLONG Handle, Bytes, L1Bytes; } CONFIG_INPUT;
typedef struct {
    LONG64 Bytes, Hits, Misses, Bypasses, L1Bytes, L1Hits, L2Faulted;
    LONG64 ReadBytes, L1ReadBytes, L2ReadBytes, BypassBytes, WriteBytes, WrittenBytes, L2FillBytes;
    LONG64 Persistent, ReusedBytes;
} COUNTERS;
C_ASSERT(sizeof(CONFIG_INPUT) == 24);
C_ASSERT(sizeof(COUNTERS) == 128);
C_ASSERT(sizeof(MEMORY_SLOT) == 4112);
C_ASSERT(sizeof(SLOT) == 24);

typedef struct {
    PIO_WORKITEM Work;
    volatile LONG Busy;
    PIRP Irp;
    PUCHAR Buffer, Data;
    LONG64 Epoch;
} READ_LANE;

typedef struct {
    PDEVICE_OBJECT Lower, Pdo;
    IO_REMOVE_LOCK Remove;
    volatile LONG Users, MemoryGate;
    COHERENCE State;
    COUNTERS Stats;
    WRITE_COUNTERS WriteStats;
    LONG64 Charge;
    CACHE_ROUTE Route;
    HANDLE File;
    PEPROCESS Owner;
    SLOT *Slots;
    MEMORY_SLOT *Memory;
    PUCHAR Prior;
    READ_LANE Lane[LANES];
} DEVICE;

static volatile LONG64 Reserved;  // One nonpaged cache budget across all volumes.
static KSPIN_LOCK RouteLock;
static CACHE_ROUTE *Routes;
static BOOLEAN HasCrc32;

DRIVER_INITIALIZE DriverEntry;
static DRIVER_ADD_DEVICE AddDevice;
static DRIVER_DISPATCH Dispatch;
static DRIVER_UNLOAD Unload;
static IO_COMPLETION_ROUTINE Forwarded;
static IO_WORKITEM_ROUTINE ReadWorker;

static NTSTATUS Finish(DEVICE *d, PIRP irp, NTSTATUS status, ULONG_PTR length)
{
    irp->IoStatus.Status = status;
    irp->IoStatus.Information = length;
    if (d) IoReleaseRemoveLock(&d->Remove, irp);
    IoCompleteRequest(irp, IO_NO_INCREMENT);
    return status;
}

static void Reset(DEVICE *d)
{
    InterlockedExchange64(&d->Stats.Bytes, 0);
    InterlockedExchange64(&d->Stats.L1Bytes, 0);
    InterlockedExchange64(&d->Stats.L2Faulted, 0);
    InterlockedExchange64(&d->Stats.Persistent, 0);
    InterlockedExchange64(&d->Stats.ReusedBytes, 0);
    InterlockedIncrement64(&d->State.Epoch);
    if (d->File) ZwClose(d->File);
    if (d->Owner) ObDereferenceObject(d->Owner);
    if (d->Slots) ExFreePoolWithTag(d->Slots, TAG);
    if (d->Memory) ExFreePoolWithTag(d->Memory, TAG);
    if (d->Prior) ExFreePoolWithTag(d->Prior, TAG);
    d->Prior = NULL;
    for (ULONG i = 0; i < LANES; ++i) {
        if (d->Lane[i].Buffer) ExFreePoolWithTag(d->Lane[i].Buffer, TAG);
        d->Lane[i].Buffer = NULL;
    }
    d->File = NULL;
    d->Owner = NULL;
    d->Slots = NULL;
    d->Memory = NULL;
    InterlockedExchangeAdd64(&Reserved, -d->Charge);
    d->Charge = 0;
    KIRQL irql;
    KeAcquireSpinLock(&RouteLock, &irql);
    UnlinkRoute(&Routes, &d->Route);
    KeReleaseSpinLock(&RouteLock, irql);
}

// Query the actual lower device. Never rely on a drive letter or caller's bus claim.
static STORAGE_BUS_TYPE Bus(PDEVICE_OBJECT device)
{
    STORAGE_PROPERTY_QUERY query = { StorageDeviceProperty, PropertyStandardQuery, {0} };
    union { STORAGE_DEVICE_DESCRIPTOR descriptor; UCHAR bytes[1024]; } response = {0};
    IO_STATUS_BLOCK iosb = {0};
    KEVENT event;
    KeInitializeEvent(&event, NotificationEvent, FALSE);
    PIRP req = IoBuildDeviceIoControlRequest(IOCTL_STORAGE_QUERY_PROPERTY, device,
        &query, sizeof(query), &response, sizeof(response), FALSE, &event, &iosb);
    if (!req) return BusTypeUnknown;
    NTSTATUS status = IoCallDriver(device, req);
    if (status == STATUS_PENDING) {
        KeWaitForSingleObject(&event, Executive, KernelMode, FALSE, NULL);
        status = iosb.Status;
    }
    return NT_SUCCESS(status) && iosb.Information >= RTL_SIZEOF_THROUGH_FIELD(STORAGE_DEVICE_DESCRIPTOR, BusType)
        ? response.descriptor.BusType : BusTypeUnknown;
}

// Configuration only, at PASSIVE_LEVEL. Keep the buffers alive through
// completion and never send an IRP while holding the route lock.
static BOOLEAN QueryTopology(PDEVICE_OBJECT device, ULONG code, PVOID output, ULONG size)
{
    IO_STATUS_BLOCK iosb = {0};
    KEVENT event;
    KeInitializeEvent(&event, NotificationEvent, FALSE);
    PIRP req = IoBuildDeviceIoControlRequest(code, device, NULL, 0, output, size,
        FALSE, &event, &iosb);
    if (!req) return FALSE;
    NTSTATUS status = IoCallDriver(device, req);
    if (status == STATUS_PENDING) {
        KeWaitForSingleObject(&event, Executive, KernelMode, FALSE, NULL);
        status = iosb.Status;
    }
    return NT_SUCCESS(status) && iosb.Information == size;
}

// The service can also enroll an exclusive persistent file. Its contents
// never bootstrap a trusted mapping.
static NTSTATUS OpenCacheFile(DEVICE *d, CONFIG_INPUT *in, ULONG *cacheDisk, BOOLEAN persist)
{
    NTSTATUS status;
    PFILE_OBJECT file;
    HANDLE handle = NULL;
    IO_STATUS_BLOCK iosb;
    FILE_STANDARD_INFORMATION info;
    const ULONG flags = FO_NO_INTERMEDIATE_BUFFERING | FO_SYNCHRONOUS_IO;
    const ACCESS_MASK access = FILE_READ_DATA | FILE_WRITE_DATA | SYNCHRONIZE;
    status = ObReferenceObjectByHandle((HANDLE)in->Handle, access, *IoFileObjectType,
        UserMode, (PVOID *)&file, NULL);
    if (!NT_SUCCESS(status)) return status;
    PDEVICE_OBJECT volume = NULL, base = NULL;
    PDEVICE_OBJECT fs = IoGetBaseFileSystemDeviceObject(file);
    if (fs && fs->DeviceType == FILE_DEVICE_DISK_FILE_SYSTEM &&
        NT_SUCCESS(IoGetDiskDeviceObject(fs, &volume))) {
        base = IoGetDeviceAttachmentBaseRef(volume);
    }
    if (!base || base == d->Pdo) {
        status = STATUS_INVALID_DEVICE_REQUEST;
    } else if ((file->Flags & flags) != flags || (file->Flags & (FO_VOLUME_OPEN | FO_STREAM_FILE))) {
        status = STATUS_INVALID_PARAMETER;
    } else if (file->SharedRead || file->SharedWrite || file->SharedDelete) {
        status = STATUS_SHARING_VIOLATION;
    } else {
        // The volume PDO need not be the underlying disk PDO. Resolve the
        // actual file's volume and reject unknown or multi-extent backends.
        VOLUME_DISK_EXTENTS extents = {0};
        if (!QueryTopology(volume, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &extents, sizeof(extents))
            || extents.NumberOfDiskExtents != 1 || extents.Extents[0].DiskNumber == NO_CACHE_DISK
            || extents.Extents[0].StartingOffset.QuadPart < 0 || extents.Extents[0].ExtentLength.QuadPart <= 0) {
            status = STATUS_INVALID_DEVICE_REQUEST;
        } else {
            *cacheDisk = extents.Extents[0].DiskNumber;
            status = ObOpenObjectByPointer(file, OBJ_KERNEL_HANDLE, NULL, access,
                *IoFileObjectType, KernelMode, &handle);
        }
    }
    if (base) ObDereferenceObject(base);
    if (volume) ObDereferenceObject(volume);
    ObDereferenceObject(file);
    if (!NT_SUCCESS(status)) return status;
    status = ZwQueryInformationFile(handle, &iosb, &info, sizeof(info), FileStandardInformation);
    // Verify the file system's deletion state on the same file object we will use.
    if (!NT_SUCCESS(status) || !!info.DeletePending == !!persist || info.Directory ||
        (persist && info.NumberOfLinks != 1) ||
        info.EndOfFile.QuadPart != (LONGLONG)in->Bytes) {
        ZwClose(handle);
        return STATUS_INVALID_DEVICE_STATE;
    }
    d->File = handle;
    return STATUS_SUCCESS;
}

static BOOLEAN AllowedSource(DEVICE *d, BOOLEAN dataVolume, ULONG *number)
{
    STORAGE_BUS_TYPE bus = Bus(d->Lower);
    if (!dataVolume) {
        STORAGE_DEVICE_NUMBER source = {0};
        if (bus != BusTypeFileBackedVirtual ||
            !QueryTopology(d->Lower, IOCTL_STORAGE_GET_DEVICE_NUMBER, &source, sizeof(source)) ||
            source.DeviceType != FILE_DEVICE_DISK || source.DeviceNumber == NO_CACHE_DISK) return FALSE;
        *number = source.DeviceNumber;
        return TRUE;
    }
#ifdef PRIMO_DATA_VOLUME
    // Require the volume stack itself, not a whole disk or a multi-extent mapping.
    static const GUID basic = {0xebd0a0a2, 0xb9e5, 0x4433, {0x87,0xc0,0x68,0xb6,0xb7,0x26,0x99,0xc7}};
    PARTITION_INFORMATION_EX part = {0};
    VOLUME_DISK_EXTENTS ext = {0};
    if ((bus != BusTypeUsb && bus != BusTypeSata && bus != BusTypeNvme) ||
        ((d->Lower->Flags | d->Pdo->Flags) & DO_SYSTEM_BOOT_PARTITION) ||
        !QueryTopology(d->Lower, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &ext, sizeof(ext)) ||
        ext.NumberOfDiskExtents != 1 || ext.Extents[0].DiskNumber == NO_CACHE_DISK ||
        !QueryTopology(d->Lower, IOCTL_DISK_GET_PARTITION_INFO_EX, &part, sizeof(part)) ||
        part.PartitionStyle != PARTITION_STYLE_GPT || part.Gpt.Attributes != 0 ||
        !RtlEqualMemory(&part.Gpt.PartitionType, &basic, sizeof(basic)) ||
        part.StartingOffset.QuadPart <= 0 || part.PartitionLength.QuadPart <= 0 ||
        part.StartingOffset.QuadPart != ext.Extents[0].StartingOffset.QuadPart ||
        part.PartitionLength.QuadPart != ext.Extents[0].ExtentLength.QuadPart) return FALSE;
    *number = ext.Extents[0].DiskNumber;
    return TRUE;
#else
    return FALSE;
#endif
}

static NTSTATUS Configure(DEVICE *d, CONFIG_INPUT *in, ULONG code)
{
    BOOLEAN persist = code == PERSIST || code == DATA_PERSIST;
    BOOLEAN dataVolume = code == DATA_VOLUME || code == DATA_PERSIST;
    PEPROCESS owner = PsGetCurrentProcess();
    if (d->Owner && d->Owner != owner) return STATUS_ACCESS_DENIED;
    if (!!in->Bytes != !!in->Handle || (persist && !in->Bytes)) return STATUS_INVALID_PARAMETER;
    if (!in->Bytes && !in->L1Bytes) {
        Reset(d);
        return STATUS_SUCCESS;
    }
    ULONG source;
    if (!d->State.Started || d->State.Special || d->Owner || !AllowedSource(d, dataVolume, &source))
        return STATUS_INVALID_DEVICE_STATE;
    PPHYSICAL_MEMORY_RANGE ranges = MmGetPhysicalMemoryRangesEx2(NULL, 0);
    if (!ranges) return STATUS_INSUFFICIENT_RESOURCES;
    ULONGLONG physical = 0;
    for (PPHYSICAL_MEMORY_RANGE p = ranges; p->NumberOfBytes.QuadPart; ++p)
        physical += (ULONGLONG)p->NumberOfBytes.QuadPart;
    ExFreePool(ranges);
    if (!FitsMemory(in->L1Bytes, in->Bytes, physical)) return STATUS_INVALID_PARAMETER;
    LONG64 charge = CacheCharge(in->L1Bytes, in->Bytes) + (persist ? MAX_READ : 0);
    if (!Reserve(&Reserved, charge, (LONG64)(physical / 16))) return STATUS_INSUFFICIENT_RESOURCES;
    d->Charge = charge;

    ULONG cacheDisk = NO_CACHE_DISK;
    if (in->Bytes) {
        NTSTATUS status = OpenCacheFile(d, in, &cacheDisk, persist);
        if (!NT_SUCCESS(status)) {
            Reset(d);
            return status;
        }
    }
    KIRQL irql;
    KeAcquireSpinLock(&RouteLock, &irql);
    BOOLEAN linked = LinkRoute(&Routes, &d->Route, source, cacheDisk);
    KeReleaseSpinLock(&RouteLock, irql);
    if (!linked) {
        Reset(d);
        return STATUS_INVALID_DEVICE_REQUEST;
    }
    if (in->Bytes) {
        d->Slots = ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(SLOT) * (in->Bytes / BLOCK), TAG);
    }
    if (in->L1Bytes)
        d->Memory = ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(MEMORY_SLOT) * (in->L1Bytes / BLOCK), TAG);
    if (persist) d->Prior = ExAllocatePool2(POOL_FLAG_NON_PAGED, MAX_READ, TAG);
    if ((in->Bytes && !d->Slots) || (in->L1Bytes && !d->Memory) || (persist && !d->Prior)) {
        Reset(d);
        return STATUS_INSUFFICIENT_RESOURCES;
    }
    for (ULONG i = 0; i < LANES; ++i) {
        d->Lane[i].Buffer = ExAllocatePool2(POOL_FLAG_NON_PAGED, MAX_READ, TAG);
        if (!d->Lane[i].Buffer) {
            Reset(d);
            return STATUS_INSUFFICIENT_RESOURCES;
        }
    }
    if (!d->State.Started || d->State.Special) {
        Reset(d);
        return STATUS_DEVICE_NOT_READY;
    }
    ObReferenceObject(owner);
    d->Owner = owner;
    InterlockedIncrement64(&d->State.Epoch);
    InterlockedExchange64(&d->Stats.Bytes, (LONG64)in->Bytes);
    InterlockedExchange64(&d->Stats.L1Bytes, (LONG64)in->L1Bytes);
    InterlockedExchange64(&d->Stats.Persistent, persist);
    return STATUS_SUCCESS;
}

// Only lane zero touches the L2 file and index. Coalesce adjacent slots, even
// when the range wraps, into at most two transfers.
static BOOLEAN Transfer(DEVICE *d, LONG64 key, ULONG count, BOOLEAN write, PUCHAR data)
{
    LONG64 capacity = d->Stats.Bytes / BLOCK;
    LONG64 first = key % capacity;
    while (count) {
        LARGE_INTEGER offset;
        IO_STATUS_BLOCK iosb;
        ULONG blocks = (ULONG)min(capacity - first, count);
        ULONG bytes = blocks * BLOCK;
        offset.QuadPart = first * BLOCK;
        BOOLEAN previous = IoSetThreadHardErrorMode(FALSE);
        NTSTATUS status = write
            ? ZwWriteFile(d->File, NULL, NULL, NULL, &iosb, data, bytes, &offset, NULL)
            : ZwReadFile(d->File, NULL, NULL, NULL, &iosb, data, bytes, &offset, NULL);
        IoSetThreadHardErrorMode(previous);
        if (!NT_SUCCESS(status) || iosb.Information != bytes) {
            InterlockedExchange64(&d->Stats.L2Faulted, 1);
            return FALSE;
        }
        count -= blocks;
        data += bytes;
        first = 0;
    }
    return TRUE;
}

#include "l2.h"

static VOID ReadWorker(PDEVICE_OBJECT device, PVOID context)
{
    DEVICE *d = device->DeviceExtension;
    READ_LANE *lane = context;
    PIRP irp = lane->Irp;
    PIO_STACK_LOCATION stack = IoGetCurrentIrpStackLocation(irp);
    LONG64 key = stack->Parameters.Read.ByteOffset.QuadPart / BLOCK;
    LONG64 epoch = lane->Epoch;
    ULONG bytes = stack->Parameters.Read.Length;
    ULONG count = bytes / BLOCK;
    NTSTATUS status;
    ULONG_PTR length = 0;
    PUCHAR buffer = lane->Buffer;
    BOOLEAN exiting = PsGetProcessExitStatus(d->Owner) != STATUS_PENDING;
    BOOLEAN file = !exiting && lane == d->Lane && d->File && !d->Stats.L2Faulted && bytes <= d->Stats.Bytes;
    if (irp->Cancel || !d->State.Started) goto aborted;
    BOOLEAN hit = file && Current(&d->State, epoch) && ReadFileRange(d, key, epoch, count);
    if (hit) {
        status = STATUS_SUCCESS;
        length = bytes;
    } else {
        InterlockedIncrement64(&d->Stats.Misses);
        // Never fill from a caller-writable page. The MDL describes exactly this transfer.
        PMDL original = irp->MdlAddress;
        PMDL privateMdl = IoAllocateMdl(buffer, bytes, FALSE, FALSE, NULL);
        if (!privateMdl) {
            status = STATUS_INSUFFICIENT_RESOURCES;
            goto done;
        }
        MmBuildMdlForNonPagedPool(privateMdl);
        irp->MdlAddress = privateMdl;
        BOOLEAN sent = IoForwardIrpSynchronously(d->Lower, irp);
        irp->MdlAddress = original;
        IoFreeMdl(privateMdl);
        if (!sent) {
            status = STATUS_INSUFFICIENT_RESOURCES;
            goto done;
        }
        status = irp->IoStatus.Status;
        length = irp->IoStatus.Information;
    }
    if (irp->Cancel || !d->State.Started) goto aborted;
    if (NT_SUCCESS(status) && length <= bytes) {
        if (hit) {
            InterlockedIncrement64(&d->Stats.Hits);
            InterlockedExchangeAdd64(&d->Stats.L2ReadBytes, bytes);
        }
        RtlCopyMemory(lane->Data, buffer, length);
        if (!exiting && length == bytes && Current(&d->State, epoch)) {
            LONG64 capacity = d->Stats.L1Bytes / BLOCK;
            if (capacity >= count && !InterlockedCompareExchange(&d->MemoryGate, -1, 0)) {
                for (ULONG i = 0; i < count; ++i)
                    FillL1(&d->Memory[(key+i) % capacity], &d->State, epoch, key+i, buffer + i*BLOCK);
                InterlockedExchange(&d->MemoryGate, 0);
            }
            if (file && !hit && !d->Stats.L2Faulted) FillFileRange(d, key, epoch, count);
        }
    }
    goto done;
aborted:
    status = irp->Cancel ? STATUS_CANCELLED : STATUS_DEVICE_NOT_READY;
    length = 0;
done:
    if (exiting && InterlockedCompareExchange(&d->Users, -1, 1) == 1) {
        Reset(d);
        InterlockedExchange(&d->Users, 1);
    }
    InterlockedExchange(&lane->Busy, 0);
    InterlockedDecrement(&d->Users);
    Finish(d, irp, status, length);
}

// Hold shared admission until the synchronous hit or the worker has finished.
// Busy lanes never stall a read behind an unrelated storage request.
static BOOLEAN CachedRead(DEVICE *d, PIRP irp, PIO_STACK_LOCATION s, NTSTATUS *result)
{
    ULONG bytes = s->Parameters.Read.Length;
    LONG64 offset = s->Parameters.Read.ByteOffset.QuadPart;
    if (!bytes || bytes > MAX_READ || bytes % BLOCK || offset < 0 || offset % BLOCK ||
        !irp->MdlAddress || irp->MdlAddress->Next || MmGetMdlByteCount(irp->MdlAddress) < bytes ||
        KeGetCurrentIrql() > APC_LEVEL || irp->Cancel ||
        !EnterShared(&d->Users)) return FALSE;

    LONG64 epoch = d->State.Epoch;
    if (!d->Owner || !Current(&d->State, epoch)) goto bypass;
    PUCHAR data = MmGetSystemAddressForMdlSafe(irp->MdlAddress, NormalPagePriority | MdlMappingNoExecute);
    if (!data) goto bypass;
    if (d->Memory && PsGetProcessExitStatus(d->Owner) == STATUS_PENDING && EnterShared(&d->MemoryGate)) {
        BOOLEAN hit = ReadRange(d->Memory, d->Stats.L1Bytes / BLOCK, &d->State,
            epoch, offset / BLOCK, bytes / BLOCK, data);
        InterlockedDecrement(&d->MemoryGate);
        if (hit) {
            InterlockedIncrement64(&d->Stats.L1Hits);
            InterlockedExchangeAdd64(&d->Stats.L1ReadBytes, bytes);
            InterlockedDecrement(&d->Users);
            *result = Finish(d, irp, STATUS_SUCCESS, bytes);
            return TRUE;
        }
    }
    // Paging misses must never wait for a worker or start file I/O on another volume.
    if (irp->Flags & IRP_PAGING_IO) goto bypass;
    for (ULONG i = 0; i < LANES; ++i) {
        READ_LANE *lane = &d->Lane[i];
        if (InterlockedCompareExchange(&lane->Busy, 1, 0)) continue;
        lane->Data = data;
        lane->Irp = irp;
        lane->Epoch = epoch;
        IoMarkIrpPending(irp);
        *result = STATUS_PENDING;
        IoQueueWorkItem(lane->Work, ReadWorker, DelayedWorkQueue, lane);
        return TRUE;
    }
bypass:
    InterlockedDecrement(&d->Users);
    return FALSE;
}

#ifdef PRIMO_JOURNAL_LAB
#include "wal_io.h"
#endif

static NTSTATUS Control(DEVICE *d, PIRP irp, PIO_STACK_LOCATION s)
{
    const ULONG code = s->Parameters.DeviceIoControl.IoControlCode;
    PVOID buffer = irp->AssociatedIrp.SystemBuffer;
    if (KeGetCurrentIrql() != PASSIVE_LEVEL || irp->RequestorMode != UserMode ||
        IoGetRequestorProcess(irp) != PsGetCurrentProcess())
        return Finish(d, irp, STATUS_ACCESS_DENIED, 0);
    SECURITY_SUBJECT_CONTEXT subject;
    SeCaptureSubjectContext(&subject);
    PACCESS_TOKEN token = SeQuerySubjectContextToken(&subject);
    BOOLEAN admin = SeTokenIsAdmin(token);
    if (admin && (code == PERSIST || code == DATA_VOLUME || code == DATA_PERSIST)) {
        PTOKEN_USER user = NULL;
        admin = NT_SUCCESS(SeQueryInformationToken(token, TokenUser, (PVOID *)&user))
            && RtlEqualSid(user->User.Sid, SeExports->SeLocalSystemSid);
        if (user) ExFreePool(user);
    }
    SeReleaseSubjectContext(&subject);
    if (!admin) return Finish(d, irp, STATUS_ACCESS_DENIED, 0);

    if (InterlockedCompareExchange(&d->Users, -1, 0)) return Finish(d, irp, STATUS_DEVICE_BUSY, 0);
    if (d->Owner && PsGetProcessExitStatus(d->Owner) != STATUS_PENDING) Reset(d);
    NTSTATUS status = STATUS_SUCCESS;
    ULONG_PTR length = 0;
    if (code == WRITE_STATS) {
        if (!d->State.Started) status = STATUS_DEVICE_NOT_READY;
        else if (s->Parameters.DeviceIoControl.OutputBufferLength < sizeof(WRITE_COUNTERS))
            status = STATUS_BUFFER_TOO_SMALL;
        else {
            length = sizeof(WRITE_COUNTERS);
            RtlCopyMemory(buffer, &d->WriteStats, length);
        }
#ifdef PRIMO_JOURNAL_LAB
    } else if (code == JOURNAL) {
        status = JournalControl(d, s, buffer, &length);
#endif
    } else if (code == STATS) {
        ULONG size = s->Parameters.DeviceIoControl.OutputBufferLength;
        const ULONG legacy = FIELD_OFFSET(COUNTERS, L2Faulted);
        // An open volume handle can outlive surprise removal. Keep stop
        // available to the owner, but never report old tiers as online.
        if (!d->State.Started) {
            status = STATUS_DEVICE_NOT_READY;
        } else if (size < legacy) {
            status = STATUS_BUFFER_TOO_SMALL;
        } else {
            length = size >= sizeof(COUNTERS) ? sizeof(COUNTERS)
                : size >= (ULONG)FIELD_OFFSET(COUNTERS, Persistent) ? (ULONG)FIELD_OFFSET(COUNTERS, Persistent)
                : (size >= (ULONG)FIELD_OFFSET(COUNTERS, ReadBytes) ? (ULONG)FIELD_OFFSET(COUNTERS, ReadBytes) : legacy);
            RtlCopyMemory(buffer, &d->Stats, length);
        }
    } else if (s->Parameters.DeviceIoControl.InputBufferLength != sizeof(CONFIG_INPUT)) {
        status = STATUS_INVALID_PARAMETER;
    } else {
        status = Configure(d, buffer, code);
    }
    InterlockedExchange(&d->Users, 0);
    return Finish(d, irp, status, length);
}

static NTSTATUS Forwarded(PDEVICE_OBJECT device, PIRP irp, PVOID context)
{
    DEVICE *d = device->DeviceExtension;
    PIO_STACK_LOCATION s = IoGetCurrentIrpStackLocation(irp);
    BOOLEAN ok = NT_SUCCESS(irp->IoStatus.Status);
    if (s->MajorFunction == IRP_MJ_FLUSH_BUFFERS) {
        InterlockedIncrement64(ok ? &d->WriteStats.Flushed : &d->WriteStats.FlushFailed);
    } else if (s->MajorFunction == IRP_MJ_WRITE) {
        if (ok) {
            InterlockedExchangeAdd64(&d->Stats.WrittenBytes, (LONG64)irp->IoStatus.Information);
            InterlockedIncrement64(irp->IoStatus.Information == s->Parameters.Write.Length
                ? &d->WriteStats.Completed : &d->WriteStats.Short);
        } else InterlockedIncrement64(&d->WriteStats.Failed);
    }
    if (context) {
        EndChange(&d->State);
    }
    if (irp->PendingReturned) IoMarkIrpPending(irp);
    IoReleaseRemoveLock(&d->Remove, irp);
    return STATUS_CONTINUE_COMPLETION;
}

static NTSTATUS Dispatch(PDEVICE_OBJECT device, PIRP irp)
{
    DEVICE *d = device->DeviceExtension;
    PIO_STACK_LOCATION s = IoGetCurrentIrpStackLocation(irp);
    const UCHAR major = s->MajorFunction;
    NTSTATUS status = IoAcquireRemoveLock(&d->Remove, irp);
    if (!NT_SUCCESS(status)) return Finish(NULL, irp, status, 0);

    if (major == IRP_MJ_PNP) {
        switch (s->MinorFunction) {
        case IRP_MN_START_DEVICE:
            if (!IoForwardIrpSynchronously(d->Lower, irp))
                return Finish(d, irp, STATUS_INSUFFICIENT_RESOURCES, 0);
            if (NT_SUCCESS(irp->IoStatus.Status)) {
                Online(&d->State, 1);
            }
            return Finish(d, irp, irp->IoStatus.Status, irp->IoStatus.Information);
        case IRP_MN_DEVICE_USAGE_NOTIFICATION:
            if (s->Parameters.UsageNotification.InPath) {
                InterlockedExchange(&d->State.Special, 1);
                device->Flags &= ~DO_POWER_PAGABLE;
            }
            break;
        case IRP_MN_STOP_DEVICE:
        case IRP_MN_SURPRISE_REMOVAL:
            Online(&d->State, 0);
            break;
        case IRP_MN_REMOVE_DEVICE:
            Online(&d->State, 0);
            IoReleaseRemoveLockAndWait(&d->Remove, irp);
            Reset(d);
            for (ULONG i = 0; i < LANES; ++i) IoFreeWorkItem(d->Lane[i].Work);
            IoSkipCurrentIrpStackLocation(irp);
            status = IoCallDriver(d->Lower, irp);
            IoDetachDevice(d->Lower);
            IoDeleteDevice(device);
            return status;
        }
    }

    if (major == IRP_MJ_DEVICE_CONTROL) {
        ULONG code = s->Parameters.DeviceIoControl.IoControlCode;
#ifdef PRIMO_JOURNAL_LAB
        if (code == JOURNAL) return Control(d, irp, s);
#endif
        if (code == CONFIG || code == STATS || code == PERSIST || code == WRITE_STATS ||
            code == DATA_VOLUME || code == DATA_PERSIST) return Control(d, irp, s);
    }
    if (major == IRP_MJ_READ) {
        InterlockedExchangeAdd64(&d->Stats.ReadBytes, s->Parameters.Read.Length);
        if (!(s->Flags & (SL_KEY_SPECIFIED | SL_OVERRIDE_VERIFY_VOLUME | SL_BYPASS_IO)) &&
            (device->Flags & DO_DIRECT_IO) && CachedRead(d, irp, s, &status)) return status;
        InterlockedIncrement64(&d->Stats.Bypasses);
        InterlockedExchangeAdd64(&d->Stats.BypassBytes, s->Parameters.Read.Length);
    }
    // Fence both ends of every possible mutation, including short writes and TRIM.
    BOOLEAN fence = major == IRP_MJ_WRITE || major == IRP_MJ_DEVICE_CONTROL ||
        major == IRP_MJ_INTERNAL_DEVICE_CONTROL || major == IRP_MJ_FILE_SYSTEM_CONTROL ||
        major == IRP_MJ_POWER || major == IRP_MJ_SHUTDOWN || major == IRP_MJ_PNP;
    // Pass the original flags, flush, status and short transfers through unchanged.
    if (major == IRP_MJ_FLUSH_BUFFERS) InterlockedIncrement64(&d->WriteStats.Flushes);
    if (major == IRP_MJ_WRITE) {
        InterlockedIncrement64(&d->WriteStats.Writes);
        if (s->Flags & SL_WRITE_THROUGH) InterlockedIncrement64(&d->WriteStats.Through);
        InterlockedExchangeAdd64(&d->Stats.WriteBytes, s->Parameters.Write.Length);
    }
    if (major == IRP_MJ_WRITE && EnterShared(&d->Users)) {
        BeginWrite(&d->State, d->Memory, d->Stats.L1Bytes / BLOCK, d->Slots, d->Stats.Bytes / BLOCK,
            s->Parameters.Write.ByteOffset.QuadPart, s->Parameters.Write.Length);
        InterlockedDecrement(&d->Users);
    } else if (fence) {
        BeginChange(&d->State);
    }
    IoCopyCurrentIrpStackLocationToNext(irp);
    IoSetCompletionRoutine(irp, Forwarded, fence ? d : NULL, TRUE, TRUE, TRUE);
    return IoCallDriver(d->Lower, irp);
}

static NTSTATUS AddDevice(PDRIVER_OBJECT driver, PDEVICE_OBJECT pdo)
{
    PDEVICE_OBJECT device;
    NTSTATUS status = IoCreateDevice(driver, sizeof(DEVICE), NULL, FILE_DEVICE_DISK,
        FILE_DEVICE_SECURE_OPEN, FALSE, &device);
    if (!NT_SUCCESS(status)) return status;
    DEVICE *d = device->DeviceExtension;
    d->Pdo = pdo;
    IoInitializeRemoveLock(&d->Remove, TAG, 0, 0);
    for (ULONG i = 0; i < LANES; ++i) {
        d->Lane[i].Work = IoAllocateWorkItem(device);
        if (!d->Lane[i].Work) {
            while (i) IoFreeWorkItem(d->Lane[--i].Work);
            IoDeleteDevice(device);
            return STATUS_INSUFFICIENT_RESOURCES;
        }
    }
    status = IoAttachDeviceToDeviceStackSafe(device, pdo, &d->Lower);
    if (!NT_SUCCESS(status)) {
        for (ULONG i = 0; i < LANES; ++i) IoFreeWorkItem(d->Lane[i].Work);
        IoDeleteDevice(device);
        return status;
    }
    device->Flags |= d->Lower->Flags & (DO_DIRECT_IO | DO_BUFFERED_IO | DO_POWER_PAGABLE);
    device->DeviceType = d->Lower->DeviceType;
    device->Characteristics |= d->Lower->Characteristics;
    device->Flags &= ~DO_DEVICE_INITIALIZING;
    return STATUS_SUCCESS;
}

static VOID Unload(PDRIVER_OBJECT driver)
{
    UNREFERENCED_PARAMETER(driver);
}

NTSTATUS DriverEntry(PDRIVER_OBJECT driver, PUNICODE_STRING registry)
{
    UNREFERENCED_PARAMETER(registry);
    KeInitializeSpinLock(&RouteLock);
    int cpu[4];
    __cpuid(cpu, 1);
    HasCrc32 = (cpu[2] & (1 << 20)) != 0;
    for (ULONG i = 0; i <= IRP_MJ_MAXIMUM_FUNCTION; ++i)
        driver->MajorFunction[i] = Dispatch;
    driver->DriverExtension->AddDevice = AddDevice;
    driver->DriverUnload = Unload;
    return STATUS_SUCCESS;
}
