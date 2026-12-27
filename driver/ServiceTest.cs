using System;
using System.IO;
using System.IO.Pipes;
using System.Security.Principal;
using System.Text;
using System.Threading;

// No service registration, driver, device handles or disk operations.
internal static class ServiceTest {
    const string A = "aaaa0000-0000-0000-0000-000000000001";
    const string B = "bbbb0000-0000-0000-0000-000000000002";
    const string Cache = "cccc0000-0000-0000-0000-000000000003";
    static int active;
    static bool fail, failFlush;
    static int flushes;
    sealed class Mock : IBinding {
        public Mock(Guid id) {
            if (fail && id.ToString() == B) throw new IOException("offline");
            active++;
        }
        public ulong[] Status() { return new ulong[16]; }
        public ulong[] WriteBack() { return new ulong[10]; }
        public void Flush() { if (failFlush) throw new IOException("flush failed"); flushes++; }
        public void Dispose() { if (failFlush) throw new IOException("stop failed"); active--; }
    }
    static void Assert(bool ok) { if (!ok) throw new Exception("Service assertion failed"); }
    static void Main(string[] args) {
        DepotTest.Run();
        Assert(Binding.Eligible(false, false, false, "NTFS", 0u));
        Assert(!Binding.Eligible(false, false, false, "NTFS", null));
        Assert(!Binding.Eligible(false, false, false, "NTFS", 1u));
        Assert(!Binding.Eligible(true, false, false, "NTFS", 0u));
        Assert(!Binding.Eligible(false, true, false, "NTFS", 0u));
        Assert(!Binding.Eligible(false, false, true, "NTFS", 0u));
        Assert(!Binding.Eligible(false, false, false, "exFAT", 0u));
        var id = WindowsIdentity.GetCurrent().User;
        string approved = "start 7 - " + A + ",16,0";
        using (var local = new Tasks(task => task == 7 ? new[] {approved, A} : null,
            (v, depot, ram, disk, physical, write) => {
                Assert(write == null);
                Assert(v.ToString() == A && depot == Guid.Empty && physical && ram == 16 * 1048576 && disk == 0);
                return new Mock(v);
            })) {
            Assert(local.Handle("status").Contains("\"local\":true"));
            Assert(local.Handle("start 8 - " + A + ",16,0").Contains("\"error\""));
            Assert(local.Handle(approved.Replace(A,B)).Contains("\"error\""));
            Assert(local.Handle(approved.Replace("16,0","32,0")).Contains("\"error\""));
            Assert(active == 0 && !local.Handle(approved).Contains("\"error\"") && active == 1);
            Assert(!local.Handle("stop 7").Contains("\"error\"") && active == 0);
        }
        string prefix = "start 7 " + Cache + " " + A + ",";
        using (var local = new Tasks(task => new[] {approved},
            (v, depot, ram, disk, physical, write) => {
                Assert(!physical && ram == 0 && disk == 12 * 1048576 && write[0] == 0 &&
                    write[1] == 8 * 1048576 && write[2] == 30 && write[3] == 4 && write[4] == 1 && write[5] == 64);
                return new Mock(v);
            })) {
            foreach (string invalid in new[] {"0,4,0,0,1,0,0","0,4,0,8,0,4,1","0,4,0,8,86401,4,1",
                "0,4,0,8,30,5,0","0,4,0,8,30,0,4","0,4,0,8,30","0,4,0,18446744073709551615,30,4,1"}) {
                approved = prefix + invalid + ",64";
                Assert(local.Handle(approved).Contains("\"error\"") && active == 0);
            }
            approved = prefix + "0,4,0,8,30,4,1,32";
            Assert(local.Handle(approved).Contains("\"error\"") && active == 0);
            approved = prefix + "0,4,0,8,30,4,1,64";
            Assert(local.Handle(approved.Replace("30,4","60,4")).Contains("\"error\""));
            Assert(!local.Handle(approved).Contains("\"error\"") && active == 1);
            failFlush = true;
            Assert(local.Handle("flush 7").Contains("flush failed"));
            Assert(local.Handle("stop 7").Contains("stop failed") && active == 1);
            failFlush = false;
            Assert(!local.Handle("flush 7").Contains("\"error\"") && flushes == 1);
            Assert(!local.Handle("stop 7").Contains("\"error\"") && active == 0);
        }
        var hub = new Tasks(new string[] { Cache, A, B }, (v, r, s) => new Mock(v));
        foreach (string cmd in new [] {
            "stop 1", "load driver.sys", "start 1 - C:\\,32,0", "start 1 - " + A + ",0,0",
            "start 1 - " + A + ",1,1", "start 1 - " + A + ",1,0 " + A + ",2,0",
            "start 1 - " + Cache + ",1,0", "start 1 " + B + " " + A + ",1,1",
            "start 1 - " + A + ",18446744073709551615,0", "start 1 - " + A + ",1,0,4,0,1,0,0,4"
        }) Assert(hub.Handle(cmd).Contains("\"error\"") && active == 0);
        string start = "start 1 " + Cache + " " + A + ",32,32 " + B + ",16,0";
        fail = true;
        Assert(hub.Handle(start).Contains("\"error\"") && active == 0);
        fail = false;
        Assert(!hub.Handle(start).Contains("\"error\"") && active == 2);
        Assert(hub.Handle("start 2 - " + A + ",4,0").Contains("\"error\"") && active == 2);
        Assert(!hub.Handle("stop 1").Contains("\"error\"") && active == 0);
        hub.Handle("start 1 - " + A + ",4,0");
        hub.Handle("start 2 - " + B + ",4,0");
        Assert(active == 2);
        string name = Guid.NewGuid().ToString("N");
        if (args.Length == 1 && args[0] == "--bridge") {
            using (var pipe = Host.Listen(name, id)) {
                Console.WriteLine(name);
                Host.Serve(pipe, hub);
            }
            return;
        }
        using (var pipe = Host.Listen(name, id)) {
            var thread = new Thread(() => Host.Serve(pipe, hub));
            thread.Start();
            using (var client = new NamedPipeClientStream(".", name, PipeDirection.InOut)) {
                client.Connect(2000);
                var request = Encoding.ASCII.GetBytes("status");
                client.Write(request, 0, request.Length);
                var bytes = new byte[16384];
                int n = client.Read(bytes, 0, bytes.Length);
                var text = Encoding.UTF8.GetString(bytes, 0, n);
                Assert(text.Contains(A) && text.Contains(B) && !text.Contains("\"error\""));
            }
            Assert(thread.Join(3000));
        }
        hub.Handle("stop 1");
        Assert(active == 1);
        hub.Dispose();
        Assert(active == 0);
        Console.WriteLine("Service pipe, allowlist, duplicate volume, multi-task and rollback passed");
    }
}
