// Only built by -JournalLab. No raw-sector writes, paths or global bindings.
// The caller keeps two exclusive files open and uses this explicit protocol.
typedef struct { HANDLE Files[2]; NTSTATUS Error; } WAL_IO;
typedef struct {
    ULONGLONG Handles[2];
    ULONG Operation, Block;
    UCHAR Bytes[BLOCK];
} WAL_REQUEST;
C_ASSERT(sizeof(WAL_REQUEST) == 24 + BLOCK);

static BOOLEAN WalPage(PVOID context, BOOLEAN log, BOOLEAN write, ULONG index, UCHAR *data)
{
    WAL_IO *io = context;
    IO_STATUS_BLOCK result;
    LARGE_INTEGER at;
    at.QuadPart = (LONGLONG)index * BLOCK;
    io->Error = write
        ? ZwWriteFile(io->Files[log], NULL, NULL, NULL, &result, data, BLOCK, &at, NULL)
        : ZwReadFile(io->Files[log], NULL, NULL, NULL, &result, data, BLOCK, &at, NULL);
    if (!NT_SUCCESS(io->Error)) return FALSE;
    if (result.Information != BLOCK) io->Error = STATUS_DEVICE_DATA_ERROR;
    return NT_SUCCESS(io->Error);
}

static BOOLEAN WalSync(PVOID context, BOOLEAN log)
{
    WAL_IO *io = context;
    IO_STATUS_BLOCK result;
    io->Error = ZwFlushBuffersFile(io->Files[log], &result);
    return NT_SUCCESS(io->Error);
}

#include "wal.h"

static NTSTATUS WalFile(HANDLE given, ULONG pages, HANDLE *handle, ULONG *disk, ULONGLONG id[4])
{
    PFILE_OBJECT file;
    const ACCESS_MASK access = FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    NTSTATUS status = ObReferenceObjectByHandle(given, access, *IoFileObjectType,
        UserMode, (PVOID *)&file, NULL);
    if (!NT_SUCCESS(status)) return status;
    const ULONG flags = FO_NO_INTERMEDIATE_BUFFERING | FO_SYNCHRONOUS_IO;
    PDEVICE_OBJECT volume = NULL, fs = IoGetBaseFileSystemDeviceObject(file);
    VOLUME_DISK_EXTENTS ext = {0};
    if ((file->Flags & flags) != flags || (file->Flags & (FO_VOLUME_OPEN | FO_STREAM_FILE)) ||
        file->SharedRead || file->SharedWrite || file->SharedDelete ||
        !fs || fs->DeviceType != FILE_DEVICE_DISK_FILE_SYSTEM ||
        !NT_SUCCESS(IoGetDiskDeviceObject(fs, &volume)) || Bus(volume) != BusTypeFileBackedVirtual ||
        !QueryTopology(volume, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &ext, sizeof(ext)) ||
        ext.NumberOfDiskExtents != 1 || ext.Extents[0].DiskNumber == NO_CACHE_DISK) {
        status = STATUS_INVALID_DEVICE_REQUEST;
    } else {
        *disk = ext.Extents[0].DiskNumber;
        status = ObOpenObjectByPointer(file, OBJ_KERNEL_HANDLE, NULL, access,
            *IoFileObjectType, KernelMode, handle);
    }
    if (volume) ObDereferenceObject(volume);
    ObDereferenceObject(file);
    if (!NT_SUCCESS(status)) return status;

    IO_STATUS_BLOCK result;
    FILE_STANDARD_INFORMATION info;
    FILE_BASIC_INFORMATION basic;
    FILE_ID_INFORMATION identity;
    status = ZwQueryInformationFile(*handle, &result, &info, sizeof(info), FileStandardInformation);
    if (!NT_SUCCESS(status)) return status;
    if (info.Directory || info.DeletePending || info.NumberOfLinks != 1 ||
        info.EndOfFile.QuadPart != (LONGLONG)pages * BLOCK) return STATUS_INVALID_PARAMETER;
    status = ZwQueryInformationFile(*handle, &result, &basic, sizeof(basic), FileBasicInformation);
    if (!NT_SUCCESS(status)) return status;
    if (basic.FileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_COMPRESSED |
        FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_ENCRYPTED)) return STATUS_INVALID_PARAMETER;
    status = ZwQueryInformationFile(*handle, &result, &identity, sizeof(identity), FileIdInformation);
    if (!NT_SUCCESS(status)) return status;
    id[0] = identity.VolumeSerialNumber;
    id[1] = basic.CreationTime.QuadPart;
    RtlCopyMemory(id + 2, &identity.FileId, sizeof(identity.FileId));
    return id[0] && id[1] && (id[2] || id[3]) ? STATUS_SUCCESS : STATUS_INVALID_PARAMETER;
}

static NTSTATUS JournalControl(DEVICE *d, PIO_STACK_LOCATION s, WAL_REQUEST *request, ULONG_PTR *length)
{
    if (s->Parameters.DeviceIoControl.InputBufferLength != sizeof(*request) ||
        (request->Operation == WAL_READ && s->Parameters.DeviceIoControl.OutputBufferLength < BLOCK))
        return STATUS_INVALID_PARAMETER;
    ULONG number, source = NO_CACHE_DISK, log = NO_CACHE_DISK;
    if (!d->State.Started || d->State.Special || d->Owner || !AllowedSource(d, FALSE, &number))
        return STATUS_INVALID_DEVICE_STATE;
    WAL_IO io = {0};
    WAL_PAIR pair;
    BOOLEAN previous = IoSetThreadHardErrorMode(FALSE);
    NTSTATUS status = WalFile((HANDLE)request->Handles[0], WAL_CAP, &io.Files[0], &source, pair.Source);
    if (NT_SUCCESS(status)) status = WalFile((HANDLE)request->Handles[1], WAL_CAP + 2,
        &io.Files[1], &log, pair.Log);
    if (NT_SUCCESS(status)) {
        KIRQL irql;
        KeAcquireSpinLock(&RouteLock, &irql);
        BOOLEAN linked = number == source && LinkRoute(&Routes, &d->Route, source, log);
        KeReleaseSpinLock(&RouteLock, irql);
        if (linked) {
            WAL_PAGES *work = ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(WAL_PAGES), TAG);
            if (!work) status = STATUS_INSUFFICIENT_RESOURCES;
            else {
                if (!WalRun(&io, &pair, work, request->Operation, request->Block, request->Bytes))
                    status = NT_SUCCESS(io.Error) ? STATUS_DATA_ERROR : io.Error;
                else if (request->Operation == WAL_READ) {
                    RtlMoveMemory(request, request->Bytes, BLOCK);
                    *length = BLOCK;
                }
                ExFreePool(work);
            }
            KeAcquireSpinLock(&RouteLock, &irql);
            UnlinkRoute(&Routes, &d->Route);
            KeReleaseSpinLock(&RouteLock, irql);
        } else status = STATUS_INVALID_DEVICE_REQUEST;
    }
    if (io.Files[1]) ZwClose(io.Files[1]);
    if (io.Files[0]) ZwClose(io.Files[0]);
    IoSetThreadHardErrorMode(previous);
    return status;
}
