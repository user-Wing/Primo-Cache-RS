// Compiled only for the disposable Hyper-V journal lab, never part of the service.
using System;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

static class WalProbe {
    const int Page = 4096;
    const int Create = 0, Append = 1, Flush = 2, Through = 3, Read = 4;

    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern SafeFileHandle CreateFile(string path, uint access, uint share,
        IntPtr security, uint disposition, uint flags, IntPtr template);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool DeviceIoControl(SafeFileHandle device, uint code, byte[] input, int length,
        [Out] byte[] output, int capacity, out int returned, IntPtr overlapped);

    static byte[] Call(SafeFileHandle device, uint code, byte[] input, int size) {
        var output = new byte[size];
        for (int i=0; ; i++) {
            int n;
            if (DeviceIoControl(device, code, input, input.Length, output, size, out n, IntPtr.Zero)) {
                if (n != size) throw new IOException("Short response");
                return output;
            }
            int error = Marshal.GetLastWin32Error();
            if (error != 170 || i >= 100) throw new Win32Exception(error);
            System.Threading.Thread.Sleep(10);
        }
    }
    static SafeFileHandle Open(string path, int pages, bool fresh) {
        if (fresh) {
            using (var f = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None)) {
                f.Write(new byte[pages * Page], 0, pages * Page);
                f.Flush(true);
            }
        }
        var h = CreateFile(path, 0xc0000000, 0, IntPtr.Zero, 3, 0x20200000, IntPtr.Zero);
        if (h.IsInvalid) throw new Win32Exception(Marshal.GetLastWin32Error());
        return h;
    }
    static byte[] Pattern(int seed, int index) {
        var data = new byte[Page];
        for (int i=0; i<Page; i++) data[i] = (byte)((seed >> ((i%4)*8)) ^ (index*37 + i*13));
        return data;
    }
    static void Check(byte[] data, int offset, byte[] expected) {
        for (int i=0; i<Page; i++)
            if (data[offset+i] != expected[i]) throw new IOException("Mismatch at " + (offset+i));
    }
    static long[] Stats(SafeFileHandle device) {
        var raw = Call(device, 0x22e418, new byte[0], 64);
        var stats = new long[8];
        Buffer.BlockCopy(raw, 0, stats, 0, raw.Length);
        return stats;
    }
    static void Ordinary(string dir, int seed, bool fresh) {
        foreach (bool through in new []{false,true}) {
            string path = Path.Combine(dir, through ? "through.bin" : "flush.bin");
            var bytes = Pattern(seed, through ? 31 : 32);
            if (fresh) {
                using (var f = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None,
                        Page, through ? FileOptions.WriteThrough : FileOptions.None)) {
                    f.Write(bytes,0,Page);
                    f.Flush(true);
                }
            } else Check(File.ReadAllBytes(path),0,bytes);
        }
    }
    static void Run(string[] args) {
        bool arm = args[0] == "arm", fresh = args[0] != "replay";
        if (!arm && args[0] != "test" && fresh) throw new ArgumentException("Expected test, arm or replay");
        int seed = int.Parse(args[4]);
        string source = Path.Combine(args[2],"kernel-source.bin");
        string log = Path.Combine(args[3],"kernel.log");
        using (var device = PrimoLabV3.Open(args[1],false)) {
            long[] before = Stats(device);
            Ordinary(args[2],seed,fresh);
            using (var a = Open(source,16,fresh))
            using (var b = Open(log,18,fresh)) {
                byte[] request = new byte[24+Page];
                BitConverter.GetBytes(a.DangerousGetHandle().ToInt64()).CopyTo(request,0);
                BitConverter.GetBytes(b.DangerousGetHandle().ToInt64()).CopyTo(request,8);
                Func<int,int,int,byte[]> send = (op, index, value) => {
                    request[16] = (byte)op;
                    request[20] = (byte)index;
                    if (op == Through || op == Append) Pattern(seed,value).CopyTo(request,24);
                    return Call(device,0x22e41c,request,op == Read ? Page : 0);
                };
                if (fresh) {
                    send(Create,0,0);
                    send(Append,0,27);
                    send(Append,0,0);
                    send(Through,1,1);
                    for (int i=2; i<8; ++i) send(Append,i,i);
                }
                for (int i=0; i<8; ++i) Check(send(Read,i,0),0,Pattern(seed,i));
                if (arm) {
                    Console.WriteLine("ACK seed={0} pages=8 writes=9",seed);
                    Console.Out.Flush();
                    // Only the last scratch page can change beyond the observed prefix.
                    var timer = System.Diagnostics.Stopwatch.StartNew();
                    for (int i=0; timer.Elapsed.TotalSeconds < 45; ++i) {
                        send(i%4 == 3 ? Through : Append,15,i);
                    }
                    throw new TimeoutException("Missed interruption");
                }
                send(Flush,0,0);
                send(Flush,0,0);
                GC.KeepAlive(a);
                GC.KeepAlive(b);
            }
            var after = Stats(device);
            for (int i=0; i<after.Length; i++) after[i] -= before[i];
            Console.WriteLine("write,through,completed,short,failed,flush,done,failed: " + string.Join(",",after));
            if (after[3] != 0 || after[4] != 0 || after[7] != 0 ||
                (fresh && (after[2] == 0 || after[6] == 0))) throw new IOException("Unexpected write status");
        }
        var image = File.ReadAllBytes(source);
        for (int i=0; i<8; ++i) Check(image,i*Page,Pattern(seed,i));
        Console.WriteLine("Verified seed={0}, eight pages, overwrite, double flush, write-through and NTFS",seed);
    }
    static int Main(string[] args) {
        try { Run(args); return 0; }
        catch (Exception e) { Console.Error.WriteLine(e); return 1; }
    }
}
