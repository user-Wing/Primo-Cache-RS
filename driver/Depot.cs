using System;
using System.ComponentModel;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Principal;
using Microsoft.Win32;
using Microsoft.Win32.SafeHandles;

// The administrator creates the file out of band. Open never creates or resizes it.
public static class Depot {
    const string Root = @"SOFTWARE\PrimoccheReadCache\Depot\";
    const string FileAcl = "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)";
    const string KeyAcl = "O:BAD:P(A;;KA;;;SY)(A;;KA;;;BA)";

    [StructLayout(LayoutKind.Sequential)]
    sealed class Security : IDisposable {
        public int Length = Marshal.SizeOf(typeof(Security));
        public IntPtr Descriptor;
        public int Inherit = 0;
        public Security(string sddl) {
            var sd = new RawSecurityDescriptor(sddl);
            byte[] raw = new byte[sd.BinaryLength];
            sd.GetBinaryForm(raw, 0);
            Descriptor = Marshal.AllocHGlobal(raw.Length);
            Marshal.Copy(raw, 0, Descriptor, raw.Length);
        }
        public void Dispose() { Marshal.FreeHGlobal(Descriptor); }
    }

    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern SafeFileHandle CreateFile(string path, uint access, uint share,
        Security security, uint disposition, uint flags, IntPtr template);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool GetFileInformationByHandle(SafeFileHandle file, [Out] uint[] info);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool FlushFileBuffers(SafeFileHandle file);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool SetFileInformationByHandle(SafeFileHandle file, uint kind, ref byte value, uint size);
    [DllImport("advapi32.dll", CharSet=CharSet.Unicode)]
    static extern int RegCreateKeyEx(SafeRegistryHandle root, string path, int reserved,
        string cls, uint options, uint access, Security security, out SafeRegistryHandle handle, out int disposition);

    internal static void CheckAcl(ObjectSecurity security) {
        string expected = security is FileSecurity ? FileAcl : KeyAcl;
        var acl = new RawSecurityDescriptor(security.GetSecurityDescriptorBinaryForm(), 0);
        acl.SetFlags(acl.ControlFlags & ~ControlFlags.DiscretionaryAclAutoInherited);
        if (acl.GetSddlForm(AccessControlSections.Owner | AccessControlSections.Access) != expected)
            throw new InvalidDataException("Expected a protected SYSTEM and Administrators ACL");
    }

    static string Name(Guid token) { return "primocche-" + token.ToString("N") + ".l2"; }
    static string Prefix(Guid source, Guid cache, ulong bytes) {
        if (source == Guid.Empty || cache == Guid.Empty || source == cache ||
                bytes == 0 || bytes > long.MaxValue || bytes % 4096 != 0)
            throw new InvalidDataException("Invalid persistent cache volume or size");
        return "1|" + source + "|" + cache + "|" + bytes.ToString("X16", CultureInfo.InvariantCulture) + "|";
    }

    internal static string Record(Guid source, Guid cache, ulong bytes, Guid token, uint[] info) {
        if ((info[0] & 0x410) != 0 || (info[1] | info[2]) == 0 || info[7] == 0 ||
                info[10] != 1 || (info[11] | info[12]) == 0 ||
                ((ulong)info[8] << 32 | info[9]) != bytes)
            throw new InvalidDataException("Expected a single-link regular cache file of the exact size");
        return Prefix(source, cache, bytes) + Name(token) + "|" + string.Format(CultureInfo.InvariantCulture,
            "{0:X8}|{1:X8}{2:X8}|{3:X8}{4:X8}", info[7], info[11], info[12], info[2], info[1]);
    }

    internal static Guid Token(Guid source, Guid cache, ulong bytes, string record) {
        string prefix = Prefix(source, cache, bytes) + "primocche-";
        Guid token;
        if (record == null || !record.StartsWith(prefix, StringComparison.Ordinal) ||
                record.Length < prefix.Length + 32 ||
                !Guid.TryParseExact(record.Substring(prefix.Length, 32), "N", out token) ||
                !record.StartsWith(prefix + token.ToString("N") + ".l2|", StringComparison.Ordinal))
            throw new InvalidDataException("Invalid persistent cache registration");
        return token;
    }

    internal static void Verify(Guid source, Guid cache, ulong bytes, Guid token, uint[] info, string record) {
        if (Record(source, cache, bytes, token, info) != record)
            throw new InvalidDataException("Persistent cache identity changed");
    }

    static uint[] Info(SafeFileHandle file) {
        // Borrow the handle without transferring ownership to the stream.
        using (var view = new FileStream(new SafeFileHandle(file.DangerousGetHandle(), false), FileAccess.ReadWrite))
            CheckAcl(view.GetAccessControl());
        var info = new uint[13];
        if (!GetFileInformationByHandle(file, info)) throw new Win32Exception(Marshal.GetLastWin32Error());
        return info;
    }

    static SafeFileHandle Handle(Guid cache, Guid token, Security security) {
        // No intermediate directories. OPEN_REPARSE_POINT | NO_BUFFERING.
        string path = @"\\?\Volume{" + cache + @"}\" + Name(token);
        var file = CreateFile(path, security == null ? 0xc0000000u : 0xc0010000u, 0,
            security, security == null ? 3u : 1u, 0x20200000, IntPtr.Zero);
        if (file.IsInvalid) throw new Win32Exception(Marshal.GetLastWin32Error());
        return file;
    }

    public static SafeFileHandle Open(Guid source, Guid cache, ulong bytes) {
        using (var key = Registry.LocalMachine.OpenSubKey(Root + source)) {
            if (key == null) return null;
            CheckAcl(key.GetAccessControl());
            if (key.GetValueKind("File") != RegistryValueKind.String)
                throw new InvalidDataException("Unexpected persistent cache registration type");
            var record = key.GetValue("File", null, RegistryValueOptions.DoNotExpandEnvironmentNames) as string;
            Guid token = Token(source, cache, bytes, record);
            var file = Handle(cache, token, null);
            try {
                Verify(source, cache, bytes, token, Info(file), record);
                return file;
            } catch {
                file.Dispose();
                throw;
            }
        }
    }

    public static string Provision(Guid source, Guid cache, ulong bytes) {
        using (var user = WindowsIdentity.GetCurrent())
            if (!user.IsSystem && !new WindowsPrincipal(user).IsInRole(WindowsBuiltInRole.Administrator))
                throw new UnauthorizedAccessException("Provisioning requires an administrator");
        Prefix(source, cache, bytes);
        Guid token = Guid.NewGuid();
        using (var acl = new Security(FileAcl))
        using (var file = Handle(cache, token, acl)) {
            try {
                PrimoLabV3.Resize(file, bytes);
                if (!FlushFileBuffers(file)) throw new Win32Exception(Marshal.GetLastWin32Error());
                string record = Record(source, cache, bytes, token, Info(file));
                using (var security = new Security(KeyAcl)) {
                    SafeRegistryHandle handle;
                    int disposition;
                    int error = RegCreateKeyEx(Registry.LocalMachine.Handle, Root + source, 0,
                        null, 0, 0xf003f, security, out handle, out disposition);
                    if (error != 0) throw new Win32Exception(error);
                    using (var key = RegistryKey.FromHandle(handle)) {
                        if (disposition != 1) throw new IOException("Source already provisioned");
                        CheckAcl(key.GetAccessControl());
                        key.SetValue("File", record, RegistryValueKind.String);
                        key.Flush();
                    }
                }
            } catch {
                byte delete = 1;
                SetFileInformationByHandle(file, 4, ref delete, 1);
                throw;
            }
        }
        return Name(token);
    }
}
