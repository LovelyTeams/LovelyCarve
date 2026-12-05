# ext2/3/4

ext2/3/4 由纯 Rust 的 vendored `ext4-view` 加应用层取证适配器读取，没有引入 libfsext 的 C 代码、DLL、运行时依赖或 LGPL 链接。磁盘分区和 LVM 逻辑卷中的 ext 卷使用相同的节点 ID、IPC、预览、导出、搜索与快照流程。

本文以 [libyal/libfsext](https://github.com/libyal/libfsext/tree/48d3d73911a69ef0fc100ed190d8398d1200f08d) 提交 `48d3d73911a69ef0fc100ed190d8398d1200f08d`（2026-10-12 核对）为参照，覆盖 README、公开头文件、超级块、组描述符、inode、目录、块映射、extent、属性和数据流实现及相应测试。这是源码与格式契约的对照，没有编译运行 libfsext，不等于两个实现在真实镜像上做过逐文件比对。

## 能力矩阵

“读者 API”表示后端可以调用，不代表桌面属性面板已经展示该字段。libfsext 一列来自其 README，具体边界以固定提交的实现为准。

| 能力 | libfsext | LovelyCarve |
| --- | --- | --- |
| ext2 / ext3 / ext4 只读访问 | 支持 | 支持；ext2、ext3 与 4 KiB 块样本有回归 |
| 原始 ext2 revision 0 | 支持 | 静态 revision 固定使用 128 字节 inode |
| 没有 FILETYPE 的旧目录格式 | 支持 | 16 位名称长度，从目标 inode 取类型 |
| FILETYPE 为 UNKNOWN 的目录项 | 可按 inode 取类型 | 从目标 inode 取类型；非法类型报错 |
| 根目录、inode 编号、路径查找 | 支持 | 稳定的 inode ID，可按路径或编号访问 |
| 原始名称、UTF-8 / UTF-16 | C/Python API 提供转换 | 保留原始字节名称；Rust 字符串无需 C 的 wide API |
| 硬链接 | 目录项与 inode 关联 | 目录项分别投影；`Metadata::links` 给出链接数 |
| 快速、数据块符号链接 | 支持 | 支持；`read_link_inode` |
| 内联文件的前 60 字节 | 声明支持 | 支持，`File` 保留完整的 resident payload |
| 内联文件的 `system.data` 后续部分 | 数据流有内联分段处理 | 拼接、EOF 校验、跨边界 seek / read |
| 内联目录 | 固定提交读取 `i_block`，最多 60 字节 | 枚举 `i_block[4..60]` 与 xattr 两段并重建 `.` / `..`，每段独立校验记录边界 |
| 内联符号链接 | 按 inode / 流结构处理 | `read_link_inode` 使用完整内联内容 |
| inode 内扩展属性 | 支持 | 带边界检查的读者，保留二进制值并展开命名空间 |
| 外部属性块 | 支持 | 检查 magic、块数、值范围及 metadata CRC32C |
| EA-inode 属性值 | 支持，部分校验字段 TODO | 检查 feature、目标编号、EA 标记及长度，读取普通块 / extent；禁止递归内联 EA 引用 |
| 属性按名称查找、值范围读取 | 独立对象 API | `extended_attributes` 返回属性数组，可按名称和值切片访问；单值上限 64 KiB |
| 属性自身的物理 extent 查询 | 独立对象 API | 未提供；属性 API 返回值字节，不返回 EA 存储布局 |
| direct / single / double / triple indirect | 支持 | 全部层级；合并连续块，空指针跳过整个子树 |
| extent 树、64 位物理块 | 支持 | 支持；校验容量、深度递减、非零长度与偏移乘加 |
| 空洞与尾部空洞 | 支持 | 完整、范围与流式读取共享同一逻辑片计划 |
| unwritten extent | extent 标志参与数据流 | 读零，不列入正文物理 runs |
| 已初始化的 32768-block extent | 有长度处理 | 正确处理 `ee_len == 0x8000`，只有更大的值表示 unwritten |
| 文件 extent / 内容区间 | 公开 extent / seek API | 完整的间接块 runs；范围读取不分配从文件头到 offset 的前缀 |
| 64 KiB 目录记录长度 | 格式处理 | `0` / `0xffff` 解释为整块长度；拒绝超过 64 KiB 的块 |
| `meta_bg` | 支持 | 按 descriptor block 和 `s_first_meta_bg` 定位，覆盖 sparse / sparse_super2 |
| `flex_bg` / 64-bit / checksum seed | 支持 | 支持，使用 descriptor 中真实的 inode table 地址 |
| MMP / large_dir | 固定提交的特性白名单有边界 | 只读打开；MMP 不涉及写入协调，large_dir 沿用现有遍历与 htree |
| casefold 卷的原始名称 | 特性白名单接受 | 可枚举并按原始名称查找；不实现 Unicode casefold 等价查找 |
| atime / mtime / ctime / crtime | 支持 | 带符号秒 + epoch 位 + 纳秒；按 `i_extra_isize` 判断字段是否存在；crtime 投影为 `Mactb.birth` |
| dtime | 支持 | 保留原始值并提供 deletion time；孤儿链复用的值不能直接当作删除事实 |
| mode / UID / GID / links / device | 公开 API | `Metadata` 提供完整字段与 device major/minor；应用层 RawInode 含 UID/GID |
| UUID / label | 支持 | 支持 |
| 版本、feature masks、inode slots、块计数、挂载路径与时间 | 支持 | `VolumeInfo`、`Ext4Volume::volume_info`；非 64 位卷忽略计数高位 |
| 超级块 / inode / extent / 目录 CRC32C | 实现中存在校验与 TODO | 支持，另校验外部 xattr CRC32C 与损坏的 htree count 边界 |
| 旧 GDT CRC16 | 实现有 CRC16 处理 | 支持；跳过 checksum 字段本身，不按 CRC32C 的方式补零 |
| 内部 journal | 与文件结构关联 | [没有正常卸载的卷](#没有正常卸载的卷)按 JBD / JBD2 的恢复规则只读回放，支持所有日志格式；历史块解析读完整个日志，只取已提交的事务；CLI `journal` 分页列出历史块 |
| 外部 journal 设备 / 跨设备回放 | 接受相关特性，但不等于回放能力 | 不支持外部设备；独立的 journal-device 格式明确拒绝 |
| ext v1、压缩、fscrypt 解密 | README 明确不支持 | 不支持；加密正文读取明确报错，不把密文当明文 |
| 删除项 / 孤儿扫描 | 没有独立完整的恢复契约 | 目录 slack 恢复候选，加上[日志中的删除项](#日志中的删除项)，日志找回的已删除目录可以展开；不提供孤儿扫描 |
| abort / IO 抽象 / mount 工具 | C/BFIO、工具层 | 使用 DiskImage、TaskManager、Dokan 和 CLI，不复制 C 的生命周期与诊断控制 API |

## 校验与边界

缺少分区表的镜像可从[签名恢复](README.md#缺失分区表)进入读者。候选卷复用主超级块解析器确定卷长，目录浏览时继续验证块组和日志。

内联内容必须有 inode 内的 `system.data`，不能把缺失的尾部补零当作完整文件。属性条目和值不能越界或覆盖属性表。EA-inode 单个属性值上限为 Linux 的 64 KiB，保留原始二进制值；名称沿用 lossy 显示语义。inode 与外部属性块的校验和会被验证，但 EA 值 hash、条目 hash 与引用计数的一致性尚未审计。

应用层 extent 和间接块正文使用同一个 `DataPiece` 计划：真实空洞和 unwritten 区间读零，已分配范围越过分区 / LVM 边界或来源短读时失败。目录 slack 扫描使用完整的间接块 runs；内联 inode 没有外部正文 runs，不能把内容字节解释为块指针。

raw inode / extent 取证辅助路径与正常读者的严格 checksum 路径不同，损坏的元数据不会被“修复”成可信证据。UID / GID / device / xattr / 卷历史字段目前只在读者和卷 API 中提供，`FsStat` 与桌面属性面板尚未展示。

## 没有正常卸载的卷

断电或崩溃后取得的卷，超级块带有「需要恢复」标志：最近的修改已经写进 jbd2 日志，但还没有写到原位置。打开这样的卷时，程序按内核挂载时的恢复规则在内存中回放日志，列表、属性、文件内容与搜索都以回放后的状态为准，镜像本身不改动。

- 从日志超级块的 `s_start` 开始逐个读事务，到日志区末尾后回到开头继续。遇到事务号不连续、控制块校验和不符或没有提交块的事务为止：写到一半的事务不用。
- 撤销记录（revoke）使一个块在同一事务与更早事务中的副本都不回放。这样的块已经释放，可能属于别的文件，而那个文件的数据不在日志里。
- 一个块有多个副本时取最新的。日志带块校验和（checksum v2 / v3）而副本损坏时，改用前一个副本或原位置的内容，并在程序日志中警告。
- 任何块都可以由日志中的版本代替：超级块与组描述符（在线扩容后断电时，新增的块组只在日志里）、inode 表、目录、extent 树与间接块，以及长符号链接的目标、大的属性值和 `data=journal` 模式下的文件数据。读取文件内容的各条路径使用同一份映射；文件的数据 runs 在这种情况下指向日志中的块。
- 支持 JBD（ext3）与 JBD2 日志，32 / 64 位块号，没有校验和、每个事务一个校验和（`journal_checksum`）以及 checksum v2 / v3 的格式。启用快速提交（fast commit）的卷只回放完整的事务，不用快速提交区中的记录，因此可能缺少断电前最后几秒内用 `fsync` 写下的修改。
- 日志超级块损坏、含有未知特性，或镜像在日志处截断时，卷照常打开，按原位置的内容显示，并在程序日志中警告。孤儿 inode 不清理。

回放会应用断电前的删除。这些文件仍作为删除项列出，见下一节。

## 日志中的删除项

Linux 5.14 起，ext4 删除文件时会把目录项连同名字一起清零，目录块的 slack 里不再有删除的文件名。jbd2 日志按事务记下被修改的元数据块，日志绕回覆盖之前，其中仍有目录块和 inode 表块的旧副本。列目录时，程序从这些副本里找回删除项：

- 日志只扫描一次，结果在检材会话中按卷保留。只取已提交的事务：描述块、数据块、撤销块与提交块必须首尾相接且事务号一致；没有提交块的事务（写到一半）不用，它跳过的块会重新检查，其中更早的事务照常读取。被撤销（revoke）的副本仍是那一刻的真实内容，照样作为历史使用。
- 目录块的副本必须属于这个目录：首块的 `.` 必须指向本目录；该事务时刻本目录的 inode 版本必须与现在是同一次分配（inode 世代与创建时间相同），并且在同一逻辑位置映射到这个块。这样，被删除目录用过、后来分给本目录的块，以及目录后来才长出的块，都不会混进来。
- inode 号会被重新分配，所以名字指向的是"哪个文件"由 inode 世代（`i_generation`）与创建时间决定：名字出现时该号码上的 inode 版本属于哪次分配，这个删除项就只读那次分配的版本。现在仍被链接的同一次分配不算删除项（改名、移动，或删掉的硬链接）。
- 每个删除的文件取日志中仍映射着内容的最新版本，也就是截断之前的状态；没有这样的版本时取最新版本（通常大小为 0）。名字取该版本写入日志时目录里的名字，所以改名链只列一项：`shred -u` 先把文件改名为 `00000000`…`0` 再删除，列出的仍是原名，大小是 `shred` 覆盖后补齐的整块。
- 没有正常卸载的卷上，由日志中的版本代替的块，原位置还留着较早的版本。它早于日志中现存的全部事务时（与该块在日志中的每个副本都不同），作为最早的一个历史版本使用：断电前刚删除的文件，即使日志里只有删除之后的副本，也能从这里找回名字、大小、时间与数据块映射。目录块的 slack 在两个版本中都找。
- 节点 ID 为 `recover:ext4:part:<分区>:<inode>:<父目录 inode>:j<日志块>`（LVM 卷为 `recover:ext4:lvm:<分区>:<LV>:…`），日志块是该 inode 版本所在的 inode 表副本，`j0` 表示 inode 表原位置上的较早版本；同一版本有多个名字时后缀 `-1`、`-2`。预览、哈希、导出、全局搜索与卷索引都按这个版本读取：extent 树和间接块优先用同一时刻的日志副本，数据块读其原位置。读取时核对日志块确实是该 inode 表块的副本，伪造的 ID 被拒绝。
- 日志找回的已删除目录可以展开。程序取节点 ID 所指的目录 inode 版本当时映射的块，检查每块在日志中的每个副本，以及原位置上与这些副本都不同的内容（早于日志中的全部事务，按提交序号 0 处理）。块是否属于这个目录、名字指向哪个文件，都按上面的规则判断，比较的是该目录被删除前的那次分配。ext4 删除目录时撤销它的块，断电前来不及写回原位置的 `rm -r` 因此在原位置留下全部名字；同一目录里先于目录被删除的文件，也能从更早的副本中找回。子项的节点 ID 以该目录的 inode 号为父目录，父节点为该目录的节点 ID。名字指向该目录自身或它所在目录的子目录不列出，遍历不会绕圈。slack 中找到的已删除目录读现在的 inode，内联目录没有目录块，这两种不展开。
- 卷索引不进入已删除目录，其中的条目不进入全局搜索与时间线，CLI `find` 读卷索引，同样不含；打开目录、平铺列表、CLI `tree` 与 mactime 导出实时列出它们。导出目录时跳过已删除项，插件的 `view.find` 同样跳过。
- 数据块在删除后可能已被重新分配，内容不一定还是原文件的；目前不比对块位图。内联数据超过 `i_block` 的 60 字节时，其余部分在当时的扩展属性里，暂不读取，读取会明确报错。日志副本不校验 jbd2 与元数据 checksum。`data=journal` 模式下日志里的数据块副本不用于还原正文。目录 slack 与日志找到同一个删除项时只列一次，读日志版本。

## 验证

`test_data/audit_ext.bin` 是可复现的 64 KiB 合成记录镜像，由 `test_data/generate_audit_fixture.py` 生成，不含真实检材；其位图未填充，不能当作可挂载或可通过 e2fsck 的正常卷。SHA-256：`8ab0d910d74afccd1f47f84725a1c39a2d642494646342627d3c43272dc2081a`。

读者回归覆盖内联两段、目录原始名称查找、EA 值与错误引用、外部属性块 checksum、带符号 / epoch / 纳秒时间、旧目录格式、revision 0、`meta_bg` 的三种超级块布局、unwritten、三重间接 seek、64 KiB sentinel、特殊 inode 元数据，并打开上游的 ext2 / ext3 / 4 KiB 镜像。应用层回归比较完整、流式和跨边界范围读取，并验证不会读到相邻分区的字节。

`test_data/journal_ext.bin` 是可复现的 448 KiB 合成卷（4 KiB 块，超级块在第 0 块内），由 `test_data/generate_journal_fixture.py` 生成，同样不含真实检材、位图未填充。活动块是删除之后的样子（目录项已清零、inode 已释放），日志从第 41 块写起，含 12 个已提交事务和 1 个未提交事务，其中一个事务的数据块跨越日志末尾；覆盖改名链、重新分配的 inode 号、改名后仍存在的文件、带文件和子目录被整个删除的目录、被删除目录用过又分给新目录的块和撤销记录。SHA-256：`5c10519e842c96d5bb99838d9cd68f6470289abe9b52d1c1250b6e5646e97ecd`。日志扫描的单元测试另覆盖 32 / 64 位与 checksum v2 / v3 标签、转义块、快速提交区和事务号回绕。

`test_data/unclean_ext.bin` 由同一个脚本生成，是断电后的 145 KiB 合成卷（1 KiB 块，64 位块号与 checksum v3 的日志）。最后 8 个已提交的事务只在日志里，其中一个跨越日志末尾，另有一个未提交的事务；覆盖新建、增长与删除的文件，断电前被 `rm -r` 的一棵目录树（其中一个文件在更早的事务中已删除），extent 块或间接块只在日志里是新的文件，撤销后又分给文件和目录的块，以控制块标志开头的文件数据，长符号链接和在线增加的块组。SHA-256：`162c20920ac17640316d27095b784dc990a93308739dd9fe689d68be2d84c7f2`。回放测试另把 `journal_ext.bin` 改成没有卸载、抹去日志所记各块的原位置，检查没有校验和与每个事务一个校验和的日志，以及损坏的副本、不完整的事务、截断的镜像和没有结尾的日志。

正常卸载的真实卷也能检查回放：所有已提交的事务都已写到原位置，从日志中现存的任何一个事务开始回放都不应改变任何已分配的块。

```powershell
just test-vendor ext4-view
just test ext4
just run-example-fast probe_ext_replay <镜像路径>
```

尚未覆盖：真实 `mke2fs` 生成的 inline_data + EA-inode + meta_bg 组合卷、fscrypt、外部 journal、超大 large_dir / casefold 目录，以及与 libfsext 的逐文件摘要比对。日志中的删除项没有提交真实内核生成的样本，也没有与其他工具逐项比对。日志回放没有与 e2fsck 逐块比对。

格式依据：Linux 内核文档的 [inode](https://www.kernel.org/doc/html/latest/filesystems/ext4/inodes.html)、[扩展属性](https://www.kernel.org/doc/html/latest/filesystems/ext4/attributes.html)、[block groups](https://www.kernel.org/doc/html/latest/filesystems/ext4/blockgroup.html)，以及固定提交的 [libfsext 公开 API](https://github.com/libyal/libfsext/blob/48d3d73911a69ef0fc100ed190d8398d1200f08d/include/libfsext.h.in)。
