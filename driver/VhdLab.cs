using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Threading;
using Microsoft.Win32.SafeHandles;

public static class VhdLab {
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern SafeFileHandle CreateFile(string path, uint access, uint share, IntPtr security,
        uint disposition, uint flags, IntPtr template);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool ReadFile(SafeFileHandle file, IntPtr buffer, int length, IntPtr count, IntPtr operation);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool CancelIoEx(SafeFileHandle file, IntPtr operation);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool GetOverlappedResult(SafeFileHandle file, IntPtr operation, out int count, bool wait);

    // One outstanding unbuffered read at a time. Cancellation can lose the race
    // to normal completion. Always wait before reusing the buffer or OVERLAPPED.
    public static int CancelReads(string path) {
        const int size = 256 * 1024;
        using (var file = CreateFile(path, 0x80000000, 1, IntPtr.Zero, 3, 0x60000000, IntPtr.Zero)) {
            if (file.IsInvalid) throw new Win32Exception(Marshal.GetLastWin32Error());
            IntPtr raw = Marshal.AllocHGlobal(size + 4095);
            IntPtr op = Marshal.AllocHGlobal(Marshal.SizeOf(typeof(NativeOverlapped)));
            try {
                var buf = new IntPtr((raw.ToInt64() + 4095) & ~4095L);
                int cancelled = 0;
                for (int i = 0; i < 256; i++) {
                    Marshal.StructureToPtr(new NativeOverlapped { OffsetLow = i % 64 * size }, op, false);
                    int cancelError = 0;
                    if (!ReadFile(file, buf, size, IntPtr.Zero, op)) {
                        int error = Marshal.GetLastWin32Error();
                        if (error != 997) throw new Win32Exception(error);
                        if (!CancelIoEx(file, op)) cancelError = Marshal.GetLastWin32Error();
                    }
                    int n;
                    if (!GetOverlappedResult(file, op, out n, true)) {
                        int error = Marshal.GetLastWin32Error();
                        if (error != 995) throw new Win32Exception(error);
                        cancelled++;
                    } else if (n != size) throw new Exception("Short read");
                    if (cancelError != 0 && cancelError != 1168) throw new Win32Exception(cancelError);
                }
                return cancelled;
            } finally {
                Marshal.FreeHGlobal(op);
                Marshal.FreeHGlobal(raw);
            }
        }
    }

    [DllImport("cfgmgr32.dll", CharSet=CharSet.Unicode)]
    static extern uint CM_Locate_DevNodeW(out uint node,string id,uint flags);
    [DllImport("cfgmgr32.dll")]
    static extern uint CM_Set_DevNode_Registry_PropertyW(uint node,uint property,byte[] data,uint len,uint flags);
    public static void SetFilter(string id,string service) {
        uint node;
        if (CM_Locate_DevNodeW(out node,id,0)!=0) throw new Exception("Cannot locate instance");
        byte[] data = service.Length==0 ? null : System.Text.Encoding.Unicode.GetBytes(service+"\0\0");
        uint cr=CM_Set_DevNode_Registry_PropertyW(node,0x12,data,data==null?0:(uint)data.Length,0);
        if(cr!=0) throw new Exception("CM_Set_DevNode_Registry_PropertyW: "+cr);
    }
}
