# PrimoCache-RS 1.0 · Windows 分层缓存实验

**预览版**　[GPUI 主界面](ui/README.md)支持在 Windows 测试模式中安装[后台卷缓存服务](driver/README.md#测试模式本地安装)，按任务或单卷配置读写缓存并查看实际容量、命中、回源、写入和趋势。后台任务默认写穿，可在任务或单卷上显式开启易失性延时写入。新建和修改任务使用独立窗口。文件实验同样支持逐卷配置、五种缓写模式、读写比例和九种趋势图。构建需要 Windows x64、PowerShell 7.2+、Rust MSVC 工具链、Visual Studio C++ 构建工具、Windows SDK 10.0.26100.0 及 .NET Framework 4.x。首次构建需下载依赖。

```powershell
pwsh -NoProfile -File tools/dist.ps1
.\dist\primocache-rs\primocache-rs.exe
```

[构建脚本](tools/dist.ps1)生成带管理员清单的主程序、服务和本地测试签名驱动，保留程序旁的 `data` 及其他用户文件。构建本身不会安装服务或驱动。需要后台缓存时，在“卷缓存”左下角点击“安装服务”。安装后新建任务，核对数据卷，关闭正在使用该卷的程序后启动。首次绑定会重启所选卷设备。原版 PrimoCache 驱动运行时拒绝绑定。仅限已备份的测试数据。复查后按[发布流程](dist/规则.txt)手动归档，测试 SYS 不随归档分发。

**使用边界**　后台任务默认写穿。可在任务或单卷上显式启用易失性延时写入（L1 内存/L2 文件 FIFO、五种调度、立即刷回及停止前刷回）；未刷回数据在断电、蓝屏、拔盘或服务异常退出时可能丢失，卷级断电恢复尚未实现。当前写入路径只在 Hyper-V 来宾的 NTFS 数据 VHDX 上做过压力验证，物理卷绑定尚未验收。专用文件写前日志见[虚拟掉电实测](results/journal-lab.md)，不代表后台卷缓存具备掉电保护。最新 Driver Verifier 蓝屏定位见[0xA 根因分析](results/writeback-verifier-0xA.md)。已有实验数据请先查看[旧日志迁移说明](results/recovery.md#旧日志迁移)。

**性能与兼容性**　[分盘 L2 文件热读](results/l2-physical.md)中，1 MiB 顺序和随机读相对本项目原校验路径的配对提升中位数分别为 8.6% 和 9.7%。4 KiB 没有稳定提升。未在同条件下与原版 PrimoCache 比较。[早期 Windows 11 来宾记录](results/hyper-v.md)另有双卷、验证器、热拔盘和持久化 L2 的结果。

**早期版本实测**　[F 盘实机插拔回读和异常退出](results/remount.md)、[关闭原有缓存后的顺序及随机读写对照](results/off.md)和[内存分层测速](results/layers.md)。旧版实验驱动曾在本机测试模式下加载，并在[临时 VHDX 的磁盘设备栈](results/kernel-vhd.md)验证 L1、L2、两级命中、覆盖写失效、损坏回源和重挂回读。尚未取得微软发布签名。[NTFS 实测](results/kernel-ntfs.md)已验证独立文件程序和预热后 PowerShell 读取能透明命中内核 L1。

**单独运行 `driver/build.ps1` 默认只支持虚拟盘。`tools/dist.ps1` 使用 `-DataVolume` 构建，包含受限的物理数据卷支持，目前仅在 [VHDX 上验收](results/hyper-v.md#测试模式安装和独立配置窗口)。** 频繁重读的小块有机会省去机械寻道。首次读取、一次性视频转码、备份和连续拷贝通常很难受益。若热点只有几个可以迁移的目录，直接把它们放到 SSD 是成本更低的办法。需要保持现有路径、让多个应用透明受益时，才值得开发块缓存。

| 目标 | 可行性和当前进度 |
| --- | --- |
| 用 C、D 盘缓存 F 盘，验证热点读取 | 已测试用户态文件原型。在 F 盘承载的 VHDX 上，以 D 盘为内核 L2，关闭 L1 后 1 MiB 顺序热读达到透传的 [3.95 倍](results/split.md)。 |
| 双盘分流与空闲回刷 | [文件实验](src/split.rs)支持双盘并行追加、双份提交清单、重挂恢复和回刷校验。回刷前须通过分流接口读取完整数据。 |
| 原盘原卷保留盘符，透明加速 NTFS | 已在两个 VHDX 的磁盘栈和卷栈上分别测试 NTFS 读取、覆盖失效和重挂校验。尚未绑定物理卷。 |
| 内置 SATA 与外接 USB | 共用缓存策略，分别验收掉盘与恢复。本机无内置 SATA HDD，不能把 USB 测量值套到 SATA。 |
| GPUI 管理工具 | 已实现组与卷两级列表、配置和操作、实时读写统计与命中率曲线。原文件任务保持独立，内核实验页另接临时虚拟盘。 |
| 跨重启命中、延时写入、系统盘、Server | 后台卷任务已支持默认写穿与显式易失性延时写入；卷级断电恢复尚未实现。文件实验支持定时缓写与按地址预取，单个持久实验文件支持写前日志回放。跨重启缓存、系统盘/启动卷过滤和 Server 仍待验证。 |

## 本机证据与边界

2026-12-26 在 Windows 11 x64 22631 上以 `Get-PhysicalDisk`、`Get-Disk`、`Get-Partition`、`Get-Volume` 和 `Win32_SystemDriver` 核对。以下盘符只用于描述测试环境。

| 设备 | 观测 | 本次用途 |
| --- | --- | --- |
| 磁盘 2，F | 12 TB USB，GPT，NTFS，逻辑扇区 512 B、报告物理扇区 4096 B。桥接器未报告内部介质类型。 | 慢盘临时源文件。用户确认 F 未启用 PrimoCache。 |
| 磁盘 0，D | Samsung SSD 980 1TB，NVMe，NTFS，逻辑 512 B、报告物理 16384 B | 临时缓存文件。初测时 C、D 已互相加速，复测前用户已关闭。 |
| 磁盘 1，C | WD_BLACK SN770 500GB，NVMe，启动卷和页面文件所在卷 | 代码、构建与临时缓存文件。两个 NVMe 各有一个 4 GiB 的 Unknown 分区，均未动用。 |

截图中的 512 MB L1、4 GB L2、64 KB 粒度、10 秒缓写和约 8.2% 读命中是某个任务的历史状态。不能用它推算 F 盘收益。手册中的缓存策略和内核实现细节也应区分，公开资料只确认了策略的大方向。

- 本机 `C:\Program Files\PrimoCache\drv\rxfcv.inf` 第 13、37、50 行分别声明 `Volume`、`LowerFilters` 和 `SERVICE_BOOT_START`。注册表卷类 `{71a27cdd-812a-11d0-bec7-08002be2092f}` 的 `LowerFilters` 含 `FancyCcV`，服务正在运行。这支持卷级过滤的判断，无法据此还原私有算法或断电协议。
- 本机 GUI 文件版本 4.4.1，驱动文件版本 4.4.0。系统驱动文件的签名主体显示 `CN=TestCertificate`。这不能证明它与官方发行二进制相同。目录原有的 `Primo Cache.7z` 只查看了清单和 INF 文本，未运行其中的安装程序、脚本，也未导入证书或复用二进制。
- Rust 1.101 和 MSVC 可用。标准 Windows Kits 10.0.26100.0 目录中未发现内核头文件和库。[构建脚本](driver/build.ps1)已在项目内恢复 [WDK](https://learn.microsoft.com/en-us/windows-hardware/drivers/download-the-wdk)。

## P0 初始文件实验

在项目根目录使用已安装的 Windows MSVC Rust 工具链。两个参数都是已有可写目录。更换为 SATA 测试卷目录即可重跑同一套负载。

```powershell
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
cargo test --offline
cargo run --release --offline -- F:\ D:\
```

[测试入口](src/main.rs)使用 `create_new` 独占创建 256 MiB 源文件和 2 MiB 缓存文件。文件名带进程号，拒绝覆盖，使用 [DELETE_ON_CLOSE](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew) 关闭即删。未打开裸设备、卸载卷、调整分区或暂停已有缓存。[NO_BUFFERING](https://learn.microsoft.com/en-us/windows/win32/fileio/file-buffering) 绕过 Windows 文件数据缓存，无法排除设备缓存、USB 桥、下层驱动和 D 盘现有 PrimoCache 的影响。

[缓存核心](src/cache.rs)采用固定 4 KiB 块、512 个槽位和 FIFO 淘汰。内存只保留索引和工作缓冲区。读未命中先取源数据，写入缓存成功后再发布映射。缓存读失败回源，回填失败保留源读结果。写前使对应映射失效，按源文件的写入结果返回。P0 单线程独占访问。后续版本增加了槽位校验与扩缩容失效，仍不支持外部写、部分块和持久恢复。逐块内容比对属于测试工具，不能替代生产校验。

### F 盘直读与 D 盘读缓存对照

4 KiB 随机读，队列深度 1，每轮从 256 MiB 中抽取 512 个不同块，工作集刚好能放进 2 MiB 缓存。下表为 **4 轮各次 I/O 耗时的总和**，加速比为直读耗时除以缓存耗时。包括首次取数和同步回填调用，不含造数、单独刷盘、内容比对和程序启动时间。[原始输出](benchmark.txt)包含每轮的 p50、p95、p99。

| 负载 | 每组总请求 | 原型命中率 | F 直接读 | 经 D 缓存 | 加速比 | 各轮范围 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 热点读两遍 | 4,096 | 50% | 8.859 s | 5.760 s | **1.54×** | 1.11–1.81× |
| 热点读五遍 | 10,240 | 80% | 19.585 s | 5.945 s | **3.29×** | 2.82–3.73× |

两组各自读取同样多的块，采用不重叠的伪随机地址，避免先跑的一组为后一组预热。每轮交换先后顺序。不同地址的寻道成本有差异，样本只有四轮。读五遍时，直读每轮 p95 为 9.02–10.06 ms，缓存组仍为 5.26–6.13 ms。未命中仍需要访问源盘。较早的 256 块试跑中，两遍读的累计时间近乎持平，说明工作集和设备自身的缓存会影响结论。

另有同地址检查，依次执行 `direct`、`cold`、`warm`、`direct-again`。原型冷读命中 0/2048，热读命中 2048/2048。四轮全命中合计 21.59 ms，同地址再次直读合计 2184.07 ms。这个差距只反映已经预热的小工作集。初次直读会影响后续冷读的设备状态，因此不用这组数据估计冷启动收益。未测量 SSD 实际介质读取量，也不能将差距归因于裸 NVMe。

**结论**是当前机器上高复用的小块读值得继续验证。不能推算整个 F 盘会提速相同倍数。2 MiB 热点也能放进内存，下一步必须用超过可用内存的工作集，单独验证 SSD 的边际收益。

## PrimoCache 的公开机制与开源参照

### Romex 手册确认的行为

- **命中与填充。** PrimoCache 在 Windows 驱动层按逻辑块处理请求。可单独使用 SSD 二级缓存，默认只缓存读数据。启用两级时先查内存，再查 SSD。软件会记录常读数据并优先在空闲时写入 SSD。因此，首次或一次性读取不能假设有加速。[产品概述](https://www.romexsoftware.com/zh-cn/primo-cache/overview.html) · [二级缓存](https://www.romexsoftware.com/zh-cn/primo-cache/term-l2cache.html)
- **重启与失效。** PrimoCache 把索引和数据存入专用逻辑卷，创建时格式化所选卷会清空该卷。正常关机后可复用缓存。异常关机或检测到不一致时，软件可能丢弃缓存。双系统或异机离线修改源盘可能绕过检测。建议首版每次启动重建索引，在能验证一致性后再支持跨启动复用。[管理二级存储](https://www.romexsoftware.com/zh-cn/primo-cache/instructions-manage-l2storage.html) · [二级缓存注意事项](https://www.romexsoftware.com/zh-cn/primo-cache/term-l2cache.html)
- **延时写入。** 开启后，软件可在写入 HDD 前报告成功。Romex 明确说明，断电或崩溃后，即使待写数据放在 SSD 上，也无法在重启后恢复到 HDD，丢失文件系统元数据还可能损坏文件系统。后台卷驱动现提供默认写穿的显式易失性延时写入，不实现卷级掉电恢复；见[0xA 根因分析](results/writeback-verifier-0xA.md)。[延时写入的风险](https://www.romexsoftware.com/zh-cn/primo-cache/term-defer-write.html)

### 开源实现的可复用范围

| 项目 | 可借鉴的机制 | 许可证与 Windows 适用性 |
| --- | --- | --- |
| [Linux bcache](https://docs.kernel.org/6.12/admin-guide/bcache.html) | 识别并跳过大段顺序 I/O，避免一次性扫描挤出热点数据。 | [请求处理源码](https://github.com/torvalds/linux/blob/v6.12/drivers/md/bcache/request.c)标注 GPL-2.0，依赖 Linux 块层。适合参考策略。 |
| [Linux dm-cache](https://docs.kernel.org/6.12/admin-guide/device-mapper/cache.html) | 将源设备、缓存设备和映射元数据分开管理。旁路模式要求缓存无脏块，读走源盘，写命中使对应缓存失效。 | [核心源码](https://github.com/torvalds/linux/blob/v6.12/drivers/md/dm-cache-target.c)标注 GPL-2.0-only，依赖 Linux Device Mapper。适合参考一致性设计。 |
| [Open CAS Framework](https://github.com/Open-CAS/ocf) | C 语言缓存核心。其 [Write-Invalidate 模式](https://open-cas.com/concepts/cache-configuration/)只缓存读数据，写入源盘并使缓存失效。 | [OCF 采用 BSD-3-Clause](https://github.com/Open-CAS/ocf/blob/master/LICENSE.md)。可评估移植，需自行实现 Windows 环境和 I/O 适配。[官方集成示例](https://open-cas.com/ocf/quick-start/)包括 SPDK 和 [Open CAS Linux](https://github.com/Open-CAS/open-cas-linux)，后者是 Linux 内核模块，项目采用 [BSD-3-Clause](https://github.com/Open-CAS/open-cas-linux/blob/master/LICENSE.md)。 |

**首个一致性测试**可模拟一次读未命中，暂缓旧数据回填，在相同地址完成新写入，再放行旧回填。后续读取必须得到新值。[OCF 的实现](https://github.com/Open-CAS/ocf/blob/master/src/engine/engine_wi.c)会再次检查并发 I/O 新增的映射，说明单次检查可能漏掉旧副本。

## Windows 开源路线与驱动选型

| 方案 | 核验结果 | 对本项目的意义 |
| --- | --- | --- |
| [OpenWinCache](https://github.com/openwincache/openwincache/blob/main/docs/ARCHITECTURE.md) | Rust 用户态服务通过本机 iSCSI 和 Windows 自带发起程序呈现磁盘，真实后端要求源设备离线。项目声明 [GPLv3](https://github.com/openwincache/openwincache#license)。 | 如果能接受重新呈现数据盘，可先用虚拟后端验证整套应用 I/O。不能在现有在线 F 卷旁再开一个可写入口。 |
| [BIGCache](https://github.com/XTRBIG/BIGCache) | [MIT](https://github.com/XTRBIG/BIGCache/blob/main/LICENSE)，Windows 使用 [WNBD](https://github.com/cloudbase/wnbd) 的 Storport 虚拟块设备，也要求源盘离线。 | 可研究虚拟磁盘路径，须评估驱动安装和服务中断。 |
| [WinCache](https://github.com/Antenbabby/WinCache) | 说明为磁盘下层过滤器，有[实际回填代码](https://github.com/Antenbabby/WinCache/blob/main/driver/cache.c)，但[设备匹配仍有占位实现](https://github.com/Antenbabby/WinCache/blob/main/driver/cacheflt.c)。 | 不能直接部署到真实数据盘。磁盘下层和卷下层的请求语义也不同。 |

上述项目只做文档与源码核查，未运行或移植。若目标是**已挂载卷直接受益，数据仍留在原盘**，优先验证 [Windows 存储过滤器](https://learn.microsoft.com/en-us/windows-hardware/drivers/storage/storage-filter-drivers)。若目标可以放宽为应用访问新虚拟盘，先用 OpenWinCache 的虚拟后端做对照，可减少自研驱动工作。文件系统筛选器适合按文件选择策略，覆盖范围与卷块缓存不同。

### 推荐的最小架构

- **数据路径**由 WDK C 驱动负责，已采用 [WDM 实验驱动](driver/primocche.c) 直接验证 IRP 透传与完成逻辑。Rust 用于行为模型、CLI 和 GUI，Windows 服务沿用已有 C# 控制接口。[微软 windows-drivers-rs](https://github.com/microsoft/windows-drivers-rs) 仍提示不推荐生产使用。若坚持全 Rust 内核，先独立验证 WDK 绑定、IRQL、取消和释放路径。
- **控制路径**由普通权限 GPUI 经受限命名管道访问 Windows 服务。服务校验权限和卷关系，再通过受限 IOCTL 配置驱动。数据读写不等待界面或服务回复。退出 GUI 后任务继续，控制面失联时禁止新配置。
- **源卷与缓存卷**通过卷标识及[物理磁盘区间](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ni-winioctl-ioctl_volume_get_volume_disk_extents)确认。首版只允许单磁盘基础 NTFS 数据卷，拒绝同一物理盘、循环依赖、多区间卷、系统卷、分页卷、加密卷和已有第三方缓存叠加。缓存端使用不同磁盘上的独占普通文件，允许系统卷作为缓存位置，绕开自身过滤，避免递归和文件系统锁反转。
- **一致性**以源盘为唯一真值。并发版在写入或 TRIM 前标记所有重叠块不可命中，推进代次，写操作完成前禁止重新发布。旧读回填时再次校验代次、槽位和介质身份。部分写使整块失效。缓存出错回源，源盘丢失立即停止服务该卷，禁止仅凭缓存继续读。保留原有 Flush、FUA 和错误语义。
- **覆盖边界**需检查修改数据的 IOCTL、卷锁定、快照回滚、原始盘写入与 [BypassIO](https://learn.microsoft.com/en-us/windows-hardware/drivers/storage/bypassio)。无法可靠观测所有写入时，必须限制支持范围或采用独占虚拟盘路线。无法证明一致性时丢弃全部映射。
- **容量估算**按每槽 32 B 元数据估算，64 GiB 的 L2 在 4 KiB 粒度下仅索引就约 512 MiB，64 KiB 时约 32 MiB，尚未计锁、哈希空位和队列。大块也可能把 4 KiB 热读放大为 64 KiB 回填。应按缓存容量分配索引，比较 4、16、64 KiB，避免按整块 12 TB 预分配。

## 实施顺序与验收

以下是建议的开发门槛，数值为立项目标。最早的停止条件是驱动无法完整观察数据变更，或真实工作负载几乎没有重复读取。

| 阶段 | 交付物 | 进入下一阶段的条件 |
| --- | --- | --- |
| 0 · 调研和隔离原型，已完成 | 公开资料、文件级 FIFO、F→D 对照、5 项测试 | 独占与自动清理、冷热和淘汰、覆盖写、缓存短读、源读失败均通过。 |
| 1 · 驱动最小闭环 | 无现有缓存驱动的快照虚拟机，两个可丢弃 VHDX。先纯透传和计数，再在单个测试卷上启用读缓存，CLI 查看和停用 | 比较未装、仅透传、启用三组。随机读写与参考镜像逐块一致，取消、卸载和重启无挂起。[Driver Verifier](https://learn.microsoft.com/en-us/windows-hardware/drivers/devtest/driver-verifier) 仅在测试机运行。 |
| 2 · 故障与兼容 | 并发写入、短读、重叠部分写、TRIM、Flush、睡眠、恢复、拔盘和回滚测试 | 至少百万次混合操作零错读。旧回填不得覆盖新写。缓存盘移除安全回源，源盘移除停止命中。无法证明介质未变时冷启动。 |
| 3 · 加速验证 | SATA 和 USB 各一台实机，独立未加速的 SSD。以 [DiskSpd](https://github.com/microsoft/diskspd) 对测试文件压测，配合 ETW 和真实项目加载回放 | 每项至少 5 轮，记录 IOPS、p95/p99、CPU、内存、HDD 读字节和 SSD 写字节。建议热读 p95 降低至少 50%，顺序读吞吐损失不超过 5%，目标应用耗时降低至少 20%。 |
| 4 · GPUI 管理端 | 卷拓扑、任务向导、暂停、恢复、清缓存、删除及统计 | 与 CLI 同一快照，误选物理盘、服务断开、掉盘重连和权限不足都能正确拒绝或恢复。 |
| 5 · 扩展与发行 | 独立评估多卷、持久 L2、L1、写模式、签名和安装回滚 | 每项独立故障测试。按目标 Windows 版本规划 [HLK、WHCP 和签名](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/driver-signing-offerings)及[账户要求](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-reqs)。不将测试签名作为交付方案。 |

**两类源盘分开验收。** SATA 先验证 512e、4Kn、队列深度 1/8/32、休眠唤醒和设备重置。USB 另测 UASP 与传统大容量存储、桥接器更换、意外拔出、同盘符换盘及重插。按[微软的意外移除流程](https://learn.microsoft.com/en-us/windows-hardware/drivers/kernel/handling-an-irp-mn-surprise-removal-request)收敛在途请求。USB 首版禁止跨插拔复用缓存，无法可靠识别时要求重新绑定。两类设备均测空缓存、热点小于缓存、热点大于缓存、1 MiB 顺序扫描和读写混合。

### 分区、模式和 GUI

- **分区管理**先提供磁盘 → 分区 → 卷 → 缓存任务的映射，显示容量、扇区、文件系统、盘符、用途和不可选原因。只选择已有源卷、缓存目录和文件容量。调整任务只改变缓存文件大小。删除任务只释放缓存资源，不提供划分或格式化分区功能。
- **优先模式**为停用透传、SSD 只读与写入失效、顺序扫描旁路。后续比较二次访问才准入、L1 内存加 L2 SSD、写穿更新缓存和正常关机后恢复。任何无法确认源盘一致性的恢复都清空索引。
- **延时写入**已作为测试卷的显式选项接入，默认写穿。当前实现为易失性 FIFO，支持五种调度、立即刷回、Flush 和停止前排空；不包含卷级日志或掉电重放，断电、崩溃或拔盘可能丢失未刷回数据甚至损坏文件系统。后续仍需验收卷级恢复协议、内存压力下的分页 I/O 排队行为和 PnP/移除并发；不得把实验包当作生产缓存。
- **界面**使用 [GPUI](https://github.com/zed-industries/gpui) 的 Windows 原生支持，锁定匹配的 `gpui` 与 `gpui_platform` 版本。任务列表展示命中请求与字节比例、源盘实际读取、SSD 回填量、延迟及降级原因。详情页分开显示读命中和写流量。暂停后有写入时继续失效或整批丢弃映射。启动前重查卷身份，断连不显示为激活。

**下一步**是在可回滚环境中验证取消、在途移除、休眠和旁路写，排查 L2 延迟及大块顺序写波动。当前结果不支持生产盘部署。
