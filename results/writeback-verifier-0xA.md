# 卷级写缓存与 Driver Verifier 0xA 调查

日期：2026-12-27。来宾：`DESKTOP-C8EEFCI`，Windows 11 专业工作站版 Insider Preview `10.0.29728.1002`；Hyper-V 来宾 `Primocache-RS-Test-Win11`（4 GiB 内存、8 vCPU）。测试盘为三块 256 MiB VHDX：E `Primo-one`（`aa3f1b5f-7551-41ca-a032-3fb4253e6a49`）、F `Primo-two`（`81d2823f-c849-40c2-ac5c-2e2790ca05de`）、G `Primo-tier`（`2d450b96-e72b-4048-9d06-18060a147922`）。

## 结论

**0xA 的直接故障点在 Windows 验证器，而不是 `primocche.sys` 的写缓存队列。**

2026-12-27 14:23 的 `0x0000000A` 不是“栈里没出现本驱动”就简单排除本驱动；本次用匹配的内核 PDB 和驱动私有 PDB 对转储做了指令级检查：

1. 崩溃指令是 `nt!VfBeforeCallDriver+0x6b` 的 `cmp qword ptr [rax+8], 0`，此时 `rax=4`，等价于读取地址 `0xC`，IRQL=2。
2. 触发调用的是 `CLASSPNP!SubmitTransferPacket` 向 `\Driver\storvsc` 提交传输 IRP；该传输 IRP（``ffffdeea`e2c39410``）的 `AllocationFlags=0x84`，`Tail.Overlay.IrpExtension`（`IRP+0xC8`）为 `4`。
3. 同一个函数 `CLASSPNP!SubmitTransferPacket` 在 `+0x17a` 调用 `nt!IoPropagateIrpExtensionEx`。反汇编显示该函数对“源 IRP 只有泛型扩展（`TypesAllocated=0x0004`）”走内联优化：目标 IRP 的 `AllocationFlags |= 0x80`，源扩展的 4 字节泛型数据直接写入目标 IRP 的 `Tail.Overlay.IrpExtension` 字段（`+0xC8`），不再分配外部扩展结构。因此 `0x84`/`4` 是合法的内联扩展表示，不是野值。
4. 源 IRP（``ffffdeea`e2b93620``）的文件对象是系统 `\pagefile.sys`。`!fileobj` 显示 `No Intermediate Buffering`；源 IRP 带真实扩展指针 ``ffffdeea`e2b93a08``，内容为 `TypesAllocated=0x0004`、`GenericExtension=0x04` 和有效的 `VerifierContext`。这是一次系统页文件页写入，由内存管理器的异步页写入路径发出，不是写缓存向源卷下传的写 IRP。
5. `nt!VfBeforeCallDriver` 在解引用 `IRP+0xC8` 前没有检查 `AllocationFlags` 的 `0x80` 内联位；同内核的 `IopIrpHasExtensionType`、`IoGetGenericIrpExtension` 都有该检查（比较 `IRP+0x47` 的符号位）。验证器把内联数据 `4` 当成外部 `_IOP_IRP_EXTENSION *`，读取 `[4+8]` 时页故障。

因此，这是一条 **Windows 11 Insider 10.0.29728.1002 中 Driver Verifier I/O Verification 对 CLASSPNP 内联泛型 IRP 扩展的缺陷**：CLASSPNP 按系统约定产生内联扩展，验证器的 `VfBeforeCallDriver` 没有按同一约定处理。`PrimoccheReadFilter.sys` 不在该传输路径上；它既不创建该传输 IRP，也不调用 `IoSetGenericIrpExtension`、`IoPropagateIrpExtensionEx` 或修改 `AllocationFlags`/`IrpExtension`。

测试用的最终构建（与来宾安装文件和 `dist/primocache-rs` 一致）：

| 文件 | SHA-256 |
| --- | --- |
| `primocche-test.sys` / `primocche.sys` | `743C5C72886BF56BF906F5AD1D72F88ABFA17A0AC8C269BB4CCB8EF640F94289` |
| `PrimoccheReadCache.exe` | `4B2FEF17D0F2D1052EF50E7FC0BFA66E5F1C712B2FF880943723A9B675895075` |
| `primocache-rs.exe` | `D67DC31C3084166C59E34E49E03B346CBB233DBFD061E2F3F0C68721FE9C8336` |

转储（来宾 `C:\Windows\MEMORY.DMP`、`C:\Windows\Minidump\122726-2750-01.dmp`）已取回 `target/wbcd7459/dumps/`：`MEMORY.DMP` 为 562,853,595 字节，SHA-256 `88193149B52FF9C3C659B1992F1EBF45725C8CADD7BA1AF3847A53821CC976C5`；minidump 为 1,598,756 字节，SHA-256 `D7A5A5444F9B0F49DE1A487661E4D96D860178EDE4FD3FE33342D050EF9B73C9`。匹配的 PDB 和反汇编记录也在该目录。由于 `target/` 不纳入版本库，这里只保留文字证据。

## 关键反汇编与对象

```
kn 50（使用匹配 ntkrnlmp.pdb、CLASSPNP.pdb）：
#00 nt!KeBugCheckEx
#01 nt!KiBugCheckDispatch+0x7d
#02 nt!KiPageFaultDispatchTrap+0x178
#03 nt!VfBeforeCallDriver+0x6b
#04 nt!IovCallDriver+0x1cb
#05 nt!IofCallDriver+0x28
#06 CLASSPNP!SubmitTransferPacket+0x26f

.bugcheck
0x0000000A:
  0x000000000000000c  0x0000000000000002  0x0000000000000000  fffff804`da063e8b

nt!VfBeforeCallDriver+0x5f..0x8b:
  mov  rax, qword ptr [rdi+0C8h]   ; Irp->Tail.Overlay.IrpExtension
  test rax, rax
  je   ...
  cmp  qword ptr [rax+8], 0        ; rax=4 -> 读取地址 0xC，IRQL 2
```

`dt nt!_IRP` 对 ``ffffdeea`e2c39410``：

```
+0x008 MdlAddress       : 0xffffdeea`dce8d608
+0x010 Flags            : 0
+0x047 AllocationFlags  : 0x84
+0x0b8 CurrentStackLocation : 0xffffdeea`e2c39570
+0x0c8 Tail.Overlay.IrpExtension : 0x00000000`00000004
```

`!irp` 对 ``ffffdeea`e2c39410``（`1`）的结尾直接打印 `Irp Extension present at 0x000004`。`!fileobj` 对 ``ffffdeea`df529be0`` 显示 `\pagefile.sys`，访问权限为 `Read Write SharedWrite`，标志含 `No Intermediate Buffering`。`!devobj` 对 ``ffffdeeadec909050`` 显示目标设备属于 `\Driver\storvsc`。

`IoPropagateIrpExtensionEx` 的内联分支（反汇编摘要）：

```
; rcx=源 IRP, rdx=目标 IRP；源扩展 TypesAllocated 含 0x0004
mov  rsi, [rcx+0C8h]             ; 源扩展
test rsi, rsi
je   return
...
test dil, 1
je   ...
test byte ptr [rax+2], 4         ; 泛型扩展
jne  inline_copy
...
inline_copy:                       ; 目标尚无外部扩展
or   byte ptr [rbp+47h], 80h      ; 标记内联扩展
lea  rcx, [rbp+0C4h]
mov  eax, dword ptr [rsi+4]       ; 源 GenericExtension = 4
mov  dword ptr [rcx+4], eax       ; 写到目标 IRP+0xC8
```

## 写缓存代码审查

独立静态审查覆盖 `driver/primocche.c`、`driver/write_back.h`、`driver/write_queue.h`、`driver/tiers.h` 和读路径，结论一致：

- 写路径只把 IRP 链接到自己的 `Pending` 列表（`Tail.Overlay.ListEntry`），不会改写 `Tail.Overlay.IrpExtension` 或 `AllocationFlags`；
- `Finish` 只写 `IoStatus`；`Pass` 只复制栈位置、设置自己的完成例程并调用下层；`LowerWrite` 新建的无扩展 IRP 是本驱动写回线程用来写**源卷**的，不是被 CLASSPNP 拆分、带页文件扩展的 IRP；
- 没有发现导致这次栈的双重完成、双重转发或提前释放路径。本次崩溃发生时没有并发移除/停止，`stresswb` 处于正常读写阶段。

同一次审查另发现以下**不解释本次 0xA、但不应忽略**的问题，列入下面的残余风险：

1. `QueueRequest` 会把分页读放进写线程队列；若下层存储栈又依赖该分页读才能完成排空，理论上有递归阻塞风险。当前测试未复现，但这是写缓存设计需要继续验证的边界。
2. `SyncWriter(removed=TRUE)` 在移除路径直接置 `Quit`，不尝试排空尚未写回的 FIFO；符合易失性语义时是丢数据，但应作为明确限制而不是“安全停止”。正常停止路径会排空并验证 `accepted==drained`。
3. 既有读路径的 `ReadWorker` 在回调返回前清除 `lane->Busy`，理论上允许同一 `IO_WORKITEM` 在旧回调结束前被再次排队。这是本次写缓存之前就存在的风险，未在验证器测试中触发。
4. 移除期间 remove lock、跨线程完成和 PnP 并发的顺序仍需独立压测；本次只验证了“无在途 I/O 时停止 → 卸载 → 重挂”。

## 复测记录

### 压力与验证器

| 时间 | 验证器/配置 | 负载 | 结果 |
| --- | --- | --- | --- |
| 14:23:23 | 动态 `verifier /dif 1 2 4 5 6 8 9 12 18 /now`，标志 `0x001209bb` | 最终二进制首次 `stresswb` | **0xA**，转储见上；约 19 秒后蓝屏 |
| 14:35–14:36 | 开机标准验证器 oneboot，`0x001209bb` | `stresswb` ×3 | 3 轮通过 |
| 14:58–14:59 | 开机标准验证器 oneboot | `stresswb` ×1 | 1 轮通过 |
| 16:14 | 重启后动态 `/dif`，`0x001209bb`（含 I/O Verification） | `run` + `stresswb` ×1 | 通过 |
| 16:33–16:36 | 同上，`0x001209bb` | `stresswb` 连续轮次 | 第 1–5 轮通过；第 6 轮因 E 盘仅剩 9 MB、测试文件创建报 `StorageFull` 中止（非驱动错误） |
| 16:38–16:40 | 同上，`0x001209bb` | 清理测试文件后 `stresswb` ×4 | 4 轮通过 |
| 16:44–16:46 | 动态 `/dif 1 2 4 6 8 9 12 18 /now`，**不含** I/O Verification，标志 `0x001209ab` | `stresswb` ×4 | 4 轮通过 |

最终二进制 `stresswb` 共 **18 轮通过、1 次 0xA**（另有 1 轮因测试卷空间耗尽在造数阶段中止）。每轮 `stresswb` 都校验 4 写者 × 16,384 次覆盖、49,152 次读后校验、同块 1,024 次竞争、1,024 字节跨页写，并核对 E/F 两卷 `accepted==drained` 且无写入错误。0xA 在 14:23 出现一次后，未能在 10 轮含 I/O Verification 的动态验证器压力中再次触发。

另外做过的定向系统负载（均未再次触发 0xA，也未观察到挂起）：

- 未启用写缓存的懒写入/缓冲写循环 38 轮；
- 内存映射文件写 + `FlushViewOfFile` 约 800 轮；
- 2.3 GB 级内存压力和页文件增长尝试（因来宾 commit 限制提前中止，后改用受控压力）；
- 保持写缓存任务运行，同时在 E/F 并发 `ntfs.exe stress` 直接写和缓冲写/页回写压力：E `accepted=drained=63,561,728 B`，F `accepted=drained=59,731,968 B`（含 L2 写入 59,731,968 B），FIFO 在 0–16 KiB 间波动，最终 flush/stop 干净。

### 其他回归

| 测试 | 结果 |
| --- | --- |
| `wb`（模式 1/3、FUA、写穿、Flush、停止、停止后回读、服务进程异常退出与重绑） | 通过；E/F `wbtest.bin` 哈希 `50FAF6…` / `3DACDF…`；两卷只读 CHKDSK 无问题 |
| 卸载 VHDX → 重挂 → 校验 | 通过；`source.bin`、`wbtest.bin` 哈希不变，两卷只读 CHKDSK 无问题 |
| `driver/check.ps1` | 通过；1,000,000 次范围模型、1,000,000 次交错模型、L2 FNV/CRC32C、WAL 中断点均通过 |
| `driver/service-build.ps1`（含 `ServiceTest.exe`） | 通过；持久 L2 ACL、管道、白名单、重复卷、多任务回滚通过 |
| `cargo test --offline`（根工程） | 通过：库 11、主程序 10、durability 4、split 7，共 32 通过 |
| `cargo test` UI（清掉旧测试产物后重建） | 27 通过、2 ignored、0 失败；`offline_service_bridge --ignored` 单独运行 1 通过 |

UI 测试第一次运行时使用了 `target/ui` 中由更早源码编译的旧测试可执行文件（测试列表包含当前源码中不存在的 `write_preview`，并报告了已不存在的行号）；清理 `primocche-ui` 产物后重建即通过。上述结果是重建后的结果，不是放宽测试得到的。

## 仍未完成或不能下结论的部分

1. **未在脱离 `primocche.sys` 的干净来宾中复现同一 0xA。** 现有证据是带符号转储、指令级路径和被打印出的对象图，足以把机制定位到 `VfBeforeCallDriver` 对 CLASSPNP 内联扩展的处理；但还需在干净系统上找到稳定的页写触发条件，或在修复后的 Windows 版本上验证该问题消失。
2. **I/O Verification 之外的其他验证器项**在 `0x001209ab` 配置下通过 4 轮；含 I/O Verification 的配置下最终二进制另有 14 轮通过（10 轮本次 + 4 轮上一轮开机标准验证器）。本次没有再次出现蓝屏。
3. **真实物理卷未验收。** `-DataVolume` 驱动路径（USB/SATA/NVMe 基本 GPT 数据分区）只有编译和既有 VM 检查，没有在物理盘上绑定；所有写入压力都在 Hyper-V VHDX 上的 NTFS 卷完成。
4. **卷级掉电恢复不存在。** 后台写缓存是易失性 FIFO：断电、蓝屏、拔盘或服务异常退出可能丢失已确认但未回刷的数据，且可能损坏文件系统。专用文件的 WAL/双盘实验不能外推为卷级保护。
5. **分页 I/O / 移除并发尚未完成专项修复和验收。** 参见上面审查列出的风险。当前测试覆盖了正常停止、服务进程退出后重绑、VHDX 重挂和无任务时卸载，但没有覆盖“有脏队列时 surprise remove/disable”、分页读与写回互相等待的最坏时序，以及系统盘/启动卷过滤。
6. **L2 写数据不持久化**；持久化 L2 仅用于读数据。系统重启后不会恢复未刷回的写记录。

## 建议的使用与验证顺序

- 仅把当前构建用于**已备份的测试数据卷**，并保持默认写穿。确认要在测试机体验延时写时，再对可丢弃/已备份的测试卷显式开启，并假定随时可能丢失未刷回数据。
- 在这台 Insider 来宾上复测驱动时，若要避免干扰，可用不含 I/O Verification 的验证器设置（`0x001209ab`），但要记录这一限制；更应在受支持的 Windows 版本上恢复完整验证器重新跑。
- 暂不建议把启用延时写的卷用于保存唯一副本、生产数据、系统/启动卷或包含关键内存映射文件的卷；在实体机上大规模验收前，先在一台可回滚实体机上完成 `-DataVolume` 的绑定、掉盘、停止/卸载和断电恢复边界测试。
- 本次调查中的 0xA 不应作为“写缓存已被证明稳定”的依据，也不应单独当作“写缓存有 bug”的证据。它可以明确归因到上述 Windows 验证器路径；写缓存自身剩余风险已在上面单列。

测试结束后，来宾已恢复到测试前检查点并移除测试差分盘、测试服务、驱动和验证器设置；原始日志、转储、符号和修复用到的调试器子集保留在宿主机 `target/wbcd7459/`，不纳入版本库。
