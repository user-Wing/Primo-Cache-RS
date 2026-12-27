using System;
using System.IO;
using System.Security.AccessControl;

// No registry, service or volume access. Mirror BY_HANDLE_FILE_INFORMATION.
internal static class DepotTest {
    static void Reject(Action action) {
        try { action(); }
        catch (InvalidDataException) { return; }
        throw new Exception("Invalid persistent cache accepted");
    }

    public static void Run() {
        var acl = new FileSecurity();
        acl.SetSecurityDescriptorSddlForm("O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)");
        Depot.CheckAcl(acl);
        acl.SetSecurityDescriptorSddlForm("O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;WD)");
        Reject(() => Depot.CheckAcl(acl));
        var key = new RegistrySecurity();
        key.SetSecurityDescriptorSddlForm("O:BAD:P(A;;KA;;;SY)(A;;KA;;;BA)");
        Depot.CheckAcl(key);
        key.SetSecurityDescriptorSddlForm("O:BAD:(A;;KA;;;SY)(A;;KA;;;BA)");
        Reject(() => Depot.CheckAcl(key));
        Guid source = Guid.NewGuid(), cache = Guid.NewGuid(), token = Guid.NewGuid();
        const ulong size = 5UL << 30;
        uint[] info = { 0x20, 10, 11, 0, 0, 0, 0, 123, 1, 1U << 30, 1, 55, 66 };
        string record = Depot.Record(source, cache, size, token, info);
        if (Depot.Token(source, cache, size, record) != token)
            throw new Exception("Persistent cache identity rejected");
        Reject(() => Depot.Token(source, cache, size, null));
        Reject(() => Depot.Token(source, cache, size, record.Replace(token.ToString("N"), @"..\other")));
        Reject(() => Depot.Token(Guid.NewGuid(), cache, size, record));
        Reject(() => Depot.Token(source, Guid.NewGuid(), size, record));
        Reject(() => Depot.Token(source, cache, size + 4096, record));
        Reject(() => Depot.Record(source, source, size, token, info));
        foreach (int i in new [] {1, 2, 7, 8, 9, 10, 11, 12}) {
            uint[] changed = (uint[])info.Clone();
            changed[i]++;
            Reject(() => Depot.Verify(source, cache, size, token, changed, record));
        }
        info[5]++; // Writes may change last-write time.
        Depot.Verify(source, cache, size, token, info, record);
        foreach (uint flags in new uint[] {0x10, 0x400}) {
            info[0] = flags;
            Reject(() => Depot.Record(source, cache, size, token, info));
        }
        Console.WriteLine("Persistent L2 ACLs, records, file identities, sizes and unsafe names passed");
    }
}
