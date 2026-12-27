# P1 / P2 · Windows x64 卷过滤驱动实验

**验证边界**　[早期 NTFS 内核实测](../results/kernel-ntfs.md)覆盖单个临时 VHDX 的磁盘实例。[Hyper-V 来宾实测](../results/hyper-v.md)覆盖两个临时 VHDX 的磁盘和卷实例、后台服务、持久化只读 L2、设备移除、重启与一次虚拟掉电。另有[专用文件日志与三轮虚拟掉电](../results/journal-lab.md)。物理卷路径仅通过编译检查，尚未取得发布签名。

## 构建与离线验证

在仓库根目录使用普通 PowerShell。需要 VS C++ x64 构建工具和 Windows SDK 10.0.26100.0。若缺内核组件，脚本从 Microsoft 官方 NuGet 包恢复 10.0.26100.6584 的头文件、库、InfVerif 和 Inf2Cat，在 `target/wdk` 内校验 SHA-512 并解包。

```powershell
powershell.exe -NoProfile -File driver\build.ps1
powershell.exe -NoProfile -File driver\check.ps1
pwsh -NoProfile -File driver\service-build.ps1
cargo test --locked --offline --manifest-path ui/Cargo.toml --target-dir target/ui offline_service_bridge -- --ignored
```

- 构建产物位于 `target/driver`，包含 SYS、PDB 和 INF。INF 只声明按需启动的原始服务，无全局卷过滤注册，也不自动绑定设备。构建目录保留未签名产物，签名脚本单独生成测试包。
- 检查脚本验证映像架构、入口和内核导入，解析控制和实验脚本并编译其共用的 C# 代码。随后以用户态程序运行 [coherence_test.c](coherence_test.c)，复用驱动的 [coherence.h](coherence.h)。
- 两组各 100 万次的确定性模拟分别检查整份失效和按范围失效。范围模型包含 249949 次写入场景。另检查持久化候选数据不匹配、共享预算、设备冲突和注销。这是单线程状态模型，不能验证真实并发、IRQL、磁盘断电、IRP 生命周期或 PnP 时序。
- MSVC 单独执行 `/analyze` 时给出两条 `C6014`，涉及 `AddDevice` 分配的设备对象和工作项。成功路径把它们留给设备实例，代码在 `IRP_MN_REMOVE_DEVICE` 中释放。最终驱动在 Driver Verifier 下完成两次加载与卸载，静态告警仍保留。

## 测试模式本地安装

1. 在普通 PowerShell 7 中运行 `pwsh -NoProfile -File tools/dist.ps1`。脚本编译服务和 `-DataVolume` 版驱动，生成本地测试签名，将两个 SHA-256 嵌入主程序。只在可信目录中使用匹配的程序、服务和 `primocche-test.sys`。签名私钥在构建后删除，不导入信任证书。
2. 在已开启测试签名的 Windows x64 测试系统启动 `dist/primocache-rs/primocache-rs.exe`。主程序需要管理员权限。在“后台读缓存”左下角点击“安装服务”，确认后程序执行内嵌的[安装脚本](setup.ps1)，核对当前内核签名策略和文件哈希。已有同名服务或文件不匹配时停止。安装不会改变启动策略。
3. 安装将后台程序复制到 `Program Files\PrimoCache-RS`，注册为自动启动的 LocalSystem 服务 `PrimoccheReadCache`。驱动位于 `System32\drivers\PrimoccheReadFilter.sys`，按需启动。服务初始没有活动任务。主程序自动连接，手动点击“连接服务”也可重查。
4. 新建任务时选择已备份的测试数据卷，建议先使用 128 MiB L1。驱动内存总预算为物理内存的 1/16，包含元数据和每卷工作缓冲区。首次启动前请关闭所有占用目标卷的程序。确认后会重启所选卷的 PnP 设备，可能短暂中断访问。只临时设置该实例的 UpperFilters，随后移除此属性。不会注册全局过滤器。若卷重启丢失盘符，则在核对磁盘、分区和卷标识后补回原盘符，不能覆盖现有盘符。
5. 本地模式 `--local` 只接受本机管理员和 SYSTEM 访问管道。管理员预检所有目标卷，将任务号、卷 GUID、读容量和物理卷标记写入服务的 `Parameters` 子项。服务逐项匹配授权请求，物理卷另由服务和驱动再次核验。更换配置需要停止并重新启动任务。退出界面不会停止后台任务，系统或服务重启后需要手动启动任务。
6. 卸载前停止所有后台任务。驱动仍绑定时先正常重启 Windows，再直接点击“卸载服务”。更新时应先卸载旧服务，再用当前构建安装。卸载保留程序旁的 `data`。

**测试限制**　仅允许文件支持的虚拟盘和受限的 USB、SATA、NVMe 基本 GPT 数据盘。拒绝系统盘、启动盘、分页卷、无法确认加密状态的物理源卷、同盘 L2 和已有实例过滤器。原版 FancyCcV 驱动正在运行时拒绝启动本地任务。仅在 Windows 11 测试来宾的两块 NTFS 数据 VHDX 和一块 L2 VHDX 上验证安装、读缓存和易失性读写缓存；物理盘绑定尚未实测。切勿在生产卷试用。

## 后台卷缓存服务

[构建脚本](service-build.ps1)使用系统自带的 .NET Framework x64 编译器，生成 `target/driver/PrimoccheReadCache.exe` 和模拟设备测试程序。离线命令不注册服务、不创建持久化缓存，也不加载驱动。Rust 跨进程测试只连接本次子进程生成的随机管道。

手动部署仍支持使用固定白名单。服务名为 `PrimoccheReadCache`，按 LocalSystem 运行。服务进程参数依次为获准操作的本地用户 SID、可选的 `--data-volume`、缓存卷 GUID（不用 L2 时为 `-`）和 1 到 16 个目标卷 GUID。GUID 使用带连字符、不带花括号的格式。仅管理员可设置这些参数，服务程序应位于普通用户不可写的目录。服务不绑定设备，必须已有可达的同版过滤驱动。禁止把本项目注册为全局过滤器。

- GPUI 在“卷缓存”页连接服务并按整组启动或停止。旧任务应先保存以绑定卷 GUID。管道处理查询、启动、停止和立即刷回。服务运行期间关闭 GPUI 不结束任务，重启服务后需重新启动任务。一个任务启动失败时撤销已生效的部分，撤销失败的卷保留在列表供重试。读/写容量按 MiB 分配到各卷，每个设备独立持有缓存。默认写穿；显式启用延时写入后，符合条件的对齐写先复制到私有 L1 内存或 L2 文件，再由该卷写线程回刷源盘。文件实验中的缓写、预取、暂停和冻结不改变后台任务。
- L2 默认在指定缓存卷根目录创建独占临时文件。可选持久化由管理员单独调用 `PrimoccheReadCache.exe --provision <源卷GUID> <缓存卷GUID> <该卷L2容量MiB>`。该操作会新建专用文件并在 `HKLM\SOFTWARE\PrimoccheReadCache\Depot\<源卷GUID>` 登记，未在本机执行。请勿在生产设备上试用。仅无登记时使用临时文件。已登记但身份、ACL、容量不匹配时拒绝启动，登记中断留下缺值的键也需要先核实。
- 持久化文件保留读数据，重启后重建内存索引。首次回填从源盘取得数据，逐字节比较旧槽位。相同则省去 SSD 写入，计入“已核对并复用”，不同时重写。整个过程不把上次会话的映射直接当作有效命中。核对出错时停用 L2。此模式不能保护缓写数据。
- 默认驱动只允许文件支持的虚拟盘。实验数据卷构建需额外传入 `driver/build.ps1 -DataVolume`，产物隔离在 `target/driver-data`，默认签名脚本不会选它。还需要服务进程显式启用 `--data-volume`。服务检查 NTFS、系统卷、启动卷、页面文件和加密状态，信息不足时拒绝。驱动只接受 LocalSystem 发起的专用配置请求，要求 USB、SATA 或 NVMe 上单区段、无特殊属性的 GPT 基本数据分区。该路径仅编译检查，尚未证明卷栈能响应所有查询或完整观察旁路写入。

### 写缓存与 Driver Verifier 0xA

后台驱动在测试卷上支持逐卷 L1 内存和 L2 文件写缓存。写穿是默认值，延时写必须显式开启；写线程按每卷独立的 FIFO 回刷，支持原始、智能、空闲、缓冲、均衡五种调度，块粒度 4 KiB、64 KiB 或 1 MiB，以及立即刷回和停止前排空。L2 写数据不持久化，卷级断电回放未实现。断电、蓝屏、拔盘或服务异常退出时，已确认但未回刷的数据可能丢失；不要把生产数据或唯一副本放在启用延时写的卷上。

2026-12-27 的 `0x0000000A` 蓝屏经带符号转储定位在 `nt!VfBeforeCallDriver+0x6b`：CLASSPNP 为一次系统 `\pagefile.sys` 写创建传输 IRP，在 `CLASSPNP!SubmitTransferPacket` 中调用 `IoPropagateIrpExtensionEx`，把源 IRP 的泛型扩展内联到传输 IRP（`AllocationFlags=0x84`，`Tail.Overlay.IrpExtension=4`），随后验证器把内联值当指针解引用。RS 驱动不在崩溃栈中，传输 IRP 由 CLASSPNP 创建且不经过本驱动；写缓存代码不读写 `IrpExtension` 或 `AllocationFlags`。该路径属于 Windows 11 Insider 10.0.29728.1002 的 Driver Verifier I/O Verification 缺陷，其他构建或配置仍需独立验证。完整证据、已跑回归和未覆盖边界见[写缓存 Verifier 0xA 报告](../results/writeback-verifier-0xA.md)。

在该 Insider 构建上用验证器复测时，I/O Verification 规则类（标志位 `0x10`）可能触发上述系统缺陷，不能据此把蓝屏归因于写缓存。驱动自身的并发/内存检查可以暂时移除该规则类，但必须在测试报告中注明；在受支持的 Windows 版本上应恢复完整验证器再跑。

## 本地测试签名

先运行上面的构建和离线检查。用普通用户执行以下命令。

```powershell
powershell.exe -NoProfile -NonInteractive -File driver\sign-test.ps1
```

[脚本](sign-test.ps1)使用 SDK 的 SignTool、WDK 的 Inf2Cat 以及当前用户的临时代码签名证书。它会把 SYS 和 INF 复制到新的 `target/driver-test/<时间>/package`，先对 SYS 嵌入 SHA-256 签名，再用 Inf2Cat 生成 CAT，最后签署 CAT。生成目录时指定的 `10_NI_X64` 和 `10_GE_X64` 只用于检查包格式，不能证明真机兼容性。签署后再改动 INF 或 SYS 必须重新打包签名。

每次运行创建独立的 30 天测试证书，无时间戳。只导出公钥证书 `primocche-test.cer`，结束时删除本次创建的证书及不可导出私钥。重新执行会改变签名证书。脚本不更改系统信任、启动项、服务或设备绑定。

本次在 Windows 11 x64 22631 上验证了两个签名的签名值和证书指纹，并用 SignTool 的 SHA-256 目录查找确认 SYS 和 INF 均包含在 CAT 中。各修改一个字节的副本均无法匹配目录。未安装根信任时 `signtool verify /pa` 报不受信任的根证书，不能据此宣称已通过 Windows 默认信任验证。

- 通过 `bcdedit /enum "{current}"` 看到 `testsigning Yes` 只说明启动配置。更改后需重启才作用于运行内核。测试模式下内核映像仍需有签名。PnP 安装的证书信任与内核的测试模式分别检查。如需要在隔离测试环境安装，应先核对本次公钥指纹，按微软文档配置该环境的受信任根和受信任发布者，测试后撤销。不要向普通用户分发测试证书。
- 现有 INF 只声明按需服务。单独启动服务不会触发设备绑定，且可能留下无法通过服务管理器停止的 PnP 驱动。测试应由 PnP 管理设备的启动及移除。本机试验用专用脚本设置并恢复单个虚拟磁盘实例的过滤器属性。交互控制器仍要求虚拟机，内核缓存仅允许文件支持的虚拟设备。
- 本机处于测试模式期间，内核对测试签名的接受范围会扩大。完成实验后可在管理员终端执行 `bcdedit /set testsigning off`，并在方便时重启生效。

## 对外发布

1. 由可完成组织验证的发布方注册 Microsoft Windows Hardware Developer Program。Partner Center 硬件账户需关联有效的 EV 代码签名证书。EV 用于证明发布者身份及提交，最终交付使用微软签回的包。
2. 小范围测试可评估 Attestation Signing，微软将其定位为测试用途，无需 HLK，不能通过 Windows Update 面向零售用户发布。正式产品按目标系统版本与架构运行对应 HLK 测试，提交 WHCP 认证。每次变更重新验证最终包。
3. 在未启用测试模式的干净系统上验证签回包，检查默认安全策略、Secure Boot、内存完整性、全新安装、升级、卸载、回滚、睡眠、拔盘和并发覆盖写。按已验证的系统版本、设备接口和卷类型声明支持范围。明确拒绝未支持设备，保留不加载过滤器的恢复路径。

[微软测试模式说明](https://learn.microsoft.com/windows-hardware/drivers/install/the-testsigning-boot-configuration-option) · [测试签名步骤](https://learn.microsoft.com/windows-hardware/drivers/install/test-signing-driver-packages) · [注册硬件计划](https://learn.microsoft.com/windows-hardware/drivers/dashboard/hardware-program-register) · [证书要求](https://learn.microsoft.com/windows-hardware/drivers/dashboard/code-signing-reqs) · [签名选项](https://learn.microsoft.com/windows-hardware/drivers/dashboard/driver-signing-offerings) · [HLK](https://learn.microsoft.com/windows-hardware/test/hlk/)

## 本机 NTFS 隔离测试

仅在已启用测试签名的本机实验环境运行。需要 PowerShell 7.2 以上、Hyper-V 的 VHD 命令、项目位于 C 盘及本地 NVMe D 盘。先在普通终端编译文件探针和界面。

```powershell
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
rustc --edition 2024 -D warnings -O tools\ntfs.rs -o target\ntfs.exe
cargo build --locked --offline --manifest-path ui/Cargo.toml --target-dir target/ui
```

以下命令仅适用于本次已核对的本地签名包。在项目根目录的管理员 PowerShell 7 运行。新构建须重新核验 SYS 来源、签名和哈希并更新两项参数。

```powershell
.\driver\vhd-test.ps1 -Package 20261227-091527-927 -Sha 980D0FF6FC12CE603EB1372E6E96CAABA69A71B7AF3512D67916F5F935D386A4 -Quick -LiveSeconds 300
```

- [脚本](vhd-test.ps1)不接受目标磁盘参数。它创建 256 MiB 临时 VHDX，核验实例并仅重启该设备，建立临时 NTFS 分区。缓存盘分离测试只移除新建的第二块 VHDX。脚本结束会移除两块盘、服务及驱动副本。正常测试请等待脚本返回，不要中途结束宿主进程。
- 使用 `-Rounds 3` 替换 `-Quick -LiveSeconds 300` 执行三轮完整读写测试和故障验证。快速测试随后的交互期间，可用普通权限启动 `target\ui\debug\primocche-ui.exe`，点击底栏“内核实验”。结束或超时后会回收虚拟盘。请勿把个人文件存入该卷。
- 替换为 `-OnF -Rounds 3` 可在本机 12 TB USB NTFS 的 F 盘上创建临时 VHDX，比较透传与 D 盘 32 MiB 文件 L2 的热读速度。L1 关闭，过滤器只绑定虚拟磁盘。支持 SSE4.2 的处理器使用硬件 CRC32C 校验，其他处理器沿用 FNV。[新旧版本对照](../results/split.md)包含重挂校验结果。
- 交互期间如需测量单一模式，可将下例的盘符替换为内核面板显示的临时卷，先执行 `target\ntfs.exe bench E:\source.bin 64 1 sequential 32` 预热，再运行 `Get-FileHash E:\source.bin`。计数为整盘累计，Windows 本身也会访问该盘。

## 分流写入断连测试

[断连脚本](replug.ps1)独立测试 Rust 文件原型，无需加载驱动。先在普通终端执行 `cargo build --release --locked --offline --example split`。再在管理员 PowerShell 7 中运行以下命令。

```powershell
.\driver\replug.ps1
.\driver\replug.ps1 -DuringDrain
```

每个命令依次测试目标盘、缓存盘分离。前者在追加期间触发，后者在回刷期间触发。每次仅操作 C、D 上新建的两块 256 MiB VHDX。重挂后逐批验证已确认数据，完成回刷后独立读取目标文件并再次比对。Windows 分离虚拟盘时可能刷盘，无法据此证明突然断电安全。[断连实测和恢复条件](../results/split.md)

## 实现取舍

[primocche.c](primocche.c) 采用 WDM 直接处理 IRP。常规试验只允许 `BusTypeFileBackedVirtual`。来宾控制程序额外检查虚拟机、非系统目标盘、不同磁盘和目录重解析点。宿主机的 C、D、F 不作为驱动测试目标。

- 同一驱动实例支持多个目标设备，拒绝同盘、同一磁盘上的第二个目标、源盘与任一活跃 L2 盘交叉及未知拓扑。不同源可在同一非目标盘各自持有独占文件。此检查不跨不同驱动副本，无法识别多层虚拟磁盘背后的宿主卷依赖。
- 每 4 KiB 的 L1 数据占 4112 B，每 4 KiB 的 L2 文件需要 24 B 索引。每设备另计四个 1 MiB 私有缓冲区，持久化模式再加 1 MiB。全部设备合计不得超过物理内存的 1/16。预算未计 MDL、池管理等开销，申请失败会撤销配置。
- 直接 I/O、单 MDL、4 KiB 对齐、长度 4 KiB 到 1 MiB、IRQL 不高于 APC_LEVEL 的读可以同步命中 L1。先验证整个请求范围的槽位和代次，再复制数据并复核代次。分页读未命中时直接下传。
- 非分页未命中最多四个工作项并发回源，各持有私有缓冲区。只有第一个工作项读写 L2，合并连续槽位访问，按块校验。命中会回填 L1。校验错误回源，文件读写错误或短传输让该会话停用 L2，需重新配置恢复。并发时无法获得共享访问或所有工作项忙则旁路，L1 填充遇到读竞争时跳过。
- 默认写穿时，普通写按 4 KiB 块使重叠范围失效，部分写也覆盖整个相交块。超过 1 MiB、非对齐、范围不明、FUA、分页或无法取得共享访问的写先排空已确认写再下传；设备控制（含 TRIM）、文件系统控制、PnP 和电源操作也会先排空并保守失效。显式启用写缓存后，符合条件的对齐写由每卷写线程复制到私有 L1/L2 FIFO 后提前完成；读取、Flush 和不满足条件的写会先排空已确认的脏写，正常停止也会等待排空。异常移除可能丢失尚未刷回的数据，写数据只存在易失性内存或 L2 文件中，未实现卷级掉电恢复。写缓存使用 4 KiB 内部校验和可配置的 4 KiB/64 KiB/1 MiB 失效块粒度。
- 变更容量需要先停用、调整文件长度、再启用。控制请求与当前读互斥，忙时短暂重试。正常退出主动停用。控制进程异常退出后，下一次符合条件的读、控制请求或设备移除才回收资源。
- 当前仍有同步 I/O 长时间阻塞、底层设备挂起时取消不及时、过滤栈旁路写、虚拟磁盘后端递归和跨卷锁依赖等风险。测试中应把 VHDX 的宿主文件放在与缓存不同的卷。不要将过滤器注册到所有卷。

## Hyper-V 来宾复测

[guest-test.ps1](guest-test.ps1)用于带检查点的专用 Hyper-V 来宾。每个动作在新的 Windows PowerShell 5.1 管理员会话中执行，使用相同的登录账户、实验目录和已签名 SYS 哈希。脚本不设置启动策略、不启用验证器，也不操作虚拟电源。

在构建机上按前文生成默认测试签名 SYS 和服务，再编译两个不依赖额外 VC 运行库的探针。

```powershell
rustc --edition=2024 -O -C target-feature=+crt-static tools/ntfs.rs -o target/ntfs.exe
cargo rustc --locked --offline --release --example power -- -C target-feature=+crt-static
```

在来宾的 `C:\Program Files` 下新建仅管理员可写的 `PrimoccheLab-<8至16位字母数字>` 目录。复制并核对默认签名包中的 `primocche.sys`、`target/driver/PrimoccheReadCache.exe`、`driver/PrimoLab.cs`、`driver/VhdLab.cs`、`target/ntfs.exe` 和 `target/release/examples/power.exe`。宿主机可使用 PowerShell Direct 调用下列命令，变量依次指向已确认的 VM 标识、来宾凭据、实验目录和签名后 SYS 的 SHA-256。

```powershell
Invoke-Command -VMId $vmId -Credential $credential -FilePath .\driver\guest-test.ps1 -ArgumentList $root,'probe',$sha -ErrorAction Stop
```

1. 确认 `probe` 返回 `TestSigning=True` 后，依次调用 `mount`、`baseline`。脚本在实验目录内创建三个全新 VHDX，仅初始化经核对的 RAW 虚拟盘。磁盘与卷绑定分别使用 `bind` 和 `pnptest`，一次只选其一。
2. 依次调用 `verify`、`svc`、`run`、`stress`、`overlap`、`io`，覆盖控制路径、多卷、并发、部分写、取消、ReTrim 和内存上限。需要持久化时首次调用 `provision`，以后用 `reopen`。仅在本轮可销毁的 L2 文件上用 `stale` 清零内容并核对回源。
3. `bench` 测四种读模式。`drop` 终止测试服务进程并重启，`fault` 分离缓存盘，`detach` 分离第二个源盘并检查停止任务。切换绑定前先 `cycle` 停服务并卸盘，再 `replug` 重挂校验。可以用 `powercheck` 查看验证器和驱动状态。
4. 可选掉电实验需在两卷均已绑定、服务无活动任务时另行运行 `arm`。保留 PowerShell Direct 会话，在宿主机记录 ACK 与本次目录后缀对应的 ARMED 行。写入进程最多等待 120 秒。仅对已获准中断的测试机执行掉电，重启后先 `replug` 再 `recover`，不得在恢复前还原快照、重建日志或重新造数。
5. 收尾时在 `cycle`、`replug` 后调用 `report` 核对只读 CHKDSK，再用 `cleanup` 移除本轮服务、驱动、登记和测试盘。核实后清理独立的实验目录。若中途失败，保留检查点和现场以便排查。

### 专用文件写入日志

仅在上述可销毁来宾的磁盘实例上测试。单独构建和签名，使用本次签名后的 SYS 替代默认包里的 SYS。把额外生成的 `WalProbe.exe` 与 `power.exe` 一起复制到来宾实验目录。

```powershell
powershell.exe -NoProfile -File driver\build.ps1 -JournalLab
powershell.exe -NoProfile -File driver\sign-test.ps1 -JournalLab
& "$env:windir\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /warnaserror+ /platform:x64 /out:target\WalProbe.exe driver\WalProbe.cs driver\PrimoLab.cs
```

- `-JournalLab` 与 `-DataVolume` 互斥。仅前者提供 `0x22e41c` 显式文件日志操作。默认驱动和后台服务不使用该接口。所有版本都可通过 `0x22e418` 查询设备累计的写请求、写透标志、完整写、短写、写失败、Flush 请求、成功和失败共 8 个计数。原服务的 16 项计数接口保持不变。
- 按上文运行到 `bind`，保持源盘无活动服务任务。调用 `wal` 验证创建、覆盖、写透、脏页读取、重复回刷及独立文件回读。切勿在 `pnptest` 的卷实例上调用。默认生成随机测试编号，显式指定时第四个参数取 1 至 99999999 的未使用整数。
- [虚拟掉电复测](../results/journal-lab.md)使用相同参数顺序。以新的编号执行 `random`，待宿主记录两个 ACK 和匹配的 ARMED 行后，仅在已授权的来宾上模拟掉电。写入探针最多运行 45 秒。重启后先 `replug` 和 `bind`，再以同一编号执行 `replay`。探针重开原文件核对确认过的写入。此实验与前文的 `arm` / `recover` 操作不同。

## 交互控制器和后续验收

1. 在有检查点、无其他缓存驱动的 Windows 测试来宾里，准备可销毁的独立数据 VHDX，使用已签名的实验驱动包，仅绑定该测试卷设备实例。服务声明本身不会绑定。先比较无驱动、只透传的 I/O 和结果，再开启缓存。
2. 绑定完成后，在来宾管理员 PowerShell 中依次验证以下三种模式，每次退出后再启动下一项。X 必须是来宾内附加的文件支持虚拟数据盘，使用 L2 时缓存目录需已存在。确认 IOCTL 能穿过实际文件系统、回源数据正确，并且命中计数随重复读增长。

   ```powershell
   .\driver\control.ps1 -Volume X: -L1MiB 32 -L2MiB 0
   .\driver\control.ps1 -Volume X: -CacheDirectory C:\Lab -L2MiB 64
   .\driver\control.ps1 -Volume X: -CacheDirectory C:\Lab -L1MiB 32 -L2MiB 2048
   ```

   输入 `status` 查看两级容量和分层命中、未命中、旁路累计计数。输入 `16 128` 调整为 16 MiB L1 和 128 MiB L2，`32 0` 仅保留 L1，`0 64` 仅保留 L2。单个正整数只调整 L2，`0` 停用两级，`quit` 退出。未指定目录的会话不能启用 L2。配置请求含 3 个 64 位字段，统计返回 16 个 64 位字段，兼容返回前 6、7 或 14 项。新增的字节计数依次为请求读、L1 读、L2 读、旁路、请求写、下层完成写、L2 回填。最后两项为持久化标志和核对复用字节数。请求计数从设备启动累计，复用计数在停用时重置。
3. 在测试文件上对比覆盖写、部分写、TRIM、Flush、并发读写、容量变化与进程异常退出，核对参考镜像。测试缓存 I/O 失败后仍从源盘正确读取，源盘移除后不能继续命中。重连后不得复用旧索引。
4. 仅在可回滚的来宾中验证 Driver Verifier、取消、睡眠、重启和异常断电。记录蓝屏、死锁、长尾和错读情况。上述条件未满足前，不扩展到真实 USB 或 SATA 数据卷。
