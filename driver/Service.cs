// The service command line, set by the administrator, pins a local operator SID,
// an optional cache volume and the exact source volumes. No user-supplied paths.
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Globalization;
using System.IO;
using System.IO.Pipes;
using System.Linq;
using System.Management;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Principal;
using System.ServiceProcess;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;
using Microsoft.Win32.SafeHandles;

internal interface IBinding : IDisposable {
    ulong[] Status();
    ulong[] WriteBack();
    void Flush();
}

internal sealed class Binding : IBinding {
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern bool GetDiskFreeSpaceEx(string root, out ulong available, out ulong size, out ulong free);

    internal static bool Eligible(object system, object boot, object pageFile, object fs, object encryption) {
        return Equals(system, false) && Equals(boot, false) && Equals(pageFile, false)
            && Equals(fs, "NTFS") && Equals(encryption, 0u);
    }

    // Only the separately enabled data-volume build reaches this path.
    // Missing WMI providers or unknown encryption state are not an opt-in.
    static void CheckDataVolume(Guid volume) {
        string path = @"\\?\Volume{" + volume + @"}\";
        string where = " WHERE DeviceID='" + path.Replace(@"\", @"\\") + "'";
        using (var source = new ManagementObjectSearcher("SELECT * FROM Win32_Volume" + where))
        using (var encrypt = new ManagementObjectSearcher(@"root\CIMV2\Security\MicrosoftVolumeEncryption",
            "SELECT * FROM Win32_EncryptableVolume" + where))
        using (var sources = source.Get())
        using (var volumes = encrypt.Get()) {
            if (sources.Count == 1 && volumes.Count == 1) {
                using (var s = sources.Cast<ManagementObject>().Single())
                using (var v = volumes.Cast<ManagementObject>().Single()) {
                    if (Eligible(s["SystemVolume"], s["BootVolume"], s["PageFilePresent"],
                        s["FileSystem"], v["ConversionStatus"])) return;
                }
            }
            throw new IOException("Expected a non-system, non-paging, unencrypted NTFS volume");
        }
    }

    SafeFileHandle device, file;
    bool active, deferred;
    public Binding(Guid volume, Guid depot, ulong ram, ulong ssd, bool dataVolume, ulong[] write = null) {
        try {
            if (dataVolume) CheckDataVolume(volume);
            device = PrimoLabV3.Open(@"\\?\Volume{" + volume + "}", false);
            var stats = Status();
            if (stats[0] != 0 || stats[4] != 0) throw new IOException("Cache already active");
            bool persistent = false;
            if (ssd != 0) {
                var root = @"\\?\Volume{" + depot + @"}\";
                if (write == null || write[1] == 0) file = Depot.Open(volume, depot, ssd);
                persistent = file != null;
                if (!persistent) {
                    ulong available, size, free;
                    if (!GetDiskFreeSpaceEx(root, out available, out size, out free) || ssd >= available)
                        throw new IOException("Insufficient space for L2");
                    file = PrimoLabV3.Open(root + "primocche-" + Guid.NewGuid() + ".tmp", true);
                    PrimoLabV3.Resize(file, ssd);
                }
            }
            PrimoLabV3.ConfigureRead(device, file, ssd, ram, persistent, dataVolume, write);
            deferred = write != null && write[2] != 0;
            active = true;
        } catch {
            Dispose();
            throw;
        }
    }
    public ulong[] Status() {
        var s = PrimoLabV3.Status(device);
        if (s.Length != 16) throw new IOException("Driver update required");
        return s;
    }
    public ulong[] WriteBack() { return deferred ? PrimoLabV3.WriteBack(device) : null; }
    public void Flush() { if (deferred) PrimoLabV3.Flush(device); }
    public void Dispose() {
        if (active) {
            try { PrimoLabV3.Configure(device, file, 0, 0); }
            catch (Win32Exception e) {
                // After PnP removal the old handle can never reach the device again.
                // IRP_MN_REMOVE_DEVICE already tears down the driver's cache.
                if (e.NativeErrorCode != 433) throw; // ERROR_NO_SUCH_DEVICE
            }
        }
        active = false;
        if (file != null) file.Dispose();
        if (device != null) device.Dispose();
    }
}

internal sealed class Tasks : IDisposable {
    readonly HashSet<Guid> allowed = new HashSet<Guid>();
    readonly Guid depot;
    readonly Func<ulong,string[]> authorization;
    readonly Func<Guid,Guid,ulong,ulong,bool,ulong[],IBinding> bind;
    readonly Dictionary<ulong,Dictionary<Guid,IBinding>> groups =
        new Dictionary<ulong,Dictionary<Guid,IBinding>>();
    readonly JavaScriptSerializer json = new JavaScriptSerializer();

    public Tasks(string[] volumes, Func<Guid,ulong,ulong,IBinding> factory, bool dataVolume = false) {
        if (volumes.Length < 2 || volumes.Length > 17) throw new ArgumentException("Expected 1..16 targets");
        depot = volumes[0] == "-" ? Guid.Empty : Guid.ParseExact(volumes[0], "D");
        foreach (var v in volumes.Skip(1)) {
            Guid id = Guid.ParseExact(v, "D");
            if (id == Guid.Empty || id == depot || !allowed.Add(id)) throw new ArgumentException("Volume conflict");
        }
        bind = (id, cache, ram, ssd, physical, write) => factory != null ? factory(id, ram, ssd)
            : new Binding(id, cache, ram, ssd, dataVolume);
    }

    // A local installation starts empty. The elevated manager approves an exact
    // task and identifies which volumes require the stricter physical path.
    public Tasks(Func<ulong,string[]> readPlan, Func<Guid,Guid,ulong,ulong,bool,ulong[],IBinding> factory) {
        authorization = readPlan;
        bind = factory;
    }

    static ulong Number(string s) { return ulong.Parse(s, NumberStyles.None, CultureInfo.InvariantCulture); }
    void Start(ulong id, string[] fields) {
        if (fields.Length < 4 || fields.Length > 19 || groups.ContainsKey(id))
            throw new ArgumentException("Invalid or duplicate task");
        var cache = depot;
        string[] approval = null;
        if (authorization != null) {
            approval = authorization(id);
            if (approval == null || approval.Length == 0 || approval[0] != string.Join(" ",fields))
                throw new ArgumentException("Task not approved by the local administrator");
            cache = fields[2] == "-" ? Guid.Empty : Guid.ParseExact(fields[2], "D");
        }
        var plan = new Dictionary<Guid,ulong[]>();
        bool disk = false;
        foreach (var part in fields.Skip(3)) {
            var values = part.Split(',');
            if (values.Length != 3 && (approval == null || values.Length != 9))
                throw new ArgumentException("Expected approved volume with read and optional write settings");
            var key = Guid.ParseExact(values[0], "D");
            if (key == Guid.Empty || key == cache || (approval == null && !allowed.Contains(key)) ||
                groups.Values.Any(g => g.ContainsKey(key)))
                throw new ArgumentException("Unapproved or active target");
            var sizes = values.Skip(1).Select(Number).ToArray();
            for (int i = 0; i < Math.Min(4, sizes.Length); i++) sizes[i] = checked(sizes[i] * 1048576UL);
            if (sizes.Length == 8) {
                bool delayed = (sizes[2] | sizes[3]) != 0;
                if ((sizes[7] != 4 && sizes[7] != 64 && sizes[7] != 1024) ||
                    (delayed ? sizes[4] == 0 : (sizes[4] | sizes[5] | sizes[6]) != 0) || sizes[4] > 86400 ||
                    sizes[5] > 4 || sizes[6] > 3 || checked(sizes[0] + sizes[2]) > long.MaxValue)
                    throw new ArgumentException("Invalid deferred write settings");
                sizes[1] = checked(sizes[1] + sizes[3]); // the file includes both partitions
            }
            if (((sizes[0] | sizes[1]) == 0 && (sizes.Length == 2 || sizes[2] == 0)) ||
                sizes[0] > long.MaxValue || sizes[1] > long.MaxValue)
                throw new ArgumentException("Invalid tier capacity");
            disk |= sizes[1] != 0;
            plan.Add(key, sizes);
        }
        if (disk ? cache == Guid.Empty || fields[2] != cache.ToString() : fields[2] != "-")
            throw new ArgumentException("Unapproved cache volume");
        var group = new Dictionary<Guid,IBinding>();
        groups.Add(id, group);
        try {
            foreach (var p in plan) group.Add(p.Key, bind(p.Key, cache, p.Value[0], p.Value[1],
                approval != null && approval.Contains(p.Key.ToString()),
                p.Value.Length == 2 ? null : p.Value.Skip(2).ToArray()));
        } catch {
            Stop(id);
            throw;
        }
    }
    void Stop(ulong id) {
        var group = groups[id];
        Exception error = null;
        foreach (var pair in group.ToArray()) {
            try {
                pair.Value.Dispose();
                group.Remove(pair.Key);
            } catch (Exception e) { error = e; }
        }
        if (group.Count == 0) groups.Remove(id);
        if (error != null) throw error;
    }
    public string Handle(string request) {
        string error = null;
        try {
            var parts = request.Split(' ');
            if (parts[0] == "start") Start(Number(parts[1]), parts);
            else if (parts[0] == "stop" && parts.Length == 2) Stop(Number(parts[1]));
            else if (parts[0] == "flush" && parts.Length == 2) {
                foreach (var member in groups[Number(parts[1])]) {
                    try { member.Value.Flush(); }
                    catch (Exception e) { error = error ?? (member.Key + " " + e.Message); }
                }
            } else if (request != "status") throw new ArgumentException("Unknown command");
        } catch (Exception e) { error = e.Message; }
        var rows = new List<object>();
        foreach (var g in groups) foreach (var p in g.Value) {
            ulong[] counters = null, write = null;
            try { write = p.Value.WriteBack(); counters = p.Value.Status(); }
            catch (Exception e) { error = error ?? e.Message; }
            rows.Add(new { id = g.Key, volume = p.Key.ToString(), counters, write });
        }
        if (authorization != null) return error == null ? json.Serialize(new { rows, local = true })
            : json.Serialize(new { rows, error, local = true });
        return error == null ? json.Serialize(new { rows }) : json.Serialize(new { rows, error });
    }
    public void Dispose() {
        foreach (var id in groups.Keys.ToArray()) {
            try { Stop(id); } catch (Exception) { /* owner exit releases orphaned handles */ }
        }
    }
}

internal sealed class Host : ServiceBase {
    readonly SecurityIdentifier owner;
    readonly Tasks tasks;
    readonly ManualResetEvent stop = new ManualResetEvent(false);
    Thread worker;
    const string Name = "PrimoccheReadCache";
    Host(string[] args) {
        ServiceName = Name;
        CanShutdown = true;
        if (args.Length == 1 && args[0] == "--local") {
            owner = new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid, null);
            tasks = new Tasks(id => Microsoft.Win32.Registry.GetValue(
                @"HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Services\PrimoccheReadCache\Parameters",
                id.ToString(CultureInfo.InvariantCulture), null) as string[],
                (id, cache, ram, ssd, physical, write) => new Binding(id, cache, ram, ssd, physical, write));
            return;
        }
        owner = new SecurityIdentifier(args[0]);
        if (!owner.IsAccountSid()) throw new ArgumentException("Expected operator account SID");
        bool dataVolume = args[1] == "--data-volume";
        tasks = new Tasks(args.Skip(dataVolume ? 2 : 1).ToArray(), null, dataVolume);
    }
    public static NamedPipeServerStream Listen(string name, SecurityIdentifier owner) {
        var acl = new PipeSecurity();
        acl.AddAccessRule(new PipeAccessRule(new SecurityIdentifier(WellKnownSidType.NetworkSid, null),
            PipeAccessRights.FullControl, AccessControlType.Deny));
        acl.AddAccessRule(new PipeAccessRule(WindowsIdentity.GetCurrent().User,
            PipeAccessRights.FullControl, AccessControlType.Allow));
        acl.AddAccessRule(new PipeAccessRule(owner,
            PipeAccessRights.ReadWrite | PipeAccessRights.Synchronize, AccessControlType.Allow));
        return new NamedPipeServerStream(name, PipeDirection.InOut, 1, PipeTransmissionMode.Message,
            PipeOptions.Asynchronous, 2048, 16384, acl);
    }
    public static void Serve(NamedPipeServerStream pipe, Tasks tasks, WaitHandle stop = null) {
        var pending = pipe.BeginWaitForConnection(null, null);
        if (stop != null && WaitHandle.WaitAny(new[] {stop, pending.AsyncWaitHandle}) == 0) return;
        pipe.EndWaitForConnection(pending);
        try { Respond(pipe, tasks); }
        catch (IOException) { }
        catch (AggregateException) { }
    }
    static void Respond(NamedPipeServerStream pipe, Tasks tasks) {
        var data = new byte[2048];
        var read = pipe.ReadAsync(data, 0, data.Length);
        if (!read.Wait(2000) || read.Result == 0 || !pipe.IsMessageComplete) return;
        var answer = Encoding.UTF8.GetBytes(tasks.Handle(Encoding.ASCII.GetString(data, 0, read.Result)) + "\n");
        // DisconnectNamedPipe discards unread bytes. Allow the client to close after reading.
        if (pipe.WriteAsync(answer, 0, answer.Length).Wait(2000))
            pipe.ReadAsync(data, 0, 1).Wait(2000);
    }
    protected override void OnStart(string[] args) {
        var pipe = Listen(Name, owner);
        worker = new Thread(() => {
            using (tasks) {
                while (!stop.WaitOne(0)) {
                    using (pipe) Serve(pipe, tasks, stop);
                    if (stop.WaitOne(0)) break;
                    pipe = Listen(Name, owner);
                }
            }
        });
        worker.IsBackground = true;
        worker.Start();
    }
    protected override void OnStop() {
        stop.Set();
        worker.Join(15000);
    }
    protected override void OnShutdown() { OnStop(); }
    static void Main(string[] args) {
        if (args.Length == 4 && args[0] == "--provision") {
            Console.WriteLine(Depot.Provision(Guid.ParseExact(args[1], "D"), Guid.ParseExact(args[2], "D"),
                checked(ulong.Parse(args[3], CultureInfo.InvariantCulture) * 1048576UL)));
            return;
        }
        if (args.Length < 3 && !(args.Length == 1 && args[0] == "--local"))
            throw new ArgumentException("Expected --local or SID, L2 GUID or -, and source GUIDs");
        Run(new Host(args));
    }
}
