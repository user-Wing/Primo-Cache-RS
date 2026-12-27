// One system thread per opted-in volume owns the FIFO and all its private pages.
// Only admission and the IRP list are protected by Lock. Never wait at DISPATCH_LEVEL.
static ULONGLONG Millis(void)
{
    return KeQueryInterruptTime() / 10000;
}

static NTSTATUS BackFile(DEVICE *d, WRITER *w, ULONG slot, ULONG bytes, BOOLEAN write)
{
    IO_STATUS_BLOCK io = {0};
    LARGE_INTEGER at;
    at.QuadPart = d->Stats.Bytes + (LONG64)(slot - w->Queue.Ram) * BLOCK;
    NTSTATUS status = write
        ? ZwWriteFile(d->File, NULL, NULL, NULL, &io, w->Scratch, bytes, &at, NULL)
        : ZwReadFile(d->File, NULL, NULL, NULL, &io, w->Scratch, bytes, &at, NULL);
    if (NT_SUCCESS(status) && io.Information != bytes) status = STATUS_DEVICE_DATA_ERROR;
    if (!NT_SUCCESS(status)) InterlockedExchange64(&d->Stats.L2Faulted, 1);
    return status;
}

static NTSTATUS LowerWrite(DEVICE *d, PUCHAR buffer, ULONG bytes, LONG64 offset, ULONG_PTR *done)
{
    IO_STATUS_BLOCK io = {0};
    LARGE_INTEGER at;
    KEVENT event;
    at.QuadPart = offset;
    KeInitializeEvent(&event, NotificationEvent, FALSE);
    PIRP irp = IoBuildSynchronousFsdRequest(bytes ? IRP_MJ_WRITE : IRP_MJ_FLUSH_BUFFERS,
        d->Lower, buffer, bytes, bytes ? &at : NULL, &event, &io);
    if (!irp) return STATUS_INSUFFICIENT_RESOURCES;
    if (bytes) IoGetNextIrpStackLocation(irp)->Flags |= SL_WRITE_THROUGH;
    NTSTATUS status = IoCallDriver(d->Lower, irp);
    if (status == STATUS_PENDING) {
        KeWaitForSingleObject(&event, Executive, KernelMode, FALSE, NULL);
        status = io.Status;
    }
    *done = io.Information;
    return status;
}

static NTSTATUS BackFailure(WRITER *w, NTSTATUS status)
{
    InterlockedIncrement64(&w->Stats.Failures);
    InterlockedExchange64(&w->Stats.Error, (ULONG)status);
    return status;
}

static NTSTATUS DrainWrites(DEVICE *d, WRITER *w, ULONG count)
{
    if (!count) return STATUS_SUCCESS;
    WRITE_FIFO *q = &w->Queue;
    while (count) {
        if (!d->State.Started) return BackFailure(w, STATUS_DEVICE_NOT_READY);
        ULONG n = WriteRun(q, count), bytes = n * BLOCK;
        WRITE_RECORD *record = q->Records + q->Head;
        PUCHAR data;
        if (q->Head < q->Ram) data = w->Ram + (SIZE_T)q->Head * BLOCK;
        else {
            NTSTATUS status = BackFile(d, w, q->Head, bytes, FALSE);
            if (!NT_SUCCESS(status)) return BackFailure(w, status);
            data = w->Scratch;
            for (ULONG i = 0; i < n; ++i) {
                if (record[i].Check != Check(data + i * BLOCK)) {
                    InterlockedExchange64(&d->Stats.L2Faulted, 1);
                    return BackFailure(w, STATUS_CRC_ERROR);
                }
            }
        }
        ULONG_PTR done = 0;
        NTSTATUS status = LowerWrite(d, data, bytes, record->Offset, &done);
        if (!ConsumeWrites(q, n, NT_SUCCESS(status), done, Millis()))
            return BackFailure(w, NT_SUCCESS(status) ? STATUS_DEVICE_DATA_ERROR : status);
        InterlockedExchangeAdd64(&d->Stats.WrittenBytes, bytes);
        InterlockedExchangeAdd64(&w->Stats.Drained, bytes);
        InterlockedExchangeAdd64(&w->Stats.Dirty, -(LONG64)bytes);
        count -= n;
    }
    if (!q->Count) InterlockedExchange64(&w->Stats.Error, 0);
    return STATUS_SUCCESS;
}

// Publish only after copying the entire request. A failed spill leaves no
// partial acknowledgement and falls back to the original IRP after a drain.
static BOOLEAN StageWrite(DEVICE *d, WRITER *w, PUCHAR source, LONG64 offset, ULONG bytes)
{
    WRITE_FIFO *q = &w->Queue;
    ULONG blocks = bytes / BLOCK;
    ULONGLONG now = Millis();
    for (ULONG i = 0; i < blocks;) {
        ULONG slot = (q->Head + q->Count + i) % q->Capacity;
        BOOLEAN ram = slot < q->Ram;
        ULONG n = min(blocks-i, (ram ? q->Ram : q->Capacity) - slot);
        PUCHAR data = ram ? w->Ram + (SIZE_T)slot * BLOCK : w->Scratch;
        RtlCopyMemory(data, source + i * BLOCK, n * BLOCK);
        for (ULONG j = 0; j < n; ++j) {
            WRITE_RECORD *record = q->Records + slot + j;
            record->Offset = offset + (i+j) * BLOCK;
            record->Since = now;
            if (!ram) record->Check = Check(data + j * BLOCK);
        }
        if (!ram) {
            NTSTATUS status = BackFile(d, w, slot, n * BLOCK, TRUE);
            if (!NT_SUCCESS(status)) {
                BackFailure(w, status);
                return FALSE;
            }
            InterlockedExchangeAdd64(&w->Stats.FileWrites, n * BLOCK);
        }
        i += n;
    }
    if (!d->State.Started) return FALSE;
    LONG64 capacity = d->Stats.L1Bytes / BLOCK;
    BeginBlockWrite(&d->State, d->Memory, capacity, d->Slots, d->Stats.Bytes / BLOCK, offset, bytes, d->Granule);
    q->LastWrite = now;
    q->Count += blocks;
    InterlockedExchangeAdd64(&w->Stats.Dirty, bytes);
    InterlockedExchangeAdd64(&w->Stats.Accepted, bytes);
    EndChange(&d->State);
    // A retained clean copy must also come from our private bytes, never the caller.
    if ((q->Flags & 2) && capacity && !InterlockedCompareExchange(&d->MemoryGate, -1, 0)) {
        LONG64 epoch = d->State.Epoch;
        for (ULONG i = 0; i < blocks; ++i) {
            ULONG slot = (q->Head + q->Count - blocks + i) % q->Capacity;
            LONG64 key = offset / BLOCK + i;
            if (slot < q->Ram)
                FillL1(&d->Memory[key % capacity], &d->State, epoch, key, w->Ram + (SIZE_T)slot * BLOCK);
        }
        InterlockedExchange(&d->MemoryGate, 0);
    }
    return TRUE;
}

static void ProcessRequest(PDEVICE_OBJECT device, WRITER *w, PIRP irp)
{
    DEVICE *d = device->DeviceExtension;
    PIO_STACK_LOCATION s = IoGetCurrentIrpStackLocation(irp);
    WRITE_FIFO *q = &w->Queue;
    if (!w->Quit && s->MajorFunction == IRP_MJ_WRITE && !s->MinorFunction &&
        !s->Flags && !(irp->Flags & (IRP_PAGING_IO | IRP_SYNCHRONOUS_PAGING_IO)) &&
        !irp->Cancel && !d->Paused && !w->Stats.Error && !d->Stats.L2Faulted &&
        Current(&d->State, d->State.Epoch) && PsGetProcessExitStatus(d->Owner) == STATUS_PENDING) {
        ULONG bytes = s->Parameters.Write.Length;
        LONG64 offset = s->Parameters.Write.ByteOffset.QuadPart;
        if (FitsWrite(offset, bytes, w->Limit, q->Capacity) && irp->MdlAddress &&
            !irp->MdlAddress->Next && MmGetMdlByteCount(irp->MdlAddress) >= bytes) {
            PUCHAR data = MmGetSystemAddressForMdlSafe(irp->MdlAddress, NormalPagePriority | MdlMappingNoExecute);
            ULONG n = bytes / BLOCK, free = q->Capacity - q->Count;
            ULONG release = min(q->Count, max(n, d->Granule / BLOCK));
            if (data && (n <= free || NT_SUCCESS(DrainWrites(d, w, release))) &&
                StageWrite(d, w, data, offset, bytes)) {
                InterlockedIncrement64(&d->WriteStats.Writes);
                InterlockedExchangeAdd64(&d->Stats.WriteBytes, bytes);
                Finish(d, irp, STATUS_SUCCESS, bytes);
                return;
            }
        }
    }
    // Reads (including partial/unaligned reads), FUA, paging I/O, flushes and
    // mutations may not overtake dirty copies. Preserve the original lower IRP.
    NTSTATUS status = DrainWrites(d, w, q->Count);
    if (!NT_SUCCESS(status) && !(s->MajorFunction == IRP_MJ_POWER && s->MinorFunction == IRP_MN_SET_POWER))
        Finish(d, irp, status, 0);
    else Pass(device, irp);
}

static VOID WriteWorker(PVOID context)
{
    WRITER *w = context;
    PDEVICE_OBJECT device = w->Device;
    DEVICE *d = device->DeviceExtension;
    WRITE_FIFO *q = &w->Queue;
    LARGE_INTEGER interval;
    interval.QuadPart = -1000000; // 100 ms
    IoSetThreadHardErrorMode(FALSE);
    for (;;) {
        KIRQL irql;
        KeAcquireSpinLock(&d->Lock, &irql);
        LIST_ENTRY *item = IsListEmpty(&w->Pending) ? NULL : RemoveHeadList(&w->Pending);
        w->Busy = item != NULL;
        if (!item && w->Quit) {
            d->Writer = NULL;
            KeReleaseSpinLock(&d->Lock, irql);
            break;
        }
        KeReleaseSpinLock(&d->Lock, irql);
        if (item == &w->Marker) {
            w->Result = DrainWrites(d, w, q->Count);
            if (NT_SUCCESS(w->Result) && d->State.Started) {
                ULONG_PTR done;
                w->Result = LowerWrite(d, NULL, 0, 0, &done);
                if (!NT_SUCCESS(w->Result)) BackFailure(w, w->Result);
                else InterlockedExchange64(&w->Stats.Error, 0);
            }
            w->Quit = w->Stop && NT_SUCCESS(w->Result);
            KeSetEvent(&w->Done, IO_NO_INCREMENT, FALSE);
        } else if (item) {
            ProcessRequest(device, w, CONTAINING_RECORD(item, IRP, Tail.Overlay.ListEntry));
        } else {
            KeWaitForSingleObject(&w->Wake, Executive, KernelMode, FALSE, q->Count ? &interval : NULL);
        }
        if (q->Count && d->State.Started) {
            ULONG n = PsGetProcessExitStatus(d->Owner) != STATUS_PENDING
                ? q->Count : DueWrites(q, Millis());
            if (n) DrainWrites(d, w, n);
        }
    }
    PsTerminateSystemThread(STATUS_SUCCESS);
}

static void FreeWriter(WRITER *w)
{
    if (w->Queue.Records) ExFreePoolWithTag(w->Queue.Records, TAG);
    if (w->Ram) ExFreePoolWithTag(w->Ram, TAG);
    if (w->Scratch) ExFreePoolWithTag(w->Scratch, TAG);
    ExFreePoolWithTag(w, TAG);
}

static NTSTATUS StartWriter(PDEVICE_OBJECT device, BACK_INPUT *in, LONG64 limit)
{
    DEVICE *d = device->DeviceExtension;
    WRITER *w = ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(*w), TAG);
    if (!w) return STATUS_INSUFFICIENT_RESOURCES;
    WRITE_FIFO *q = &w->Queue;
    q->Capacity = (ULONG)((in->Ram + in->File) / BLOCK);
    q->Ram = (ULONG)(in->Ram / BLOCK);
    q->Mode = (ULONG)in->Mode;
    q->Flags = (ULONG)in->Flags;
    q->Delay = in->Seconds * 1000;
    q->Records = ExAllocatePool2(POOL_FLAG_NON_PAGED, q->Capacity * sizeof(WRITE_RECORD), TAG);
    if (in->Ram) w->Ram = ExAllocatePool2(POOL_FLAG_NON_PAGED, in->Ram, TAG);
    if (in->File) w->Scratch = ExAllocatePool2(POOL_FLAG_NON_PAGED, MAX_READ, TAG);
    if (!q->Records || (in->Ram && !w->Ram) || (in->File && !w->Scratch)) {
        FreeWriter(w);
        return STATUS_INSUFFICIENT_RESOURCES;
    }
    w->Limit = limit;
    w->Stats.Ram = in->Ram;
    w->Stats.File = in->File;
    w->Stats.Seconds = in->Seconds;
    w->Stats.Mode = in->Mode;
    InitializeListHead(&w->Pending);
    KeInitializeEvent(&w->Wake, SynchronizationEvent, FALSE);
    KeInitializeEvent(&w->Done, SynchronizationEvent, FALSE);
    w->Device = device;
    NTSTATUS status = PsCreateSystemThread(&w->Thread, SYNCHRONIZE, NULL, NULL, NULL, WriteWorker, w);
    if (!NT_SUCCESS(status)) {
        FreeWriter(w);
    } else {
        KIRQL irql;
        KeAcquireSpinLock(&d->Lock, &irql);
        d->Writer = w;
        KeReleaseSpinLock(&d->Lock, irql);
    }
    return status;
}

// Called exclusively by Control or after all IRPs have left on PnP removal.
static NTSTATUS SyncWriter(DEVICE *d, BOOLEAN stop, BOOLEAN removed)
{
    WRITER *w = d->Writer;
    if (!w) return STATUS_SUCCESS;
    KIRQL irql;
    KeAcquireSpinLock(&d->Lock, &irql);
    if (removed) w->Quit = TRUE;
    else {
        w->Stop = stop;
        InsertTailList(&w->Pending, &w->Marker);
    }
    KeReleaseSpinLock(&d->Lock, irql);
    KeSetEvent(&w->Wake, IO_NO_INCREMENT, FALSE);
    if (!removed) {
        KeWaitForSingleObject(&w->Done, Executive, KernelMode, FALSE, NULL);
        if (!stop || !NT_SUCCESS(w->Result)) return w->Result;
    }
    ZwWaitForSingleObject(w->Thread, FALSE, NULL);
    ZwClose(w->Thread);
    FreeWriter(w);
    return STATUS_SUCCESS;
}

static BOOLEAN QueueRequest(DEVICE *d, PIRP irp, PIO_STACK_LOCATION s)
{
    UCHAR major = s->MajorFunction;
    if (major == IRP_MJ_PNP) {
        if (s->MinorFunction == IRP_MN_CANCEL_REMOVE_DEVICE || s->MinorFunction == IRP_MN_CANCEL_STOP_DEVICE)
            InterlockedExchange(&d->Paused, 0);
        if (s->MinorFunction != IRP_MN_QUERY_REMOVE_DEVICE && s->MinorFunction != IRP_MN_QUERY_STOP_DEVICE &&
            s->MinorFunction != IRP_MN_DEVICE_USAGE_NOTIFICATION) return FALSE;
        if (s->MinorFunction != IRP_MN_DEVICE_USAGE_NOTIFICATION) InterlockedExchange(&d->Paused, 1);
    } else if (major == IRP_MJ_POWER) {
        if (s->MinorFunction != IRP_MN_SET_POWER && s->MinorFunction != IRP_MN_QUERY_POWER) return FALSE;
        BOOLEAN up = s->Parameters.Power.Type == DevicePowerState
            ? s->Parameters.Power.State.DeviceState == PowerDeviceD0
            : s->Parameters.Power.State.SystemState == PowerSystemWorking;
        if (s->MinorFunction == IRP_MN_SET_POWER) InterlockedExchange(&d->Paused, !up);
        if (up) return FALSE;
    } else if (major == IRP_MJ_SHUTDOWN) InterlockedExchange(&d->Paused, 1);
    else if (major != IRP_MJ_WRITE && major != IRP_MJ_READ && major != IRP_MJ_FLUSH_BUFFERS &&
        major != IRP_MJ_DEVICE_CONTROL && major != IRP_MJ_INTERNAL_DEVICE_CONTROL &&
        major != IRP_MJ_FILE_SYSTEM_CONTROL) return FALSE;

    KIRQL irql;
    KeAcquireSpinLock(&d->Lock, &irql);
    WRITER *w = d->Writer;
    BOOLEAN queue = w && (major == IRP_MJ_WRITE || major == IRP_MJ_FLUSH_BUFFERS ||
        w->Stats.Dirty || w->Busy || !IsListEmpty(&w->Pending));
    if (queue) {
        IoMarkIrpPending(irp);
        InsertTailList(&w->Pending, &irp->Tail.Overlay.ListEntry);
        KeSetEvent(&w->Wake, IO_NO_INCREMENT, FALSE);
    }
    KeReleaseSpinLock(&d->Lock, irql);
    return queue;
}
