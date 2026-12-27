using System;
using System.IO;
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

public static class RemountProbe {
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern SafeFileHandle CreateFile(string path, uint access, uint share, IntPtr sa,
        uint disposition, uint attributes, IntPtr template);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool DeviceIoControl(SafeFileHandle h, uint code, IntPtr input, uint n,
        IntPtr output, uint size, out uint returned, IntPtr overlapped);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool FlushFileBuffers(SafeFileHandle h);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool GetFileInformationByHandle(SafeFileHandle h, [Out] uint[] info);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool SetFileInformationByHandle(SafeFileHandle h, int kind, ref byte data, uint size);

    static void Check(bool ok) {
        if (!ok) throw new Win32Exception(Marshal.GetLastWin32Error());
    }
    public static SafeFileHandle Open(string path, bool volume, bool create) {
        // Non-volume handles are exclusive, with DELETE access and OPEN_REPARSE_POINT.
        var h = CreateFile(path, volume ? 0xc0000000u : 0xc0010000u, volume ? 3u : 0u,
            IntPtr.Zero, create ? 1u : 3u, volume ? 0u : 0x00200000u, IntPtr.Zero);
        Check(!h.IsInvalid);
        return h;
    }
    public static void Control(SafeFileHandle h, uint code) {
        uint n;
        Check(DeviceIoControl(h, code, IntPtr.Zero, 0, IntPtr.Zero, 0, out n, IntPtr.Zero));
    }
    public static void Flush(SafeFileHandle h) { Check(FlushFileBuffers(h)); }
    public static ulong FileId(SafeFileHandle h, uint serial) {
        var info = new uint[13]; // BY_HANDLE_FILE_INFORMATION
        Check(GetFileInformationByHandle(h, info));
        if (info[7] != serial || info[10] != 1 || (info[0] & 0x410) != 0)
            throw new IOException("Unexpected probe volume, link count or attributes.");
        return ((ulong)info[11] << 32) | info[12];
    }
    public static void Delete(SafeFileHandle h) {
        byte remove = 1; // FileDispositionInfo
        Check(SetFileInformationByHandle(h, 4, ref remove, 1));
    }
}
