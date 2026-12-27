using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

public static class PrimoLabV3 {
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern SafeFileHandle CreateFile(string path, uint access, uint share,
        IntPtr security, uint disposition, uint flags, IntPtr template);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool SetFileInformationByHandle(SafeFileHandle file, uint kind,
        ref byte value, uint size);
    [DllImport("kernel32.dll", SetLastError=true, EntryPoint="SetFileInformationByHandle")]
    static extern bool SetLength(SafeFileHandle file, uint kind, ref ulong length, uint size);

    public static void Resize(SafeFileHandle file, ulong length) {
        if (!SetLength(file, 6, ref length, 8))
            throw new Win32Exception(Marshal.GetLastWin32Error());
    }
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool DeviceIoControl(SafeFileHandle volume, uint code,
        [In] ulong[] input, uint sizeIn, [Out] ulong[] output, uint sizeOut,
        out uint returned, IntPtr overlapped);

    public static SafeFileHandle Open(string path, bool cache) {
        // GENERIC_READ | GENERIC_WRITE. Cache: CREATE_NEW, DELETE_ON_CLOSE, NO_BUFFERING.
        var h = CreateFile(path, 0xc0000000, cache ? 0u : 3u, IntPtr.Zero,
            cache ? 1u : 3u, cache ? 0x24000000u : 0u, IntPtr.Zero);
        if (h.IsInvalid) throw new Win32Exception(Marshal.GetLastWin32Error());
        // FileDispositionInfo makes DeletePending observable before the final close.
        byte delete = 1;
        if (cache && !SetFileInformationByHandle(h, 4, ref delete, 1)) {
            int error = Marshal.GetLastWin32Error();
            h.Dispose();
            throw new Win32Exception(error);
        }
        return h;
    }
    static uint Control(SafeFileHandle volume, uint code, ulong[] input, ulong[] output) {
        for (int i = 0; ; ++i) {
            uint n;
            if (DeviceIoControl(volume, code, input, input == null ? 0u : (uint)input.Length * 8,
                output, output == null ? 0u : (uint)output.Length * 8, out n, IntPtr.Zero)) return n;
            int error = Marshal.GetLastWin32Error();
            if (error != 170 || i >= 100) throw new Win32Exception(error);
            System.Threading.Thread.Sleep(20);
        }
    }
    public static void Configure(SafeFileHandle volume, SafeFileHandle file, ulong bytes, ulong ram) {
        ConfigureRead(volume, file, bytes, ram, false, false);
    }
    public static void ConfigureRead(SafeFileHandle volume, SafeFileHandle file, ulong bytes, ulong ram,
        bool persistent, bool dataVolume, ulong[] write = null) {
        var input = new ulong[] { bytes == 0 ? 0 : (ulong)file.DangerousGetHandle().ToInt64(), bytes, ram };
        if (write != null) {
            if (write.Length != 6) throw new ArgumentException("Expected L1,L2,seconds,mode,flags,block");
            Array.Resize(ref input, 9);
            write.CopyTo(input, 3);
        }
        uint code = dataVolume ? (persistent ? 0x22e414u : 0x22e410u)
                               : (persistent ? 0x22e40cu : 0x22e404u);
        Control(volume, code, input, null);
        GC.KeepAlive(file);
    }
    public static ulong[] WriteBack(SafeFileHandle volume) {
        var stats = new ulong[10];
        if (Control(volume, 0x22e424, null, stats) != 80) throw new InvalidOperationException("Unexpected write stats");
        return stats;
    }
    public static void Flush(SafeFileHandle volume) {
        Control(volume, 0x22e428, null, null);
    }
    public static ulong[] Status(SafeFileHandle volume) {
        var stats = new ulong[16];
        uint n = Control(volume, 0x22e408, null, stats);
        if (n != 56 && n != 112 && n != 128) throw new InvalidOperationException("Unexpected stats size");
        Array.Resize(ref stats, (int)n / 8);
        return stats;
    }
}
