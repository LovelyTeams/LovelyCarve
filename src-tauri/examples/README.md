# 后端探针与基准

源码按职责分类；Cargo.toml 显式登记全部 52 个 example，目标名称保持稳定。
使用仓库根 Justfile：`just run-example <name> [args]`，编译验证使用 `just check-examples`。

仅读取源字节、分区或 RAID 的探针使用 `evidence::image::DiskImage`；调用文件树、预览、索引、插件浏览或挂载的探针使用 `filesystem::evidence_session::EvidenceSession`。RAID 的成员仍为字节读者，选择或组装目标后再包装浏览会话。

## evidence

`probe_partitions`, `probe_raid`, `probe_raid_nometa`, `probe_physical_disk`, `probe_evidence_names`, `probe_evidence_path`, `probe_lvm_meta`

`just run-example probe_partitions <image> --mbr` 额外输出 MBR/EBR 原始四槽、磁盘签名、启动标志、CHS、记录与槽位偏移，以及受损表恢复告警。格式范围和 libvsmbr 完整对照见 [MBR/EBR](../../docs/formats/MBR.md)。

`just run-example probe_partitions <image> --gpt` 输出 GPT 主备头字段与 CRC、选用副本、原始槽位/偏移、GUID、属性、名称和范围有效性，以及恢复告警。完整 libvsgpt 对照见 [GPT](../../docs/formats/GPT.md)。

## filesystem

`bench_docker`, `bench_ext`, `bench_ntfs`, `fs_dispatch_smoke`, `probe_access_bitmap`, `probe_apfs`, `probe_btrfs`, `probe_cdfs`, `probe_docker`, `probe_docker_fs`, `probe_exfat`, `probe_ext4`, `probe_ext_replay`, `probe_fat_deleted`, `probe_hfsplus`, `probe_lvm_active`, `probe_refs`, `probe_squashfs`, `probe_ufs`, `probe_xfs`, `probe_xfs_magic`, `probe_zfs`

`just run-example-fast bench_docker <evidence> [--reads N] [--container 名称] [--no-index] [--dump 文件]` 计时 Docker 读取：含 Docker 数据根的磁盘镜像测容器探测、合层、遍历、索引构建、重新打开后恢复来源映射与文件读取；Docker / OCI 归档测打开（解压与合并）、遍历与文件读取。`--dump` 按路径写出每个节点的类型、大小与 inode，用于对比两个版本的合并结果。

`just run-example-fast bench_ext <evidence> [--volume 卷键] [--rounds N] [--only open,list,walk,deleted,files,stat,ranges] [--dump 文件]` 计时一个 ext2/3/4 卷的打开、列目录、遍历、展开遍历中遇到的已删除目录、整文件读取与随机读取，并输出读到内容的摘要，用于对比两个版本的速度与结果。

`just run-example-fast bench_ntfs <evidence> [--volume 卷键] [--rounds N] [--only open,scan,deleted,dirs,files,heads,ranges,streams,usn] [--dirs N] [--files N] [--threads N] [--dump 目录]` 计时一个 NTFS 卷的打开、`$MFT` 扫描、已删除记录扫描、列目录、整文件读取、文件头、随机读取、命名流与 USN 日志，并输出读到内容的摘要，用于对比两个版本的速度与结果；`--dump` 把各项读到的内容写成排好序的文本，便于逐行比较。

`just run-example-fast probe_ext_replay <evidence> [--volume 卷键] [--starts N]` 用正常卸载的 ext3 / ext4 卷检查日志回放：这样的卷所有已提交的事务都已写到原位置，从日志中现存的任何一个事务开始回放都不应改变任何已分配的块。探针在内存中把卷改成没有正常卸载的样子，换 N 个起点（默认 20）逐块比较，有差异时以错误退出。

## catalog

`benchmark_flat_page`, `benchmark_volume_index`, `probe_btrfs_snapshot`, `probe_refs_snapshot`, `probe_snapshot`

`just run-example-fast benchmark_volume_index --image <image> [--volume <卷键>] [--rounds N]` 把一个卷（默认最大的卷）直接遍历成卷索引，按阶段计时：遍历、排布、写入、打开与完整校验，再对写出的文件计时若干读取；NTFS 卷另报记录扫描单独的耗时。`--entries <行数>` 改用生成的行，不需要镜像。`just run-example-fast benchmark_flat_page <image> [卷键]` 计时全显列表在卷索引上的分页、筛选、排序与扩展名统计，并与无索引时的实时遍历对比。`just run-example probe_snapshot <image> [卷键]` 只计时卷遍历。

## casework

`benchmark_case_stores`

`just run-example-fast benchmark_case_stores timeline <image> <案件目录> [--rounds N] [--repeat N]` 在案件目录里建案（首次把镜像的每个卷建成卷索引，之后复用），按时间线任务的方式重建时间线，报告文件大小、重建耗时与状态、类型、范围、桶统计、明细翻页和导出的耗时。`search`、`facts`、`records [--rows N] [--work-dir 目录]` 在临时案件里按程序写入的批次生成全局搜索命中（默认 20 万条）、文件哈希与类型识别（默认 130 万个文件）或插件记录（默认 100 万条），报告同样的大小、写入与读取耗时。每种都输出一个 JSON；比较两个版本时用同样的编译设置分别构建、交替运行。

## analysis

`probe_ntfs_timeline`, `probe_report_sources`

## carving

`probe_carve`, `probe_carve_truth`

## search

`bench_global_search`, `keyword_scan`

## preview

`probe_pe`, `probe_vim_swap`, `qr_test`, `verify_csv_recovery`

## extensions

`probe_plugin`, `probe_plugin_sources`

`just run-example probe_plugin <image> <plugin-id> <analyzer> <output-json> [--target <target id> | --file <root> <path>]` 在临时案件中走完整的任务流程：启动 `lc-plugin-host`、打开系统或检材视图、解析声明的输入、写入并发布 `records.db`，输出已发布的记录与运行审计，并先打印检材上的目标（识别出的系统与探测器找到的目标）。`probe_plugin_sources <image> <output-json>...` 检查这些输出中每条来源都能定位到镜像中的文件。`probe_evidence_path`、`probe_report_sources` 与 `probe_access_bitmap` 以插件看到的检材视图（每个卷是以卷键命名的目录）读取路径。

## platform

`probe_dokan_docker`, `probe_dokan_mount`, `probe_dokan_slice`
