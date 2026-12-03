# Changelog

本文件记录 LovelyCarve 的重要变更。

格式遵循 [Keep a Changelog 0.3.0](https://keepachangelog.com/zh-CN/0.3.0/)，
版本号遵循[语义化版本](https://semver.org/lang/zh-CN/)。条目以用户可感知的变化为主，按版本倒序排列。

## [Unreleased]

### Added

- ext3 / ext4 卷的目录列表加入只在 jbd2 日志中留有记录的删除项。Linux 5.14 起内核删除文件时会清零目录项，目录块的 slack 里不再有删除的文件名；程序从日志中较早的目录块副本找回名字，按 inode 世代与创建时间认出同一个文件（inode 号重新分配后不会串到新文件），从日志里截断之前的 inode 版本取大小、时间与数据块映射。预览、哈希、导出、全局搜索与卷索引都读取这个版本；`shred -u` 这类改名链只列为一项，显示原名。
- 分析结果表格视图的工具栏新增「显示列」：勾选要显示的字段，包括插件标为隐藏、此前只能在详情中读取的字段；右键列头可以隐藏该列、打开「显示列」或恢复默认列。选择按插件与记录类型保存，对所有检材与案件生效；隐藏列不改变筛选与排序，CSV 仍导出全部字段。表格行上按菜单键或 Shift+F10 打开记录的右键菜单。
- 全局搜索的「按哈希去重」不再要求新建搜索时勾选计算哈希：选中后先计算命中文件中还没有 MD5 的那些（文件列表已算过的直接沿用），显示进度并可取消，完成后结果按 MD5 去重；算出的 MD5 同时回填到文件列表的 MD5 列。读取失败或读到坏扇区补零的文件不保存 MD5，在结果上方标出数目。任务中心列出这项「命中文件哈希」任务（IPC `global_search_hash`，CLI `search hash`，`--distinct` 新增 `md5`）。
- 删除案件时须在确认框中输入案件编号（案件没有编号时输入案件名称），「删除案件」按钮才可用；输入忽略首尾空格、大小写与全角字符。
- 「设置中心 → 界面」新增「操作确认 → 移除检材前确认」：在移除检材的确认框中勾选过「后续不再提醒」后，可以在这里重新打开确认，「恢复本页默认设置」也会恢复。

### Changed

- 分析结果的表格、属性视图与对话视图不再显示源文件：表格去掉了固定在右侧的「源文件」列，来源只在记录的右键菜单（定位源文件、复制源文件链接）与详情的「源文件」中。
- 全局搜索结果表去掉「定位」列：定位源文件改由双击、Enter 或右键菜单的「定位源文件」完成，详情的「源文件」可以点击定位。「命中内容」列把命中的关键词固定在单元格中间，前后文各自在外侧截断。
- 全局搜索与分析结果的详情改在表格下方显示，状态栏留在页面底部；高度可拖动或用方向键调整（两页共用，双击分隔条恢复默认），较宽时分栏排列，打开详情时选中行保持可见。
- 全局搜索、时间线与文件恢复的结果表格中，右键只打开指针下那一行的菜单，不再选中该行或打开详情；需要时从菜单选择「查看详情」。全局搜索的行上也可以按菜单键或 Shift+F10 打开菜单。
- 新建搜索时勾选的计算哈希也把命中文件的 MD5 与 SHA-256 回填到文件列表，读到坏扇区补零的文件不再记录摘要。
- 时间线改为列式分段文件（检材目录下的 `timeline/*.lct`，`timeline.db` 只记当前生效的分段），其中的文本按块压缩：130 万文件加 36 万条变更日志的卷上，时间线从 419 MB 降到 36 MB，重建从 8–10 s 降到 1.3 s，柱状图统计从 1.1–1.3 s 降到约 10 ms，明细翻页（含末页）从 0.9–2.3 s 降到约 5 ms，按内容筛选的翻页约 26 ms。重建失败或取消时原时间线照常显示；插件运行发布与移除任务只替换该运行的分段。查询结果与原来一致。
- 全局搜索的命中改为列式命中块（检材目录下的 `search/*.lch`）：每个文件的路径、名称等只存一次，不再另存小写副本，20 万条命中从 212 MB 降到 16 MB、写入从 2.4 s 降到 0.5 s；按文件或哈希去重的翻页从 0.5–0.9 s 降到约 9 ms，关键词筛选从 0.34 s 降到约 25 ms。搜索结束或补算哈希结束时，命中块与摘要合并为一个。
- 文件哈希与类型识别（`facts.db`）按字节存摘要、同类文件的类型报告只存一次，去掉没有查询用到的索引：130 万个文件四种哈希加类型识别从 945 MB、写入 186 s 降到 228 MB、17 s，已有大量结果时保存一小批从 0.23 s 降到 17 ms。
- 分析结果表格按列排序、筛选、关键词搜索与列取值统计在多个连接上并行扫描，只读用到的列，不再每页全表计数：100 万条记录按时间排序从 1.15 s 降到约 80 ms，列取值统计从 0.95 s 降到约 75 ms，关键词从 0.58 s 降到约 0.11 s，首页从 0.23 s 降到 2 ms。
- 旧版本写下的时间线、全局搜索结果与文件哈希 / 类型识别在打开案件时删除：时间线需要重新创建，搜索需要重新运行，哈希与类型在需要时重新计算。台账、卷索引与插件结果不受影响。
- 确认框的确认按钮写明动作与对象：「删除案件」「移除检材」「删除扫描记录」「删除搜索」「删除任务」「卸载插件包」。案件目录已不可读时，确认框标题改为「移除案件记录」，按钮为「移除记录」。
- 扫描记录与搜索记录正在删除时，该行的删除按钮一直显示进度，不再只在鼠标悬停时出现；其他行的删除按钮提示「请等待当前删除完成」，恢复文件期间提示「恢复文件完成后可删除」。案件锁定时，「从案件移除」按钮提示「解锁案件后可移除」。

### Fixed

- 确认框中按回车总是执行确认，与焦点所在的按钮无关：在删除按钮上连按两次回车、按住回车，或者用 Shift+Tab 切到「取消」再按回车，都会删除案件、检材或记录。现在危险操作的确认框打开时焦点在「取消」（删除案件时在输入框），回车只触发获得焦点的按钮，按住回车产生的重复按键被忽略，Tab 只在确认框内循环，关闭后焦点回到打开前的位置；确认框的角色为 `alertdialog`，读屏软件会读出标题与后果。
- 4 KiB 块的 ext 卷（最常见的格式）读出的卷信息全为零：`$未分配簇` 显示为 0 字节，CLI `journal` 报告卷没有内部日志。原因是 vendored `ext4-view` 的块缓存把还没装入数据的空槽当作第 0 块，而这种卷的超级块就在第 0 块里。
- CLI `journal`（IPC `fs_ext4_journal` / `fs_ext4_journal_blocks_page`）列出的 ext4 日志块按错误的特性位解析 64 位与 checksum v3 日志的描述符标签，得到错误的块号；跨越日志末尾的事务丢失绕回部分的块，未提交事务的块也被列出，日志超过 64 MiB 的部分不读。现在按 jbd2 的标签格式读完整个日志，只列出已提交的事务。

## [1.6.0] - 2026-12-02

### Added

- Windows 事件日志（`.evtx`，或以 `ElfFile` 开头的改名文件）的原类型视图：列出全部事件，含从块的空闲空间恢复的旧记录；按关键字、事件 ID（事件查看器写法，如 `4624, 4688-4690, -4634`）、来源与级别筛选（安全审核事件归为审核成功 / 失败），按时间新旧排序，滚动时分页读取；选中事件查看事件数据、System 字段、所在块与偏移以及 XML。读取器为 vendored `evtx` 0.15.1，宿主为全部记录建立索引后在后端筛选。CLI `inspect` 识别事件日志并输出概况，记录与单条事件经 `rpc fs_evtx_records` / `fs_evtx_event` 读取。
- Windows 注册表配置单元（以 `regf` 开头的 SYSTEM、SOFTWARE、NTUSER.DAT、Amcache.hve 等）的原类型视图：键树、值与值详情（文本、多字符串、数值、十六进制）；未正常关闭的配置单元自动回放同目录的 `.LOG1` / `.LOG2`；从空闲单元恢复的键与值单列，并按父键链还原已删除键原来的位置；全库搜索键名、值名与值数据（含二进制数据中的文本）。CLI `inspect` 识别配置单元，键、值与搜索经 `rpc fs_registry_key` / `fs_registry_value` / `fs_registry_search` 读取。
- 属性列表（二进制 `bplist00`、XML 与 OpenStep）的原类型视图：键 / 类型 / 值树，可筛选、全部展开或折叠；展开数据中嵌套的二进制 plist，NSKeyedArchiver 归档可切换为解档后的对象图。CLI `inspect` 识别 plist。
- 分析结果目录改为按目标（识别出的系统、探测器找到的目标、分析的文件或整个检材）分节、按分类分组的图标树：分组带插件图标与告警数，记录类型带各自的图标与右对齐的条数，运行信息从结果项工具栏打开；插件为记录声明删除标记时，计数显示为红色已删除数 / 总数，表格与详情把已删除记录标红并加徽章；声明分组字段的记录类型可展开出按取值划分的子项（如短信的文件夹、日历的日历名、命令历史的用户），各带条数，选中后表格、筛选与导出只针对该子项（CLI `results rows` / `results facets --group`）。插件声明消息角色的记录类型新增「对话视图」：气泡头部是发送方与时间，本机发出的消息靠右，日期变化处有分隔。`linuxinfo` 为每种记录类型配了图标，并按用户、用户类型、来源或包管理器分组。
- 插件 SDK 0.4：插件在代码中声明自己——`Plugin` 的身份与图标，每个 `Analyzer` 的目标类型（`os.<系统族>`、`os.*`、探测器找到的 `app.chrome` 这类目标、`evidence`、`file`）、分类、选项、画像事实与它产出的记录类型（`emits`，宿主只存声明过的类型），以及找出目标的 `Detector`；`run.start` 带上目标（类型、ID、显示名、所在系统与目录）与它的视图，`Run::target` / `Run::target_path` 读取它；构建（`just build-plugins`）把这份声明从库导出为插件包的 `plugin.json`，发现、检视与插件市场只读它，握手核对库报告的描述哈希。`Plugin::icon` 与 `RecordSchema::icon` / `#[record(icon = "icons/<名称>.svg")]` 把 SVG 图标编译进插件库（换行一律存为 LF，Windows 上 CRLF 检出的构建与其他平台报告相同的描述哈希与记录结构哈希），`RecordSchema` 新增 `messages`、`group`、`deleted` 展示角色（`MessageLayout`）。记录类型图标随结构保存，插件卸载后结果仍带图标；「设置 → 插件」、插件市场（已安装的插件）、安装确认、快速分析与文件分析任务都显示插件图标。
- 插件探测器与应用目标：插件用声明式规则（目录模式、必须含有的文件、显示名模板）在识别出的系统或整个检材里找出目标，例如每个用户的浏览器配置目录；规则由宿主求值，不运行插件代码。找到的每个目录是一个目标，ID 取它在卷内的位置（`app.chrome@part:3/Users/alice/…/Default`），分析器在它的目录下解析输入，并读到所在系统的画像事实。快速分析在所选系统里与整个检材里找到的每个目标上运行这类分析器，「设置 → 插件」列出插件包的探测器；CLI `analyze ls` 列出检材上的目标（整个检材、系统、探测器找到的目标）与各目标上可运行的分析器，`analyze run --target` 接受任一目标 ID。测试工具 `Harness::detect` 按同一套规则在本地目录上运行探测器。
- 分析器可以读取其他分析器的结果（`reads`：记录类型或 `@account` 这类特征，`Reads::of::<T>()`、`run.read::<T>()`）：为读取方建任务时，还没有结果的产出方先建任务，读取方显示「等待依赖」，必需的产出方失败时以“依赖未满足”结束；没有产出方、字段不符或读取成环的分析器不可用，快速分析、「设置 → 插件」与 `analyze ls` 写出原因。运行开始时固定所读的上游运行，运行信息列出读过的运行；上游重新分析后结果标「依赖已更新」（CLI `results` 的 `stale`）。插件包可依赖其他插件包（`requires.plugins`，检视与插件详情显示是否已安装）。
- 宿主服务 `sqlite@1`（经按页读取检材的 VFS 只读查询，WAL 中的行可见，可恢复已删除记录，支持 SQLCipher）、`text@1`（编码检测与逐行读取，带字节偏移）、`plist@1` 与 `registry@1`，与预览共用解析核心；服务打开的文件记入运行审计，坏扇区补零的字节计入读不出的源字节。`linuxinfo` 的 RPM 软件信息改用 SQLite 服务。
- 记录字段新增 `ref`（引用另一条记录）、`file`（检材中的文件或字节区间，CLI 输出带检材地址）、`blob`（插件解出的字节，单个最多 16 MiB、每次运行 1 GiB，超出时拒收并记告警）、`geo` 与 `url`，以及 `account`、`contact`、`location`、`web_visit`、`call` 特征。记录类型可声明媒体字段：表格显示缩略图，新增「相册视图」，详情中查看图片、播放可拖动进度的音视频，对话视图内联附件；`results export --media <新目录>` 导出 `blob` 字节。
- 声明式插件包：不需要代码的分析器（查询一个 SQLite 库、逐行匹配文本、读取 `key=value` / ini）用一份 `package.toml` 描述——探测器、记录类型、`sqlite` / `lines` / `keyvalue` 引擎规则、字段映射与时间转换（`unix`、`unix_ms`、`webkit`、`filetime`、`mac_absolute`）；`lc-plugin-host --declare`（`just build-plugins`）把它构建为没有库文件的 `plugin.json`，程序自带的执行库 `lovelycarve_declarative` 运行它，同一个插件包适用于全部平台。CLI `analyze try <插件包目录> <分析器>` 在临时案件中运行一个分析器并打印记录，不留结果。`plugins/declarative/examples/linux-groups` 以声明式插件包重写了 `linuxinfo` 的用户组分析，记录逐条相同。
- 声明 `os.ios`（以及识别能给出的任一系统族）的分析器可以运行：系统族只在系统识别中定义，分析器的目标不再按白名单校验。
- 任务批次：快速分析为每个所选插件在每个目标上建一批任务，每个分析器一个（IPC `sched_task_batch_create`，CLI `analyze run <插件[/分析器,…]>`）。任务中心把一批折叠为一行，显示已结束数 / 总数与进度，展开后列出各分析器的任务；一个分析器失败不影响同批的其他分析器，重跑一个分析器只替换它自己的结果。`analyze run --wait` 等这批任务结束，返回每个任务的状态、运行 ID 与各记录类型的条数。
- CLI `analyze status` 列出每个分析器在每个目标上解析到哪一步：已发布（运行 ID、条数与各记录类型的条数）、运行中、等待中、失败、已取消、未运行或不可用，并带最近的任务；可按检材、目标、插件与状态筛选。它和 `results` 一样只读案件文件，桌面端或案件后台占用案件时照样能读；未运行的分析器列在已有任务或运行的目标上，以及案件后台已识别出的目标上，`--detect` 先识别检材上的全部目标。`analyze run --missing` 只为目标上还没有结果的分析器建任务，已有结果与不可用的分析器列在 `skipped` 中。`case status` 新增各检材的分析概况：有结果的分析器数与记录数，运行中、等待中、失败与已取消的数目。
- CLI `results export <记录类型> -o <新文件> [--format jsonl|csv]` 流式导出一种记录的全部匹配结果，写完才出现输出文件；`results schema <记录类型>` 列出字段与类型。`results` 的读取命令直接读案件的 `case.db` 与检材的 `records.db`，不启动案件后台、不取案件锁、不打开检材，桌面端或案件后台占用案件时照样能读。
- 运行审计列出运行实际打开的文件（解析出的输入与经视图打开的文件，前 10,000 个，计数为全部），此前只列出声明的输入。
- 磁盘镜像中使用 containerd 镜像存储的 Docker（Docker Engine 29 起新安装的默认方式，例如 WSL 发行版里装的 Docker）现在也会出现在「Docker 容器」下：程序只读解析 containerd overlayfs 快照器的元数据（`metadata.db`），从容器的可写层经 init 层找到镜像的每一层后合并，浏览、预览、搜索、索引与挂载与 overlay2 容器相同。
- 检材里的镜像文件可不经导出直接打开为检材：在文件列表中右键文件选择「作为检材打开」，CLI 用 `evidence add --nested /<别名>/<卷>/<路径>`。程序通过父检材的文件系统按需读取，不复制到本机；支持 E01 / Ex01 / L01 分段集、RAW 与分段 RAW、VMDK（单文件、描述符加区段、快照链）、VHD、VHDX（含差分父盘）、QCOW / QCOW2（含父镜像）与 VDI，DMG 与本机一样按需解码主分区。分段、区段与父盘在同一目录中查找。案件像登记其他检材一样登记它（标注所在的父检材），重新打开案件时先打开父检材；从案件移除父检材会一并移除在其中打开的检材。父检材的坏扇区不会当作内层镜像的内容，而是记为内层镜像的坏区。检材内的 ZIP / 7z / TAR、AD1、Android 备份、CUE、Parallels、PMFX 与加密 QCOW 暂不支持，会明确报错。
- GitHub Release 附带每个平台（Windows x64 / ARM64、macOS Apple Silicon / Intel、Linux x64 / ARM64）的插件包 `<插件 ID>-<版本>-<平台>.lcpkg`，可在「设置 → 插件」或 CLI `plugin install` 安装；发布到插件发布页后，插件市场在这些平台上也能安装 `linuxinfo`，此前只有 Windows x64 有可安装的插件包。`just pack-plugins` 与 `just market-index` 不再只限 Windows：`pack-plugins` 为本平台打包，平台取自库文件头，输出到 `dist-pack/plugins/`（`market-index` 的默认目录）。同一版本各平台的插件包除库文件与构建信息外逐字节相同（`plugin.json` 与描述哈希、说明、许可文本、语言包），发布工作流逐一比对。
- CLI `index export <卷> -o <新文件>` 把卷索引的每一行导出为 JSONL：每行是一个节点，字段与 `ls --json` 相同，另带读取它的地址 `path` 与列出它的节点 `listedUnder`，按索引顺序排列，时间保持索引中的原值。输出文件必须不存在，导出完成后才出现；索引在条目上限处截断时结果不完整（退出码 2）。

### Changed

- **破坏性变更**：Python 读取库 `lovelycarve` 改为按路径浏览：`lovelycarve.open()` 打开检材，`image.volumes` 与 `image.volume("part:2")` 选卷，`volume / "Windows/System32"` 得到用法与 `pathlib` 一致的 `Path`（`exists`、`stat`、`iterdir`、`glob`、`rglob`、`walk`、`open`、`read_bytes`、`read_text`、`readlink`、`resolve`）。路径按 CLI 地址的规则查找：先精确匹配，NTFS、FAT / exFAT、HFS+ 等卷接受唯一的忽略大小写匹配，符号链接只在所在卷内跟随，两者共用后端的同一套解析。列目录可加入已删除条目（`deleted=True`）与 `$未分配簇` 等虚拟文件（`unallocated=True`），遍历得到的路径绑定到条目，同名与已删除条目都能直接读取，`volume.node(id)` 按节点 ID 找回路径。`Volume` 给出文件系统、偏移、大小、GUID 与加密状态，分区和镜像都可按原始字节读取；时间为 `datetime`，偏移未知的本地时间不带时区。新增 `faults="zero"`：读不出的扇区按零返回并记入 `image.bad_regions`，默认仍报错，`ReadFaultError` 带坏区范围。异常改为 `lovelycarve.Error` 及其子类 `UnsupportedFormatError`、`CorruptDataError`、`ReadFaultError`、`LockedVolumeError`。以节点为参数的 `image.children()`、`image.stat()`、`image.read_file()`、`image.open(node)`，以及 `image.info`、`image.partitions` 与 `Node`、`FileStat`、`ImageInfo`、`Partition`、`Timestamps`、`ImageFile` 类型已移除。
- Python 读取库更快：每份镜像的读取线程保留打开的文件系统，列目录与读文件不再每次重新打开它；压缩归档成员等不能随机读取的文件顺序读取时只解压一遍，此前每次读取都从头解压。在 Kali 的 ext4 卷上，列出 `/usr/share/doc`（2.7 万个条目）由 0.89 秒降到 0.39 秒，读出其中 2,000 个文件由 0.57 秒降到 0.15 秒；ZIP 中 64 MiB 的压缩成员按 1 MiB 读完由 5.0 秒降到 0.2 秒；NTFS 卷上的列目录与大文件读取与此前相当。
- **破坏性变更**：插件市场改读官方索引 `index-v2.json`（格式 2）：声明式插件包以平台 `any` 列出一次，任何平台都可安装；`plugin market index`（`just market-index`）写出这个文件，并跳过 SDK 0.4 之前的插件包。插件发布页上的 `index.json`（格式 1）留给旧版客户端，不再更新。
- E01 / Ex01 读取更快：每块直接解压到目标缓冲区，大块顺序读取把相邻块的存储字节合并为一次读取；导航、预览与后台哈希等任务可同时读取同一份 E01，此前所有读取排在一把锁后。Windows 上并发读取同一分卷时按需再打开文件句柄，避免系统对单个句柄的读取逐个排队。在一份 E01 的 3 GiB 有数据区间上，16 MiB 顺序读取约快 1.7 倍，8 个线程同时做 64 KiB 读取约快 2.5 倍。很多线程同时读取时（如全局搜索）不再互相排队：每个线程复用解压器与读取缓冲，同时进行的大块读取分摊并行解压的任务数；此前 16 个线程各自读取反而不如 8 个，现在 32 个线程同时做 256 KiB 读取由 1.9 GiB/s 升到 10 GiB/s，做 1 MiB 读取由 9 GiB/s 升到 31 GiB/s。很多线程共用一个读取器时，每个分卷按需再打开的句柄由至多 8 个增到 32 个，所有句柄都忙的读取按线程分散等待，不再都排在第一个句柄上：32 个线程共用一个读取器做 64 KiB 读取由 8.7 GiB/s 升到 11.6 GiB/s，单遍读完时由 7.5 GiB/s 升到 10.5 GiB/s。读出的字节不变。
- VMDK、VHD / VHDX 与 PMFX 同样不再把同一份检材的所有读取排在一把锁后：每个读取用一个空闲的读取器，所有读取器都忙时按需再打开一个（每份检材至多 8 个），新读取器只在源文件与打开时一致时使用。streamOptimized VMDK 的压缩 grain 与 PMFX 的压缩块改为一次解压到目标缓冲区。8 个线程同时做 64 KiB 读取时，VMDK 约快 3 倍，VHD 与 WSL 的 VHDX 约快 4 倍；单线程读取不变。很多线程同时读取 streamOptimized VMDK 与 PMFX 时不再在进程堆上互相排队：解压器与解压缓冲按线程（PMFX 按读取器）复用，32 个线程各自做 64 KiB 读取时 VMDK 由 7.6 GiB/s 升到 10.4 GiB/s，PMFX 由 6.8 GiB/s 升到 11.1 GiB/s。
- 解锁后的 BitLocker、LUKS 与 FileVault 卷读取更快：同一解锁视图的读取不再排在一把锁后，浏览、预览、哈希与搜索可同时读取；每次读取把存储上相邻的扇区一次读入目标缓冲区并原地解密，此前逐扇区读取、每扇区分配一次缓冲，至少 2 MiB 的读取再分成至多 4 个任务并行解密。XTS 改为成批交给 AES 硬件指令，CBC 不再为每个扇区重新展开密钥，Elephant diffuser（BitLocker 0x8000 / 0x8001，Vista 与 Windows 7 的默认方式）去掉了逐字取模；APFS 软件加密卷使用同一个 XTS。在内存中的合成卷上与上一版发行配置相比，XTS-AES-128 的单线程 16 MiB 读取约快 5 倍，带 diffuser 的 AES-CBC 约快 6 倍，8 个线程同时做 64 KiB 读取约快 25 到 35 倍，读出的字节不变；实际速度还受检材本身读取速度限制，源盘哈希仍受哈希算法限制。
- 打开 DMG 不再先把主分区整个解压到临时文件：打开时只解析块表并校验数据分叉与主校验和（分段计算，不再把整个数据分叉读进内存），读取时才解码用到的块，大块顺序读取最多四路并行解码。大 DMG 不必等整盘解压就能浏览，也不再占用与主分区等大的临时磁盘空间，检材内的 DMG 同样如此。块表重叠或越出分区、文件的 DMG 在打开时报错；没有数据分叉校验和的 DMG 中某个块解码失败时，该块按读取故障补零并记为坏区，此前整份 DMG 无法打开。在主分区 1 GiB、文件约 400 MiB 的 DMG 上，打开由 2–3 秒（bzip2 为 21 秒）降到约 0.15 秒，打开后读完全部内容快 3 倍多。很多线程同时读取时不再互相排队：zlib 与 LZFSE 解码器及读取缓冲按线程复用，只读到一部分的块直接解码进缓存、不再多复制一次，单线程解码 LZFSE 块约快 1.9 倍；32 个线程各做 1 MiB 读取时 LZFSE 由 3.3 GiB/s 升到 13.2 GiB/s，zlib 由 11.1 GiB/s 升到 12.6 GiB/s，32 个线程共用一个读取器做 64 KiB 读取时 zlib 由 4.5 GiB/s 升到 9.7 GiB/s。读出的字节不变。
- QCOW / QCOW2 读取更快：L2 表按至多 64 KiB 的分片整片读入缓存，不再为每个簇单独读一个 8 字节表项；文件中前后相接的数据簇、差分镜像里相邻的未分配簇各合并为一次读取；整簇落在请求内的压缩簇直接解压进目标缓冲区，存储上相邻的压缩簇一次读入，至少 2 MiB 的读取分成至多 4 个任务并行。在 1 GiB、64 KiB 簇的镜像上，16 MiB 顺序读取未压缩镜像约快 3 倍，DEFLATE 压缩镜像约快 3.5 倍，随机 4 KiB 读取约快 1.7 倍。DEFLATE 压缩镜像的解压器与压缩字节缓冲按线程复用，很多线程同时读取时不再在进程堆上排队，32 个线程各做 1 MiB 读取由 7.1 GiB/s 升到 10.3 GiB/s。Windows 上读取镜像文件（含父链中的每个文件）不再每次都映射一次文件视图；应用中很多线程共用一个读取器，现在按需再打开文件句柄（每个文件至多 16 个），不再在一个句柄上逐个排队：32 个线程共用一个读取器做 64 KiB 读取时，DEFLATE 压缩镜像由 3.2 GiB/s 升到 11.8 GiB/s，单遍读完未压缩镜像由 3.8 GiB/s 升到 13.3 GiB/s；单线程读取未压缩镜像约快 2.7 倍，压缩镜像约快 17%。读出的字节不变。
- VDI 读取更快：Windows 上不再每次读取都映射一次文件视图，改用与 QCOW2 相同的读取方式，很多线程共用一个读取器时按需再打开文件句柄（每个文件至多 16 个），不再在一个句柄上逐个排队。单线程做 64 KiB 读取由 1.9 GiB/s 升到 5.3 GiB/s；32 个线程共用一个读取器做 64 KiB 读取由 1.4 GiB/s 升到 15.2 GiB/s，单遍读完镜像由 2.1 GiB/s 升到 13.7 GiB/s。读出的字节不变。
- 稀疏 VMDK 的大块读取把分卷中前后相接存放的 grain 合并为一次读取，此前每个 64 KiB grain 各定位、读取一次；快照链中由同一层提供的相邻 grain 也一并读取。在全部分配的 1 GiB 稀疏 VMDK 上 16 MiB 顺序读取约快 1.25 倍，检材内的 VMDK 每次读取经父检材的调用随之减少，读出的字节不变。
- AD1 文件读取更快：相邻数据块的压缩字节一次读入，每块一次解压，从块首开始的读取直接解压进目标缓冲区；至少 2 MiB 的读取分成至多 4 个任务并行解压，导出与哈希大文件时 16 MiB 读取约快 3 倍。btrfs 与 APFS / HFS+ 压缩文件的 zlib 块也改为一次解压，约快 5%。很多线程同时读取时，解压器与读取缓冲按线程复用，不再在进程堆上互相排队：32 个线程各做 1 MiB AD1 读取由 7.4 GiB/s 升到 12.5 GiB/s；APFS / HFS+ 的 zlib 与 LZFSE 压缩文件、btrfs 的 zlib 与 zstd 区段同样如此，此前 32 个线程解压 12 KiB 的 zlib 小文件（4.6 GiB/s）或 128 KiB 的 zstd 区段（1.5 GiB/s）比 8 个线程还慢，现在分别为 15.2 GiB/s 与 6.4 GiB/s，1 MiB 的 LZFSE 文件由 2.6 GiB/s 升到 12.0 GiB/s，单线程解压 LZFSE 约快 1.6 倍。应用中很多线程共用一个 AD1 读取器，Windows 上各分段现在按需再打开文件句柄（每段至多 16 个），不再在每段的一个句柄上逐个排队：32 个线程共用一个读取器做 64 KiB 读取由 2.5 GiB/s 升到 9.5 GiB/s，做 1 MiB 读取由 6.2 GiB/s 升到 12.5 GiB/s。读出的字节不变。
- NTFS 中 WOF（Compact OS / `compact /exe`）压缩文件的读取不再为每个块重新打开 `WofCompressedData` 流并逐块读两项偏移：每次读取打开一次，偏移表按 16384 项成批读入缓存，相邻块的压缩字节一次读入，整块直接解压进目标缓冲区。读出的字节不变。
- 全局搜索更快，计算用到全部 CPU 核：扫描线程数取全部逻辑核（此前最多 16 个）。以计算为主的搜索（多个关键词、多种编码、正则，或读取主要是解压的 E01）全部线程同时扫描；以读盘为主的搜索只让十来个线程同时扫描，避免并发读取过多时把时间耗在系统内核里——程序按扫描线程的工作时间与实际用掉的 CPU 时间之差判断它们是在计算还是在等待。文件内容直接读进各线程复用的 1 MiB 扫描窗口（NTFS、ext2/3/4 与未分配空间），不再经文件系统缓冲区多拷贝一次，小文件也不再按 64 KiB 的缓存块整块读入；全零的窗口不做匹配，纯关键词搜索不读取 NTFS 的稀疏段与未初始化尾部、ext 的空洞（每个 NTFS 卷的 `$BadClus:$Bad` 与卷等长、几乎全稀疏）；关键词自动机改为四路并行扫描，并按数据逐窗口选择是否预筛，多个关键词时单核匹配约快 3 倍。搜索一开始就边列出范围内的文件边扫描，进度里的对象总数在头一两秒还会增长。在 Kali 的 ext4 卷上（VMDK，47.7 万个文件、18 GiB，已在系统缓存中），单个关键词的搜索由 3.8 秒降到 2.5 秒，5 个关键词由 4.6 秒降到约 2.8 秒，一条身份证号正则由 14.8 秒降到 9.1 秒；在一份 3.2 GiB 的 E01 上（LVM 上的 ext4，7.6 万个文件，已在系统缓存中）由 2.6 秒降到 0.84 秒；在 Windows 11 的 NTFS 卷上（VMDK，115 万个文件，镜像文件 220 GiB，未缓存）由 156 秒降到约 54 秒。命中、上下文与每文件计数不变。
- **破坏性变更**：插件包改用构建时从库导出的 `plugin.json`（描述格式 3、协议 3），`plugin.toml` 与 `schema.json` 不再读取；只有 `plugin.toml` 的插件包不加载并提示用 SDK 0.4 重新构建，它们写下的结果仍可读。插件必须带图标——插件本身一个，注册的每种记录类型各一个，只能是编译进库的 SVG（根元素带 `viewBox`，最多 32 KiB，不含脚本、样式表、内嵌图片、外部引用与 `currentColor`）；缺少图标的库不能导出描述，握手被拒绝。
- **破坏性变更**：`linuxinfo` 3.0.0 把单个分析器 `linuxbaseinfo` 拆为 14 个分析器（`system_info`、`timezone`、`users`、`groups`、`history`、`logins`、`login_failures`、`boot_times`、`network`、`usb`、`services`、`software`、`cron`、`recent`），各自运行、发布与重跑，子项选项 `items` 随之去掉；记录类型不变，此前收在隐藏字段 `extra`（其他属性）中的属性改为各自的隐藏字段。旧案件中 `linuxbaseinfo` 的结果保留可读，不会被新分析器替换；删除旧任务即删除它的结果。
- **破坏性变更**：CLI `results rows` 改为按记录类型读取：`results rows <记录类型> [--target 目标ID] [--analyzer 分析器] [--run 运行ID]… [--cursor 游标 | --all]`，检材里产出该类型的已发布运行合为一张表，`nextCursor` 固定所读的运行，其中一个被替换后续页以 `sourceChanged` 失败；每页 1–500 条，超出范围报错而不是截断；`--offset` 只用于 `--legacy`。`results ls` 改为平铺列表，每行是一个运行在一个目标上产出的一种记录类型，带告警数、补零的源字节与是否过期；读到的运行有其中任一项时退出码为 `2`。没有运行产出所读类型时以 `notFound` 失败，并列出能产出它的分析器及其最近的任务。`analyze run` 的参数改为 `<插件[/分析器,…]>`，`--system` 改为 `--target`。
- **破坏性变更**：IPC `analysis_result_tree` 的层级改为 检材 → 目标 → 分类 → 记录类型（节点种类 `evidence` / `target` / `class` / `result`，目标按 ID 归并），记录类型节点带 `analyzerName`；`sched_task_functions`、`plugin_list` 与 `plugin_inspect` 的分析器新增 `target` 与 `emits`，作用域 `system` 改为 `target`，`platforms` 去掉；`plugin_list` 新增 `detectors`；`sched_systems_list` 由 `sched_targets_list` 取代（系统带 `system` 详情，探测器找到的目标带 `parent`、`root` 与 `detector`）。新运行记下目标的类型（`os.linux`、`app.chrome`、`evidence`、`file`），此前系统记作 `system`、文件记作 `files`。
- ZIP 检材中的小米 / Android 备份加载时不再全部解码写成临时 TAR：首次加载（含不在案件中打开）只流式扫描备份来建立目录，读取某个备份内的文件时才解码该备份，含大量备份的手机 ZIP 加载更快，不再占用与备份等量的临时磁盘空间。TAR 截断或压缩尾部损坏的备份保留为原始文件。扫描 ZIP 目录期间也能取消加载。
- Docker 读取提速：磁盘镜像中的 Docker 容器首次展开时合并各层快约 25 倍（3.7 万个条目的容器由 2.6 秒降到 0.1 秒），重新打开案件后恢复容器的文件来源映射快约 5 倍，探测容器只读取共享目录的目录项；预览等在一次请求里先取属性再读内容时，容器文件不再为每一步重新打开宿主卷。Docker / OCI 镜像归档的压缩层并行解压（6 层、解压后 1 GB 的归档打开由 2.6 秒降到 1.1 秒），超过 16 MiB 的层解压到关闭即删的临时文件，不再整层留在内存里（同一归档的私有内存由约 1.4 GB 降到 0.1 GB 以下）。已分析过的容器在升级后首次展开时会重新合并一次。
- **破坏性变更**：卷索引改为每卷一个只读的列式文件（`evidence/<检材 ID>/volumes/<卷名>/index-<令牌>.lcx`），由卷遍历直接建成，不再先写 `.dirz` 快照再导入 SQLite 索引；写出的文件回读并完整校验后才发布。在 Windows 11 的 NTFS 卷上（VMDK，130 万个条目），从遍历到写出索引由约 24 秒降到约 4.6 秒（其中遍历约 4.1 秒），索引占用的磁盘空间由 2.16 GiB 降到 219 MiB。同一卷上，全显按大小排序的第一页由 471 毫秒降到 17 毫秒，四个关键词的筛选由 214–447 毫秒降到约 78 毫秒，在最大的目录（22 万个条目）里连续翻 60 页由 10.9 秒降到 0.2 秒，`find "*.sys"` 这类按名查找由 49 毫秒降到 7 毫秒。早期版本建立的卷索引不再读取：升级后首次打开案件时它们被删除，检材加载后重新建立；原始检材缺失的案件，在恢复检材之前不能再离线浏览。索引文件写不出来时（如磁盘已满），索引留在内存中继续供浏览与查询，案件管理中标为「未保存」，CLI `volumes` / `index ls` 的状态为 `unsaved`（原来的 `building` 状态去掉），关闭案件后需要重建。

### Removed

- **破坏性变更**：文件列表的 NTFS 树图视图移除：筛选条不再有「列表 / 树图」切换，表格空白处的右键菜单不再有「切换到树图」，后端命令 `fs_size_tree` 一并移除。
- **破坏性变更**：文件系统插件（冻结的 `fs.*` / `source.*` 方法）连同插件的共享实例、未知分区的插件探测与 IPC `plugin_restart` 一并移除；「设置 → 插件」不再有「重置」与运行状态，SDK 去掉 `Plugin::filesystem`、`FileSystemParser` 与 `Source`，声明了 `filesystems` 的 `plugin.json` 不再加载。工作区与插件市场中没有插件包使用它。

### Fixed

- iOS 文件系统提取包优先按系统版本文件识别，避免包内路径的备份关键词导致误判。
- Windows 安装版与便携版启动时不再记录「IPC custom protocol failed」警告：内容安全策略只放行 `https://ipc.localhost` 与 `https://asset.localhost`，而窗口实际使用 `http://` 源，前后端调用因此全部退回较慢的 postMessage 通道（二进制结果按 JSON 数组传输）。同一原因使视频、音频预览报「内置播放器无法解码」，大于 16 MiB 的文档预览无法加载，现已恢复。
- Docker / OCI 镜像归档：层里缺少父目录条目时（部分构建工具只写改动的文件），其中的文件现在能从目录树打开；硬链接显示目标文件的大小；上层用文件替换目录时，低层目录里的文件不再残留在合并视图中。
- 磁盘镜像中的 Docker 容器：设备号采用新编码的字符设备不再被当作 whiteout 删除低层路径。
- 用 `pvresize` 调整过大小的 LVM 物理卷可以打开了。卷组中的 PV 调整大小时只改写文本元数据，PV 标签仍记录调整前的设备大小：缩小 PV 与分区后，标签记录的大小超过分区，分区打开时报「LVM PV size exceeds source partition」；扩大后（如 `growpart` 加 `pvresize`），文本记录的 PE 区超出标签记录的大小，报「LVM text PE geometry disagrees with physical volume header」，跨检材组装的逻辑卷同样失败。现在以已提交的文本元数据为准，只要求物理扩展区全部落在分区内；超出分区的 PV（检材截断，或分区只是阵列的一个成员）仍然拒绝读取。
- LVM 逻辑卷的文件只在所在分区的索引中出现一次：逻辑卷不再单独建立快照与索引。此前 CLI 对逻辑卷内的地址执行 `index build` 会另建一份逻辑卷索引，之后全局搜索与 `find` 把这些文件扫描、列出两遍，按分区勾选的全局搜索也会连带这份索引。CLI 的 `index build` / `index rm` 现在作用于该分区的索引；`find` 在含逻辑卷的检材上不再以「没有可查询的已发布索引」失败，`find --under` 与 `grep` 可以限定在逻辑卷内，此前 `grep` 在逻辑卷范围内不扫描任何文件。
- 在某个目录下「列出所有子目录中的文件」时，关键词与路径筛选按相对该目录的路径匹配。此前有索引时按卷内完整路径匹配，该目录之上的目录名含有关键词时，其下的全部文件都算作命中，与没有索引时的结果不同。
- 区分大小写的卷上，名称只差大小写的两个同级目录在全显与搜索范围中不再互相包含对方的文件。

## [1.5.0] - 2026-11-28

### Added

- 新增 Windows ARM64、macOS 与 Linux 发行包：Windows ARM64 提供桌面安装程序和 CLI ZIP；macOS 15 或更新版本（Apple Silicon 与 Intel）提供桌面 DMG 和 CLI 压缩包；Linux x64 与 ARM64（glibc 2.39 或更新，如 Ubuntu 24.04）提供桌面 AppImage 和 CLI 压缩包。各包附带推理组件和内置 `linuxinfo` 插件。Python 读取库 `lovelycarve` 在 PyPI 上同样提供这六个平台的 wheel（CPython 3.10+），此前只有 Windows x64。ONNX Runtime 没有 Intel Mac 的预编译库，该平台的推理组件不识别文件类型。
- 新增只读文件系统：HPFS、VxFS（layout 2–4）、AIX JFS1、UnixWare BFS、UFS1（4.4BSD）、Reiser4（Format40，含 ctail 压缩簇）、GFS1、OCFS1、VMFS 5 / 6、HAMMER（含已登记快照）、HAMMER2（含 PFS）、QNX ETFS、QNX EFS（F3S）、LittleFS 2.0 / 2.1、SPIFFS、Macintosh MFS（含 Disk Copy 4.2 镜像）、Xbox XDVDFS 与 FATX / XTAF。它们与其他文件系统一样浏览、预览、哈希、按范围读取和导出，CLI 地址照常使用；能力与限制见[格式说明](docs/formats/README.md)。
- 跨镜像的 Btrfs、bcachefs、ZFS 池、APFS Fusion 与跨盘 VMFS 卷：加载全部成员后由 RAID 自动检测（CLI `raid detect`）组装，成员缺失、重复或提交不一致时拒绝组装。
- APFS 原生软件加密的卷可用密码或个人恢复密钥解锁：桌面端在「解锁加密卷」中选择容器与卷，CLI `unlock` 按分区识别 APFS，地址给容器下列出的卷，或给容器并用 `--logical-volume` 选卷。卷在现有检材内解锁，整盘导出保留源密文；`encryption` 列出各卷的加密与解锁状态，`volumes` 把仍有加密卷锁定的容器显示为锁定。
- APFS 历史快照可按事务浏览、读取和导出（需要检材原始字节）。
- UDF 读取 metadata、虚拟（VAT）与 sparable 分区映射；CramFS 读取 v1、512 字节引导填充、扩展块指针与 XIP 卷；HFS 包裹卷中的 HFS+ / HFSX 直接打开内层目录；ZFS 读取大 dnode，并校验 vdev 标签与 uberblock。
- CLI 支持 `--jq <表达式>`，可在本地筛选、排序、统计或重组 JSON 结果，无需另外安装 jq。
- 官方插件发布页可以在桌面版打开指定插件版本。LovelyCarve 自动下载当前平台的插件包，检视确认后安装到用户插件目录。
- 官方[插件发布页](https://lovelyteams.github.io/LovelyCarve-Plugin-Site/)沿用桌面版的界面样式，提供 `.lcpkg` 下载、运行平台、版本和 SHA-256。一键安装按浏览器所在的系统给出桌面版会安装的版本，没有该系统的插件包时不提供。页面适配手机屏幕，浅色与深色主题默认跟随系统，也可手动切换。
- 解锁后的 BitLocker 卷按卷首识别文件系统：BitLocker To Go 卷中的 FAT / exFAT 可以浏览，卷内的 NTFS 卷影副本与盘符还原也照常可用。卷影副本、盘符还原和树图同样覆盖 LUKS、VeraCrypt 中解锁出的 NTFS。
- 打开含锁定加密分区的镜像时，「检测到加密分区」提示覆盖 BitLocker、LUKS 与 FileVault 2。
- VeraCrypt / TrueCrypt 解锁支持密钥文件（文件与文件夹，可只用密钥文件）、BLAKE2s-256 与 Argon2id 密钥派生、Camellia 与 Kuznyechik 及其级联、卷内嵌的备份卷头，以及系统加密：从磁盘第 62 扇区读取卷头，在被加密的系统分区上原位解锁，或把整盘读成明文的新检材；暂停的系统加密按 VeraCrypt 的方式读取并提示「加密未完成」。「卷头」「密钥派生」可缩小搜索范围，结果给出所用卷头、PRF、迭代次数与算法。
- KeePass 密码库（`.kdbx`，或以 KDBX 签名开头的改名文件）的原类型视图：无需密码即可查看外部头部与密钥派生参数；用主密码、密钥文件（同目录检材文件或主机文件）或转换密钥解密后，浏览群组与回收站、条目与全部字段（受保护字段默认遮蔽）、字段引用解析结果、历史版本及其改动、附件内容、自定义数据与已删除对象。读取器 `kdbx-reader` 是 pykeepass 读取部分的纯 Rust 改写，支持 KDBX 3.x / 4.x、AES / Twofish / ChaCha20、AES-KDF / Argon2d / Argon2id，校验头部与每个数据块。CLI `inspect` 识别 KDBX，`--password`、`--keyfile`、`--transformed-key` 解密。
- `lovelycarve://` 链接：文件列表与树图、全局搜索命中、时间线文件事件和分析记录的右键菜单可复制指向该处的链接，CLI 用 `case link [路径] [--offset <字节>] [--length <字节>]` 生成。点击链接即打开对应案件与检材，在文件列表中选中该文件并打开预览，带字节范围时在十六进制视图中高亮；另一个案件已打开时先确认切换。链接按案件 uid、检材 ID 与节点 ID 指向位置，不含主机路径。已有窗口运行时，链接交给打开着该案件的窗口或空闲窗口，多个窗口仍可同时运行。安装包注册该协议，便携版与开发版启动时为当前用户注册。
- 插件市场（「设置 → 插件市场」，CLI `plugin market`）：浏览官方插件发布页索引中的插件、版本与安装状态（未安装、可更新、已安装更新版本等），安装或更新任一版本。下载按索引列出的大小与 SHA-256 校验，插件包的 ID 与版本必须与索引一致，确认检视结果后才安装；只读取官方索引，没有其他索引源、镜像或回退。`plugin market index <目录> --title <标题>`（`just market-index`）为一个目录的 `.lcpkg` 生成 `index.json`，从库文件头识别平台。
- 安装插件包前先检视：「安装插件包…」与 CLI `plugin install` / 新增的 `plugin inspect` 先读出插件 ID、版本、说明、发布者、许可证、权限、分析器和压缩包与库文件的 SHA-256，标出新安装、升级、降级、重新安装或「同版本号的不同构建」，确认后才安装；安装前暂存的库在插件进程中先通过启动校验，失败时已安装的版本保持不变。不能安装的原因（内置插件、缺少当前平台的库、检视后被修改、库未通过校验、旧版本仍在使用等）分别说明，并附原始诊断。
- 插件清单可声明 `description`、`publisher`、`license`（`plugin.description` 键翻译说明），插件包可带 `README.md`；「设置 → 插件」显示说明、发布者与许可证，详情中可展开说明文档。
- 分析运行的审计记录任务实例加载的插件库文件的 SHA-256（「分析结果」的运行信息与 CLI `results run` 的 `librarySha256`），同版本号的不同构建因此可以区分。
- 插件 SDK 的测试工具 `TestRun::snapshot()` 把一次运行的全部输出写成稳定文本，供 `insta` 快照测试；`linuxinfo` 用它覆盖整次运行。
- 分析结果表格可按列值筛选：列头的漏斗列出该列在当前搜索与其他筛选下的值和记录数，可勾选多个值（同列为或，跨列为且），筛选在后端执行，翻页、排序与 CSV 导出都按筛选后的结果；CLI `results rows` 新增可重复的 `--filter 列=值`，新增 `results facets` 列出一列的去重值。
- 任务中心的「快速分析」可在提交前编辑所选插件声明的分析器选项：底栏上方按插件列出，同一插件各分析器声明一致的选项只填一次，每个分析器只收到它声明且改动过的选项，此前只能按默认值运行。
- Vim 交换文件（以 `b0VIM ` 开头的 `.swp` / `.swo` 等，不看扩展名）的原类型视图：显示正在编辑的原文件、Vim 版本、用户、主机、进程号、inode 与修改时间，按原文件的语法高亮列出从数据块恢复的未保存行，可高亮关键词并复制全部行；没有数据块时标为疑似加密。
- SQLite 浏览器的「已删除记录」对 SQLCipher 加密库同样读取同目录的 `-wal` 与 `-journal`：用解锁数据库的密钥解密后雕刻未检查点的 WAL 帧、比对回滚日志中最后一个事务前的页面，此前这两类文件被跳过。无法解密的页面不参与，结果中注明数量。

### Changed

- 只读挂载改为在运行时加载 Dokany 的 `dokan2.dll`：先找 Dokany 安装在 System32 中的库，再找程序目录，不再在链接时依赖它。未安装 Dokany 时程序照常启动，挂载时分别报告缺少库或驱动；Windows ARM64 安装 Dokany 后同样可以挂载。Windows x64 安装包仍附带 `dokan2.dll`，供只装了驱动的系统使用。
- CLI `system` 的 `dokanMount` 改为报告当前能否挂载（Dokany 库可加载且驱动应答），新增的 `dokan` 给出库路径与版本、驱动版本或不可用的原因；此前它只表示构建是否支持挂载。
- **破坏性变更**：插件清单的 `version` 必须是语义化版本（如 `1.2.0`），否则插件包不会加载。
- **破坏性变更**：IPC `plugin_install` 必须带检视结果中的 `sha256`；CLI `plugin install` 需要确认（`-y`）。
- **破坏性变更**：检材的 `records.db` 结构升到第 2 版（运行记录库文件的 SHA-256）；旧版本生成的插件结果库不再打开，需从案件移除该检材后重新添加并重新分析。
- BitLocker、LUKS、VeraCrypt 与 FileVault 2 共用一条解锁路径：桌面端在同一张表单中选择格式、区域与凭据并统一提交，所有解锁都在任务中心后台进行、可取消；BitLocker 的用户密码、恢复密钥、内存镜像 VMK 与其他密钥（BEK、VMK、FVEK / TWEAK、明文密钥）是这张表单的凭据选项。锁定的加密分区行只有一个「解锁」按钮，解锁后按明文文件系统显示，并标出「BitLocker 已解锁」等标签。
- VeraCrypt 只能解锁大小为检材扇区整数倍的区域：弹窗不再列出其他区域，CLI 与后端以 `invalidInput` 拒绝。
- 桌面端去掉解释性文字：弹窗副标题、表单提示、选项卡片说明、空状态说明和通知正文只保留对象、数值、真实错误与完整性告警，输入格式错误时才显示字段提示；原先的用法说明移入[使用指南](docs/USAGE.md)。
- 解锁后的整盘导出统一由镜像头部「导出源镜像」（CLI `evidence export <别名> --unlocked`）完成，BitLocker 分区行的单独导出已移除。
- VeraCrypt 头部搜索在全部核心上并行派生密钥，先尝试单一加密算法所需的密钥，可随时取消，任务中心显示派生进度；默认同时尝试标准卷与隐藏卷，与 VeraCrypt 挂载时一致。解锁后按偏移读取，密钥扩展只做一次，大范围读取并行解密，多个读取不再互相等待。
- **破坏性变更**：IPC 的 `encrypted_volume_unlock` 改用 `credential`（按 `kind` 区分的凭据）并接受 `scheme: "bitlocker"`；`ImageInfo.unlocked_partitions` 改为 `{ id, scheme }` 列表；`bitlocker_metadata` 更名为 `bitlocker_inspect`；`bitlocker_status`、`bitlocker_unlock`、`bitlocker_unlock_with_vmk`、`bitlocker_export_decrypted_image` 与 `bitlocker-unlock-progress` 事件已移除。
- **破坏性变更**：CLI 的 BitLocker `unlock` 与其他格式输出同样的结果（`path`、`scheme`、`cipher`、`image`、`volumeKey`；VMK 派生的恢复密码在 `recoveryPassword`），锁定的 BitLocker 分区列为 `unsupported:N`，`part:N` 仍可指向它；`volumes` 为所有解锁的加密卷显示格式与状态；`evidence export /<别名>/part:N` 已移除。
- **破坏性变更**：IPC `encrypted_volume_unlock` 的 VeraCrypt 选项 `hidden` 改为 `header`（`auto` / `normal` / `hidden` / `backup` / `system`），新增 `prf` 与 `keyfiles`，结果新增 `veracrypt`；CLI `unlock` 的 `--hidden` 改为 `--header hidden`，新增 `--header`、`--prf` 与 `--keyfile`。PIM 上限改为 VeraCrypt 的 2147468（系统加密 65535）。
- **破坏性变更**：IPC `fs_digest`、`fs_identify_type` 与 `fs_export` 必须带调用方给的 `taskId`（与 `fs_export_dir` 相同，`rpc` 调用也一样），作为任务运行，可用 `task_cancel` 取消；它们不进任务中心列表，启动时也不排队。单个文件的导出与目录导出一样写入案件审计（`task.started` / `task.settled`）。

### Fixed

- 多设备 Btrfs、bcachefs、ZFS 池、APFS Fusion 和跨盘 VMFS 只浏览一次：第一个成员分区打开整个文件系统，其余成员分区列为成员设备，不再各自重复显示同一棵目录树、重复建索引或在搜索与 `find` 中重复报告文件。
- CLI：交给案件后台进程的命令（一次性命令、`shell`、`batch`）按 Ctrl+C / Ctrl+Break 时以 130 退出，此前由控制台直接结束（退出码 0xC000013A）。后台进程放弃客户端已离开的请求：排队的不再执行，执行中的停止并取消它启动的任务，不再替已退出的客户端做完、一直占着后台进程。
- CLI 案件后台进程：两个带进度的请求重叠时，先开始的那个不再空转占满一个 CPU 核心、永不应答，并让之后的独占命令和 `case close` 一直等待。
- CLI：被中断的 `hash`、`identify` 与单个文件的 `export` 在下一个数据块处停下。此前它们无法取消：案件后台进程替已退出的客户端读完整个文件，单个文件的导出仍写出目标文件；没有后台进程时 Ctrl+C 要等它们最多 10 秒才退出。
- CLI 案件后台进程：`case close` 等待独占命令（导出、解锁、`tasks wait` 等）结束期间，后台进程照常应答，不再停止接受连接、让 `case open` 超时或让其他命令一直等到它退出；这期间到达的命令以 `caseBackendClosing` 立即失败。
- CLI 案件后台进程：重叠的请求各自收到自己任务的进度，后开始的请求不再夺走先开始的请求的进度，`--events` 也不再混入其他请求的任务事件。
- CLI 案件后台进程：停止读取的客户端不再占住后台进程的工作线程。进度在有界队列中等待，客户端读取跟不上时丢弃较新的进度事件，结果照常送达。
- CLI `plugin ls` 的文本输出列出插件包（此前表格为空）。
- 插件包中的条目若是 Windows 设备名（如 `locales/CON.toml`）、带保留字符或以点、空格结尾，或同一路径出现两次，安装时拒绝，不再写出这样的文件。
- 插件包的 `plugin.toml`、`schema.json` 与 `locales/*.toml` 以 UTF-8 BOM 开头时（Windows 记事本与 PowerShell 常这样保存）照常加载，不再报 TOML / JSON 解析错误。
- VeraCrypt：设置了 PIM 的 RIPEMD-160 卷按 `15000 + 1000·PIM` 次迭代派生（此前误用系统加密公式），TrueCrypt 卷按 TrueCrypt 自己的迭代次数派生，二者此前都无法打开；就地加密完成的卷、4096 字节扇区的卷和卷头版本 3–4 的 TrueCrypt 卷不再被拒绝。

## [1.4.0] - 2026-11-23

### Added

- 文件列表的预览可同时打开同一检材的多个文件：单击文件在预览位查看，双击、Enter 或菜单「预览」保持打开，勾选的多个文件可一次各开一个标签页。打开的文件不随目录切换关闭，切回时保留视图、搜索与滚动位置；每个检材记住自己打开的文件。
- 案件操作审计记录案件检材上的任务：哈希、导出、恢复、搜索、时间线、快照等任务开始时记 `task.started`，结束时以 `task.settled` 记录结局、对象与计数；案件先关闭或进程中断的任务保持未完成，不补写结束时间。
- 带索引的 BCP ZIP 可直接导入案件。导入结果进入桌面端「分析结果」与 CLI 的通用分析结果命令，并保留记录来源。
- VHDX 差分盘可按相对路径只读打开父链。逐层校验父盘身份与几何，并将所有父盘纳入检材指纹和源变化检测。

### Changed

- **破坏性变更**：重新设计 `lovelycarve-cli`，旧命令不再可用，也不提供别名。
  - 检材内的位置统一写成地址：`/` 列出检材，`/<别名>` 列出分区与卷，`/<别名>/<卷>/<路径>` 指向文件，`/<别名>/@<节点 ID>` 按 ID 指向节点；别名保存在案件中。`--path`、`--node-id`、`--parent-id` 与会话上下文（`context set` / `context use`）不再使用，shell 中用 `cd` / `pwd`。
  - 读取检材内容用 `ls`、`tree`、`stat`、`cat`、`text`、`strings`、`hash`、`identify`、`streams`、`export`、`find`、`grep`，其余命令为「名词 动词」；没有专门命令的后端功能用 `rpc <后端命令> --body <JSON>` 调用，`rpc --list` 列出全部。
  - 结果默认输出文本，`--json` 输出 JSON：`--json=字段` 取代 `--fields`，文件内容为 `{"encoding":"hex","data"}`，错误为标准错误上的一行 JSON，进度关闭。`--with-source`、`LOVELYCARVE_AGENT` 和按编码代理环境变量切换输出的行为已移除。
  - 命名常驻会话（`sessions …`、`--session`）改为每个案件一个后台进程：`case open` / `case close`，之后指向该案件的命令自动交给它执行。没有后台进程时，解锁、手动组装、雕刻、卷影副本和挂载等只在进程存活期间有效的命令以 `needsBackend` 拒绝。
  - JSONL `session` 改为 `batch`：每行请求是命令行本身，`{"id":…,"argv":[…]}`，`argv` 中可用 `$ref` 引用先前的结果。
  - 密码与密钥不再接受命令行上的明文：用 `@文件`、`-`（标准输入）或在终端中输入。删除确认的 `--force` 改为 `-y`；`--image` 只接受检材路径；`.env` / `.env.local` 及 `LOVELYCARVE_IMAGE`、`LOVELYCARVE_SESSION` 不再读取。
  - LUKS、VeraCrypt 与 FileVault 的 `unlock` 默认把明文接在源检材上，`--new-image` 生成独立的解密检材。`find` 列出范围内没有卷索引的卷并以 2 退出，没有任何索引时以 `indexUnavailable` 失败。
  - 常用命令对照：`images open` → `evidence add`，`images get` → `evidence show`，`images hash` / `images export` → `evidence hash` / `evidence export`，`files list` → `ls`，`files tree list` → `tree`，`files get` → `stat`，`files read` → `cat`，`files text get` → `text`，`files hash` → `hash`，`files export` / `files directories export` → `export`，`files search` → `grep`，`indexes files list` → `find`，`indexes list` / `indexes create` → `index ls` / `index build`，`cases create` → `case new`，`bitlocker unlock` / `encrypted-volumes unlock` / `ios-backups unlock` → `unlock`，`bitlocker metadata get` / `filevault get` → `encryption`，`raid detect --image-ids` → `raid detect --member`，`carve scans create` / `carve scans export` → `carve start` / `carve export`，`plugins tasks create` → `analyze run`，`analysis records list` → `results rows`，`timezones get` / `timezones set` → `tz` / `tz set`，`system get` → `system`。
- 文件预览可放在列表右侧或下方；工作区较窄时自动放在列表下方，不再覆盖文件表。
- 文件列表、目录树、预览标签页和详情面板的文件图标换成一套 16px 线性图标：按文件名和后缀区分常见编程语言、脚本、配置、日志、字体和锁文件；可执行文件、压缩包、表格、邮件和数据库各有专门图标（可执行文件不再显示为齿轮，CSV 显示为表格），展开的目录显示为打开的文件夹。分区、未分配空间、NTFS 命名数据流、ReFS 快照、符号链接和 Docker 视图的图标按同一网格重绘，各类别的颜色不变。
- 调整其余含义不准的图标：时间线改用甘特图、文件恢复改用恢复箱，分析结果、时间线与文件恢复页的起始图标与侧栏一致，「快速分析」按钮统一为闪电；RAID 在添加检材、检材信息、案件管理与 RAID 检测中统一为磁盘阵列，雕刻范围的「分区间隙」与文件树一样画虚线方框；快速分析的系统图标中 Android 改为 Android 头像，鸿蒙改为手机，Windows 与 ESXi 不再与「应用」「系统」分类共用图标；插件时间线事件改用插件图标，ELF / Mach-O 报告与 PE 一样用二进制图标，结构视图的「适应窗口」改为取景框，源镜像不可用时显示断开连接。
- 重新设计原类型视图：视图切换与当前视图的工具合成一行，查找栏按查找按钮或 Ctrl+F 打开；真实类型识别、文件大小、文本编码与翻页移到底部状态栏。CSV、JSON / YAML / XML、SQLite、Realm 和 ZIP 不再各自叠一层工具条；面板较窄时 SQLite / Realm 的表清单收进下拉框，ZIP 成员树与成员预览上下排列。PE / ELF / Mach-O / ar / GGUF 报告改为平铺分节，加载、出错和不支持的状态统一给出原因与下一步。
- 原类型视图新增 CHM、UMD、FB2 电子书，HEIC / HEIF、TIFF、JPEG XL 图片，以及韩文（HWP / HWPX）、WordPerfect 和 dBASE 文件，经 Flyfish File Viewer 渲染。
- Magika 文件类型识别和 OCR 移入随程序分发的推理组件 `lovelycarve_inference.dll`，ONNX Runtime 与模型随组件在首次使用时加载：Windows CLI 从约 52 MB 降至约 30 MB，桌面主程序同样减少约 22 MB；主程序和 CLI 启动时不再加载 DirectML、D3D12 与 DXGI。安装包、便携包和 CLI 包把组件放在主程序旁；CLI `system` 的 `components.inference` 报告组件能否加载及其 OCR 执行方式。
- 从源码构建时，OCR 改由推理组件的 `ocr` / `ocr-cuda` 特性开启（`just build-components --features ocr-cuda`），后端 crate 不再提供这两个特性；`*-full` 配方的用法不变。
- BCP 分析结果按应用、账号和记录类型浏览，并显示各分组的删除数和总数。
- 桌面端在「卷与分区」的同一弹窗中解锁 BitLocker、LUKS、VeraCrypt 和 FileVault 2，分区行可直接预选对应卷。
- 卸载检材时先等它的任务停下（最多 5 秒）再释放临时文件、插件卷与挂载，任务中心不再残留已卸载检材的历史。
- 文件列表开启「隐藏空目录」后仍按页读取：空目录改由后端依据卷快照或索引判定，当页与总数同时排除，不再把整个目录逐页读入前端再过滤；索引上的子树判定改为单连接批量查询。快照尚未覆盖、无法判定的目录先保留显示，不再逐个实时探测子项数来隐藏。
- 目录树展开改用后端分页：排除已删除项、目录优先并按名称自然排序，大目录只读取到前 300 个文件。
- 文本预览只从后端取编码检测结果（新命令 `fs_preview_text_encoding`），用已读取的预览字节在前端解码，不再重复传输解码后的文本；NTFS 命名流预览命令 `fs_stream_preview` 改为返回二进制数据。
- 后端错误码改由错误的类型确定，不再根据报错文字推断，报错文字本身不变：检材结构损坏报 `corruptData`（以往常被标成 `invalidInput` 或 `resourceLimit`），主机上文件不存在、拒绝访问分别报 `notFound`、`permissionDenied`，任务在任何环节被取消都报 `cancelled`。
- CLI 自己执行的读取命令（如 `cat`、`strings`）失败时报告与后端命令相同的错误码，不再一律为 `operationFailed`；CLI 内部错误改报 `internal`，主机 I/O 错误按类型报 `notFound`、`permissionDenied` 等，不再一律为 `io`。
- Python 读取库在检材、节点或源镜像不存在时抛 `FileNotFoundError`，主机拒绝访问时抛 `PermissionError`，两者都是 `OSError` 的子类。
- 从源码构建需要 Rust 1.100 或更新版本。
- 从源码构建需要 Bun 1.4.5 或更新版本；Vite、Vitest、vue-tsc 与 Tauri CLI 即使系统装有 Node.js 也在 Bun 上运行。

### Removed

- 移除 DSH 取证模式：不再提供 `integrations/dsh-lovelycarve/` 及 `just stage-dsh`、`just test-dsh`，编码代理直接按 CLI skill 调用 CLI。CLI skill 不再含 forensic-board 看板集成。
- 安装包、便携包和 CLI 包不再附带 `libcrypto-4-x64.dll`：OpenSSL 已静态链接，没有程序再加载它，每个包少约 7 MB。

### Fixed

- 分区签名恢复会继续检查残留引导标记后面的 ext 超级块，并核验 NTFS 的首个 `$MFT` 记录与 APFS 对象映射，避免把孤立标记或检查点当作卷。
- 镜像缺少分区表时，打开检材可按文件系统签名找回完整的 NTFS、ext2/3/4 与 APFS 卷；操作系统及平台识别会逐个探测 APFS 容器内的卷。
- 使用 Cargo 1.100 及更新版本时，带 OCR 的完整构建不再因 ONNX Runtime 构建脚本按旧目录层级拷贝 DLL 而失败；CUDA / TensorRT 执行提供者与 DirectML DLL 重新放在推理组件旁。
- 锁定的案件在后端拒绝添加检材和删除卷索引：CLI 的 `evidence add` 不能再把新检材加入锁定案件，`index rm` 也被拒绝；全部锁定拒绝统一使用错误码 `caseLocked`。

## [1.3.0] - 2026-11-07

### Added

- CLI 与 DSH 新增结构化帮助、合法参数和显式修正请求；来源封装绑定实际检材及 SQLite 主键，超限读取保留原页重试位置；DSH 看板流程跟踪真实提交和回读。
- 卷列表显示父索引与逻辑卷子树的覆盖关系；索引查询明确区分缺失/截断索引与完整查询的零命中。

- CLI skill 与 DSH 取证模式新增 forensic-board MCP 解题流程：逐题提交并回读答案，及时共享跨题线索、检材归属与验证边界，支持写入失败后的去重恢复。
- DSH 模式新增 `lovelycarve` 结构化工具，复用命名 CLI 会话，保留 DSH 执行策略、取消、错误、警告及分页来源；超大或截断的输出明确失败。调查默认先建案、等待并核验卷索引，再开始分析。
- CLI 支持用 `LOVELYCARVE_AGENT=1` 显式启用代理输出，供 DSH 等调用方获取 JSON 错误、警告及小页结果，并关闭终端颜色和交互提示；`system get` 报告实际模式。
- DSH 取证模式纳入源码维护，支持 `just stage-dsh` 同步提示词、CLI skill 和运行库；按问题选取最小检材范围，避免无需求的整盘哈希、重复装配和将离线安装信息误作运行态证明。
- `raid detect --image-ids` 可按已加载源检材限定 RAID/LVM 检测，隔离克隆主机的相同 UUID 与组装缓存；帮助和补全仅向列表查询展示可用的 `--fields`。

- 镜像信息页可手动指定检材平台：自动识别有误或没有识别出平台时，从平台列表中选择；选择保存在案件中，优先于自动识别，重新识别也不覆盖，选「自动识别」即恢复自动结论，案件锁定时不可修改。案件管理器标出手动指定的平台，CLI 对应 `images platform set <平台|auto>`。

- 新增 DJI 无人机系统自动识别：联合校验设备厂商、固件属性及飞行 / 导航服务，镜像信息页显示无人机与 DJI，系统列表保留固件版本、设备代号及 Android 基础版本，支持 `dji` 平台的系统分析插件。

- 独立文件预览窗口新增置顶按钮，可切换保持在其他窗口上方。

- 文件名索引查询新增 `filter.nameGlob`，支持忽略大小写的 `*`、`?`、字符组与范围通配，在匹配结果上分页；可与目录前缀、扩展名和类型条件组合。CLI skill 默认先新建案件、加载检材并检查索引就绪，再按文件名查找线索。
- 新增纯 Rust bcachefs 单设备只读读取：复用 MIT 读取器，支持子卷 / snapshot、硬链接、reflink、压缩、校验、稀疏 / unwritten 和纳秒时间；接入浏览、范围读、哈希、导出、目录快照及 CLI，保持不同历史视图中的同号 inode 内容独立。

- 新增纯 Rust NILFS2 2.0 只读读取：支持双超级块、日志 CRC、DAT / 分配位图、direct / B-tree、硬链接、稀疏文件及纳秒时间；接入当前提交视图的浏览、范围读、哈希、导出、快照和 CLI，独立读取器另支持保留的历史检查点；dirty / recovery 状态明确拒绝。

- 新增纯 Rust OCFS2 0.90 只读读取：支持分配链与位图、内联 / 索引目录、extent 和多叶 refcount、稀疏 / unwritten、reflink 与扩展属性；接入浏览、范围读、哈希、导出、快照及 CLI；活动 slot 和需要日志恢复的卷明确拒绝。

- 新增纯 Rust GFS2 1801 / 1802 只读读取：支持资源组位图、stuffed / exhash 目录、定高指针树、硬链接、稀疏文件、纳秒时间和内外联属性，接入浏览、范围读、哈希、导出、快照及 CLI；检查全部日志，拒绝需要重放的卷。

- 新增纯 Rust BeFS（BeOS / Haiku BFS）读取：复用并加固现有 Rust 代码，支持大小端、四种块大小、多组位图、B+tree、全部 run 寻址层级及内外联属性；接入浏览、范围读、哈希、导出、快照及 CLI 命名流；日志未清空明确拒绝，原生官方镜像及独立系统包用于验证。

- 新增纯 Rust Amiga OFS / FFS（DOS0–7）只读支持：复用现有 Rust 库，支持原生 RDB 多块几何、Latin-1 / 长名称、硬链接与本地 50 Hz 时间，接入浏览、范围读、哈希、导出、自动目录索引及 CLI；dirty 卷和 BADB 重映射明确拒绝。

- 新增纯 Rust ReiserFS 3.5 / 3.6 读取：复用并加固现有 Rust 代码，覆盖两种超级块 / 位图布局、混合键、多层树、硬链接、尾部打包与稀疏块；接入浏览、范围读、哈希、导出及自动目录索引，dirty 卷明确拒绝；Reiser4 仍为独立待支持格式。

- 新增纯 Rust Linux JFS2 读取：复用并加固现有 Rust 代码，支持四种分配块大小、多 IAG、内联 / 外部目录和目录索引、硬链接、长符号链接、EA 分配、稀疏 / 未写入 extent 及纳秒时间；接入浏览、范围读、哈希、导出和自动目录索引，dirty 卷明确拒绝。

- 新增纯 Rust 传统 HFS（Mac OS Standard）读取：复用并加固现有 Rust 解析器，覆盖碎片化 catalog / overflow extents、MacRoman 名称及 data / resource 双分叉；接入浏览、范围读、哈希、导出、自动目录索引和 CLI 命名流；本地日期保留无时区语义。

- 新增纯 Rust Minix V1 / V2 / V3 文件系统读取：覆盖五种目录布局、大小端元数据、位图校验、全部间接层级与多 block zone，接入浏览、范围读、哈希、导出和自动目录索引；与固件 MINIFS 独立显示。

- 新增纯 Rust UDF 1.02–2.01 单物理分区只读浏览、范围读、哈希、导出和索引：复用并加固 lamfold-udf，校验描述符 CRC / 分区引用 / 数据边界，支持 FE / EFE、稀疏区与续链；VAT、sparable 和 Blu-ray metadata partition 等高级布局明确报错。

- 新增 PyO3 Python 读取库 `lovelycarve`，支持只读打开镜像与归档、浏览分区和文件系统、查询文件属性及按范围或文件对象读取字节；不提供案件、分析、搜索、雕刻或文件内容解析接口。
- 文件列表新增 NTFS 树图视图：按空间占用把当前目录画成嵌套矩形，面积为逻辑大小或文件数，可按距最新写入的时间着色，可计入已删除文件；滚轮朝指针连续放大，指针下的目录填满视图后再滚即进入，缩回原始大小后再滚返回上级，放大时显示更多名称；与列表共用导航、预览和右键菜单。数据由卷索引汇总，硬链接只计一次；CLI 对应 `files size-tree get`。
- 新增原生只读 QNX4 / QNX6 Power-Safe Rust 读取库：extent 链、大小端、MMI、CRC 代际选择、全部间接层级、长名与范围读，接入浏览 / 哈希 / 导出 / 索引和 CLI，使用 QNX 原生生成镜像及 TAR 独立验证。

- 新增 F2FS 与 EROFS 原生只读浏览、预览、哈希、导出和索引：F2FS 校验 checkpoint / NAT 与 inode 并读取内联 / 间接数据；EROFS 支持未压缩、LZ4、DEFLATE、Zstandard、MicroLZMA 和 chunk 文件，保留时间角色与源字节，未支持的加密 / 压缩或高级布局明确报错。

- 新增独立纯 Rust MINIFS v3 读取库，支持直接浏览裸 MINIFS 与 TP-Link VxWorks 固件中的共享 LZMA 文件块，并复用预览、哈希、导出、范围读取与索引；官方 Archer C6 v4 固件提供逐文件独立校验，旧式 MINIFS 布局暂不支持。

- 支持纯 Rust YAFFS1 512 / 16 NAND 读取，校验分散 tags 与已提供的页正文 ECC，处理两位 serial、删除页、shadow 和硬链接；提供完整、流式和范围读取，独立显示 YAFFS1 类型并保留原始页 / OOB。
- 支持原生 Rust YAFFS2 NAND 读取，复用并扩展 Rust 头解析；识别大小端 page / spare 和标签，校验已存在的标签 ECC，重建版本、删除、shrink / shadow、硬链接与稀疏文件，支持完整、流式和范围读取，源哈希 / RAW 导出保留 OOB 原字节。
- 固件 SquashFS 的 XZ / Zstandard 读取改用纯 Rust 解码器，检查完整流、校验和、索引与字典 / 输出上限；无需外部解包程序或 C 解压库。
- 支持 Netgear Sercomm NAND ZIP 固件，复用 Rust ZIP / 解码库校验封装、CRC、内核与 UBI；以独立逻辑视图浏览解压文件系统，保留源检材身份、压缩来源范围、源哈希和 RAW 导出。
- 支持 SquashFS 1.0 / 2.0 / 2.1 大小端、旧块表、共享尾片段、长目录、硬链接及精确范围 / 流式读取；旧 LZMA 无结束标记块使用纯 Rust 严格最终状态校验，未记录的特殊文件时间保持未知。
- 支持裸镜像与固件中的新格式 JFFS2，复用并改造 Rust 库；校验大小端节点与数据 CRC，按版本重建目录和文件片段，支持硬链接、删除标记、空洞与 NONE/ZERO/RTIME/zlib/LZO 范围和流式读取。
- 支持裸 UBIFS v4/v5、固件中的 UBIFS 与 UBI 内嵌文件树，复用并加固 Rust 节点/索引读取器，校验已提交树与文件数据，支持空洞、硬链接、符号链接、时间戳及 stored/LZO/raw DEFLATE/Zstandard 的范围和流式读取。

- 支持 Buffalo ENC / TRX、TP-Link SafeLoader、U-Boot legacy uImage 组合镜像和 Netgear CHK 固件，校验封装并直接浏览文件系统；源哈希和 RAW 导出保留原始容器字节。SquashFS 增加标准 v3、DD-WRT v3 与 adaptive / LZMA-alone 块的纯 Rust 解码，CramFS v2 和 Linux ROMFS 复用 Rust 库并支持完整、流式与范围读取。
- 支持 BIN/CUE、ISO/CUE 多文件与混合音频/数据轨，保留轨道、会话、INDEX、间隙及结束标记来源；新增 MODE2/2352 与 CUE MODE2/2336 的 XA Form 1 文件读取，校验子头并拒绝 Form 2 冒充文件系统字节。CUE 源哈希与导出保持原始文件拼接语义，完整 libodraw 对照见光盘格式文档。
- 支持直接打开 MODE1/2352 原始光盘 BIN，浏览其中的 ISO 9660 / Joliet 文件并预览、哈希和导出；原始镜像字节保持不变，CDFS 普通文件增加直接范围读取并拒绝截断内容。
- 支持直接读取 UBI 镜像及小米 HDR1 固件中的 UBI 分段，按逻辑块重组命名卷并浏览其中的 SquashFS 文件；修正扩展分段表中第 9 段及后续载荷漏识别的问题。
- 推送版本标签后自动构建并发布 Windows x64 安装包、独立 CLI 与插件包，附带 SHA-256 校验清单；PR 自动运行前端、Rust 和插件测试。
- 「设置中心 → 关于」新增 GitHub tags 版本检查；自动检查默认关闭，可手动检查或开启每次启动检查，发现新版时提示并提供标签链接。
- 新增右键菜单：文件列表的表格空白处（返回上级、刷新、全选、列表范围、隐藏空目录、切换树图、显示列、复制路径、导出此文件夹）与表头（按该列排序、过滤、隐藏该列、恢复默认列），树图瓦片之间的空隙，目录树，以及全局搜索命中、时间线事件、文件恢复条目与分析记录（定位、查看详情，复制名称、路径、偏移、字段值或整行）。菜单可用 ContextMenu 键或 Shift+F10 打开，并支持方向键、子菜单与 Esc。
- 文件列表支持 Ctrl+单击勾选或取消一行、Shift+单击勾选一段，不弹出预览；鼠标侧键「后退」返回上级。十六进制视图支持 Shift+单击扩展选区。
- CLI `files text get` 支持分段读取大文本与指定编码：结果附带 `offset` 与 `nextOffset`，用 `--offset <nextOffset>` 读下一段，段末被截断的字符留给下一段；`--encoding gbk` 等 WHATWG 标签跳过自动识别，未指定时后续段沿用文件开头识别出的编码。

### Changed

- 平台识别结论不再用「·」分隔：镜像信息页的平台标签、悬停提示和任务中心的识别结果改用空格连接，备份结论只写一次备份工具；CLI 返回的 `displayPlatformName` 同样改为空格连接，例如「无人机 DJI」。

- CLI 镜像内路径像 shell 一样跟随符号链接：中间的链接总是跟随，读取、哈希、导出、文本、列目录和 `context set` 也跟随末尾的链接，`files get` 仍显示链接本身及 `linkTarget`。绝对目标从链接所在卷（分区、逻辑卷、APFS 卷、btrfs 子卷或容器）的根解析，目标中的 `..` 不越过该卷，最多跟随 40 层；Windows 盘符目标不跟随并说明原因。
- CLI 参数写法统一：接受位置参数的命令也接受同名选项（如 `files get --path <路径>`），以节点为目标的命令都接受 `--node-id`（`files list` 等原有的 `--parent-id` 仍可用）；列表命令收到位置参数时给出改写成 `--path` 的完整提示。
- 编码代理调用 CLI 时，错误与结果不完整警告改为标准错误上的一行 JSON（`{"error":…}` / `{"warning":…}`，与 JSONL 会话的字段相同），不再输出带边框的块。
- CLI 导出目标已存在时说明导出从不覆盖、未写入任何内容；`files export` 用于目录时以 `isDirectory` 失败并给出 `files directories export` 的写法。

- CLI 代理技能支持自带 `bin/` 运行目录，按 skill 自身位置调用程序；新增 `just stage-cli-skill`，将现有 Windows release CLI、运行库与插件整理为可整体复制安装的 skill，刷新时保留旧运行文件。
- Windows 桌面发布版改为以普通用户权限启动，不再强制弹出管理员授权；读取物理磁盘或采集实时内存时仍需手动以管理员身份运行。
- 统一左右键：单击选中，双击或 Enter 打开。文件列表与文件恢复页的目录名不再是单击即进入的链接；树图里再次单击已选中的目录不再进入；时间线中 Enter 与双击一样定位文件事件。
- 右键菜单改为作用于右键的对象：右键未勾选的行只作用于这一行，右键已勾选的行时作用于全部勾选项，菜单顶部写明对象；此前只要存在勾选，右键任意行都作用于勾选项。菜单按打开、导出、分析、复制分组，不适用于该对象的操作不再显示，计算哈希的算法改为子菜单。
- 十六进制视图右键改为打开复制菜单（十六进制、按编码复制文本、起始偏移、取消选择），右键选区外的字节先选中它；此前右键会直接复制。

- Windows 桌面、CLI 与插件配方默认使用 `lld-link`、单任务编译和单线程链接，release 使用 Thin LTO；保留 Cargo 环境变量覆盖，降低默认构建负载。
- 界面动效更新：分段控件的滑块和页签下划线在切换时滑到新位置；弹窗、菜单与通知以轻微的弹簧落定；复制成功的对勾先画出、换回前淡出；不定进度条改为匀称的往复扫过；任务中心有任务运行时显示闪烁的状态点；双击详情栏或预览栏的分隔条可恢复默认宽度。动效关闭时以上均直接切换。
- 界面视觉更新：浅色与深色主题改为带暖调的中性灰与陶土色强调；标题栏与导航共用窗口框架底色，工作区成为嵌在框架里的圆角面板；当前标签页抬起为胶囊；默认按钮改为无边框的浅填充，按下后带轻微回弹；分段控件改为胶囊滑块；弹窗与菜单更圆、去掉分隔线，可滚动的弹窗正文和导航列表在仍有内容的一侧淡出。
- 配色随陶土色强调调整：警告改为赭金色以免与强调色混淆，信息改为沉稳的蓝，成功改为自然的绿；磁盘布局与分类图表改用偏低饱和的蓝、灰绿、赭金、紫、陶土、青；字标与欢迎页的点改为陶土色。欢迎页导入卡片的插图重绘为线稿：磁盘放在检材托盘中、文件悬在托盘上方，拖入文件时文件落进托盘。
- CLI 不再把失败或不完整的结果报告为成功：后台任务（命令返回后仍在运行的扫描、索引与插件任务，以及检材登记到案件后自动开始的任务）失败或结束时没有报告结果时，一次性命令在输出结果后以 1 退出；`tasks wait` 返回期间结束的后台任务及其结局，任一失败时以 `tasksFailed` 失败；`sessions close` 报告此前没有被等待的失败。结果不完整（哈希或导出含零填充坏扇区、搜索有文件读不出或达到命中上限、目录导出提前停止、恢复导出有失败文件）时照常输出，但在标准错误显示警告、JSONL 响应附带 `warning`，并以 2 退出；`system get` 列出退出码。
- CLI 代理技能 `skills/lovelycarve-cli` 按任务导航并按需读取操作流程，覆盖案件与会话、文件定位、逐卷分页、JSONL、时区、搜索、RAID/LVM、解锁、恢复、插件、时间线及哈希导出；说明 Windows shell 路径转换、嵌套 JSON 字段、链接目标及文本编码处理，提供独立 LUKS 明文浏览与导出示例，并在依赖分析或导出前检查准备结果。`references/commands.md` 从命令目录生成（`just update-cli-skill`），与命令不一致时测试失败；手写命令示例也自动校验。编码代理调用帮助时的说明指向该技能。

### Fixed

- 修复 SQLite 原类型视图的搜索误报无匹配。搜索栏会统计和高亮当前页的单元格匹配，并支持逐项定位。

- CLI 时区探测支持检材内 `/etc`、`/usr` 等目录的相对、绝对与链式符号链接，保持原始 TZif 优先和时区来源；越界、断链及循环链接明确报告，绝不读取主机同名配置。
- 修复检材平台误判：目录、压缩包、Docker 等逻辑检材的根目录已识别出 Linux 或 DJI 无人机系统时，不再因 `var/backups`、AOSP 自带的 `SharedStorageBackup` 等含 backup 的条目名被改判为 Android 备份；解锁后的 BitLocker 卷按 NTFS 规则识别 Windows，解锁后的 LUKS、FileVault 与 VeraCrypt 分区按其中的明文文件系统识别，此前解锁后重新识别仍看不到其中的系统。

- 修复目录与压缩包检材的插件来源跳转误报“源文件不存在”：按检材内部根目录解析来源路径，保留完整导航层级，并支持源检材缺失时从已有索引定位。

- 修复 Windows 独立预览窗口重复初始化 WebView2 环境导致的创建失败；复用主窗口环境，串行创建并在失败时清理监听，支持重新打开。

- 修复文本预览与 CLI `files text get` 把 GBK 等多字节编码误判为 windows-1252：只读取了文件开头一段时，段末被截断的字符不再被当作编码错误，文本末尾也不再出现替换字符。
- 修复 Git Bash / MSYS2 把以 `/` 开头的镜像内路径改写成主机路径（如 `C:/Program Files/Git/分区1/…`）后 CLI 找不到路径：自动还原为原本输入的路径，无法还原时说明原因及 `MSYS2_ARG_CONV_EXCL` 设置；找不到路径时写明所在目录与缺少的名称。
- 修复常驻会话后台进程意外退出后残留的记录让后续命令反复报 `sessionUnavailable`：发现进程已退出的命令清理记录并以 `sessionExited` 说明如何重新启动，`sessions close` 对这类会话直接成功，`sessions list` 不再反复列出。
- 修复 Windows LLD 链接时重复合并 UAC 片段导致 CLI 无法启动的问题；继续由显式清单声明 `asInvoker`。
- 修复 CLI 的几处静默失败：在终端拒绝删除确认时以 0 退出，现以 1 退出；`tasks get`、`analysis records get`、`analysis runs get` 与 `indexes files lookup` 找不到对象时显示 `✓ 已读取` 而没有输出，现以 `notFound` 失败，其他查询为空时输出 `null`；`tasks cancel` 对不存在或已结束的任务也报告成功，现报错并在成功时返回 `cancelling` / `cancelled`；`context get` 读取当前检材信息失败时不再省略原因。
- 修复大目录下左侧目录树展开和滚动卡顿：按可见范围渲染和补齐子项计数，避免逐个预读所有子目录。
- 修复已删除 NTFS 目录缺少 `$INDEX_ROOT` 时无法展开的问题；删除子项从 MFT 快照读取，现存目录的索引错误仍明确报告。
- 修复 release 中滑块、折叠面板等脚本动效几乎瞬间完成的问题：正确将生产 CSS 压缩后的秒单位换算为毫秒。

### Removed

- **破坏性变更**：移除 `lovelycarve-cli` 的 `cli search` 命令搜索、隐藏的 MCP 工具定义命令 `tools`，以及 `docs search` / `docs list` / `docs get` 和程序内嵌的文档；编码代理改用随包技能查找命令与用法，人工使用 `--help`、`schema` 与 [CLI 手册](docs/CLI.md)。
- 文件列表筛选条移除「文件类型」菜单：不再按文件类别多选过滤，也不再统计各类数量。按扩展名或类型筛选改用「扩展名」「类型」列的漏斗；文件恢复页的类别筛选不变。
- 移除樱花色主题，只保留浅色和深色；此前选择樱花色的设置改为按系统外观使用浅色或深色。

## [1.2.0] - 2026-10-20

### Added

- 不完整 RAW 可通过 CLI `images open --raw-read-mode force` 或 IPC 显式强行读取：从所选分片拼接连续前缀，容忍短读并对临时设备错误重试一次；完全越界时明确补零并保留坏区审计，默认严格打开与哈希、导出完整性检查保持生效。
- `lovelycarve-cli docs search` 离线搜索随程序附带的使用指南、CLI 手册与格式专题，`docs get` / `docs list` 阅读与列出页面；隐藏命令 `tools` 把全部命令输出为 MCP 工具定义，便于 MCP 服务器包装命令行。
- RAID 重组补齐 Linux md 的级别与元数据：识别 0.90 与 1.0（超级块在盘尾）、1.1、1.2 元数据，组装 linear、RAID1、RAID4、RAID6（全部 md 布局，最多缺两块盘时按 P / Q 校验重建）与 RAID10（near / far / offset），RAID5 增加首盘 / 末盘校验布局，RAID0 支持大小不同的成员盘。超级块的校验和与位置会被核对，按事件计数排除陈旧成员与仍在重建的成员，同一块盘重复加载只读一份。
- 缺盘的 md 阵列可以降级重组：md 已把缺失成员记为故障时自动按校验或剩余镜像重组；元数据仍登记的缺盘在 RAID 卡片中点「降级重组」确认（CLI 为 `raid detect --degraded-sets`）。
- md 阵列上的 LVM 卷组随阵列识别，跨多个物理卷的线性逻辑卷（包括 NAS 由多组阵列拼成的存储空间和跨磁盘的卷组）组装为独立的「逻辑卷」检材。
- 手动重组支持 linear、RAID0/1/4/5/6/10、全部校验布局与 RAID10 副本布局，可以用「缺盘列」代替没有镜像的成员盘，或把某列标为不读取，按校验或镜像重建。
- 识别并重组固件 RAID：Intel RST / VROC 的 IMSM 卷（RAID0/1/5/10，同一组盘上的多个卷分别重组）与 Dell PERC、LSI MegaRAID、Adaptec 控制器及 mdadm `ddf` 容器的 SNIA DDF 虚拟盘（RAID0/1/4/5/6/10、RAID1E 与串联）。元数据的校验和与 CRC 会被核对，按元数据的更新序号排除陈旧成员，故障、缺失与重建中的成员沿用 md 的降级规则；正在迁移或重构的卷与不支持的级别只列出并说明原因。IMSM 只以硬盘序列号标识成员，成员按 E01 记录的序列号或唯一的磁盘大小排序，两者都没有时除 RAID1 外标为「成员顺序未知」，按检测说明给出的几何手动重组。
- 插件包：「设置 → 插件」与 CLI `plugins create` / `plugins delete` 安装、更新与卸载 `.lcpkg` 插件包，内置插件不可替换；插件包带记录结构（`schema.json`）与语言包，界面按当前语言显示插件的名称、分类、选项与列名；加载失败的插件包连同原因列出。
- 系统级插件分析：识别检材上的操作系统，并按 `/etc/fstab`（UUID、LABEL、PARTUUID、LVM 逻辑卷、Btrfs 子卷）与 Windows 盘符把系统的各个卷组装成一棵目录树，分析器在每个系统上分别运行，独立的 `/home` 等分区随系统一起分析。快速分析可选择要分析的系统，CLI 用 `plugins systems list` 列出系统、`plugins tasks create --system-id` 指定目标。检材级分析器按声明的输入在检材全部卷中取文件，文件级分析器声明了选项时在提交前填写。
- 分析结果的表格按插件声明的字段类型显示（大小、时长、枚举、列表等）并可点击列头排序，CLI `analysis records list` 支持 `--sort` / `--descending`；记录详情列出全部字段和每个来源及其位置说明（如行号）；新增「运行信息」（CLI `analysis runs get`）查看一次运行的输入文件、选项、画像事实、告警与读不出而以零填充的源字节。
- 插件可以发布画像事实（时区、主机名、用户等），后续分析在启动时获得这些事实；声明了所需事实的自动分析器在事实发布后于同一系统上自动运行。

### Changed

- CLI 对管道与编码代理输出紧凑 JSON，列表支持 `--fields` 与前置分页元数据，代理文件分页默认 50 条；合并列表时区来源、仅在变化时保留原始时间，精简帮助错误与默认诊断，修正字节进度及退出快照提示，并随包提供代理技能。

- 分析结果支持插件声明的纵向属性视图，并按插件和记录类型保存属性／表格视图偏好；表格直接显示可见字段，全部字段和来源仍可在详情查看。Linuxinfo 的系统信息与时区默认使用属性视图。
- 分析结果页重新设计。目录按结果分类分节，每次运行以分析器和目标两行为标题，点击标题打开运行信息，左侧按钮折叠；记录数右对齐，没有记录的类型变淡，从别处选中的结果会在目录中展开并滚动到可见处。运行信息改为概览页：记录数、记录类型、输入文件、告警与耗时，各记录类型的产出条形图（点击打开该类型），告警与输入文件列表，运行参数与技术信息；读不出而补零的源字节在页首提示，旧版结果也能查看产出。表格按字段类型定列宽，文本列分配剩余宽度；时间戳显示为 `2024-01-02 03:04:05 UTC` 或 `UTC+08:00`，保留原始精度，未记录时区的时间不标时区；缺失值变淡。记录详情先列字段再列来源，可切换上一条 / 下一条，表格行可用方向键移动；分页增加第一页与最后一页。
- 文件列表重新设计。地址栏只放目录树开关、上一级、面包屑、刷新、搜索与预览开关，深层路径先省略中间各级，当前目录始终可见。表格上方新增筛选条：「当前目录 / 所有子目录」切换列表范围，递归列出时名称后淡显所在子目录；「文件类型」改为带数量的多选菜单；每个生效的列条件与「隐藏空目录」都显示为可修改、可移除的标签。导出移到筛选条右侧，作用于勾选项，未勾选时作用于选中行；页脚改为单行，只放条目数、勾选统计与卷快照状态，按条件查询的总数标为「符合条件」。表头漏斗平时隐藏，标签列隐藏时标签显示在名称旁。按条件筛空的目录显示「没有符合条件的条目」并可一键清除，不再误报为空目录；目录读取失败在列表中给出原因与重试。文件恢复页的地址栏同步改用新样式。
- **破坏性变更**：插件协议升级为 LPP v2，只加载 v2 插件包，LPP v1 插件需用 SDK 0.2 重新构建：清单改为 `[[analyzer]]` 声明作用域、平台、输入、选项与画像事实，分析结果是按记录结构校验的类型化记录，插件经按运行的只读视图与文件句柄读取检材。插件一律在 `lc-plugin-host` 进程中运行，进程内加载方式已移除；`lc-plugin-host --describe` 导出库的分析器与记录结构，`just build-plugins` 写出 `schema.json`，`just pack-plugins` 生成 `.lcpkg`。
- 插件结果改存检材的 `records.db`，每种记录类型一张类型化表；同一（分析器、检材、目标）的新结果成功发布后替换上一次结果，重新分析不再先删除旧结果。带时区的时间戳按插件声明的时间线角色进入时间线，时区未知的本地时间只在记录表格中显示与排序。旧案件里的插件结果标注「旧版」只读显示，不迁移、不改写。
- 插件任务不能暂停：取消即结束执行，重新分析从头开始，旧案件中暂停的任务可以开始或取消；同一作业已有未结束的任务时不重复创建。文件恢复扫描的暂停与继续不变。
- 任务中心改为后端统一列出插件任务与内置任务：内置任务由后台自己报告对象、阶段、进度、计数与结局，不再由界面推断；新增镜像哈希、目录导出、恢复文件导出与 BitLocker 解密镜像导出的任务记录，文件系统加载与索引合为每卷一条。CLI `tasks list` / `get` / `cancel` 覆盖插件任务（id 为 `plugin:<任务 id>`），`tasks list` 可按 `--image-id` 过滤；`plugins tasks list` 与 `sched-task-event` 事件已移除，改用 `tasks list` 与 `task-entry` 事件。
- `linuxinfo` 2.0.0：在每个识别出的 Linux 系统上运行，读取 fstab 挂载的分区，结果为带英文标签的类型化记录，并发布时区、主机名与用户画像事实；`items` 选项可选择子项。

- 源盘哈希、文件摘要与搜索结果回填的 MD5 使用 `fast-md5`，通过内联汇编加快单流计算，不增加运行时 DLL；摘要格式与 E01 采集哈希核对方式不变。
- E01 / Ex01 的大范围读取采用最多四个任务并行解码，绕过解码块缓存，减少源盘哈希与 RAW 导出的解压等待，并保留小范围元数据读取缓存及块校验。
- 全局搜索的关键词多编码变体在编译时合并，原样与纯 ASCII 忽略大小写各扫描一次，减少重复遍历与缓冲区拷贝；保留编码优先级、重叠命中、跨块搜索和每文件命中上限。

- md 阵列重组后按分区表与卷探测识别其内容，XFS、NTFS、FAT、LVM、LUKS 与带分区表的阵列不再因只认 ext4 / Btrfs 而无法打开；未识别出结构的阵列也会注册，可做十六进制查看、文件恢复与导出。阵列大小按 md 记录的每盘使用大小与整块计算，不再把成员盘末尾不足一块的部分算入容量。
- RAID 卡片的成员计数只计正在读取的成员，并标注陈旧、重建中、备用、故障与重复加载；条带示意按 md 的实际布局绘制 RAID1、RAID4、RAID6 与 RAID10。同时属于多个阵列的磁盘重新打开时进入容量最大的阵列。

- `lovelycarve-cli` 的帮助改为 yargs 版式：用法与说明之后是命令、位置参数、全局选项、选项与示例表格，右侧标注类型、必填、可选值与默认值，按终端宽度换行。提问与进度改为 clack 样式，进度标签只写动作并显示秒数，提问时取消以 130 退出且不再另显示错误块；后端命令失败显示为带错误代码与 IPC 名称的「后端错误」块；JSON 结果保留后端字段顺序。数组选项可在一个选项后列出多个值，`--body` 可以给出必填的位置参数，`.env.local` 覆盖 `.env`，检材取自环境变量或文件时提示来源，缺少检材时列出全部指定方式。

- **破坏性变更**：`lovelycarve-cli` 命令行重新设计。命令统一为 `<集合>… <动词>`（如 `images open`、`files read`、`carve scans create`），标准输出只放 JSON 或原始字节，提示与错误写标准错误；新增 `cli search` 按意图查找命令、`schema` 查看后端请求、`complete` 生成 shell 补全；所有命令支持 `--dry-run` 与 `--body`，删除类命令需确认或 `--force`，缺少的值在终端中提问，密码遮盖输入。交互浏览改为 `lovelycarve-cli shell`，JSONL 会话协议升级到 v2（请求写命令路径，参数以 API 名称为键）。原 IPC 名称命令（`image_load`、`fs_read_range` 等）、`call`、`run`、`commands`、`capabilities` 和 `ls`、`cat`、`grep` 等快捷词不再可用，输入旧名称时会提示对应的新命令。
- `lovelycarve-cli` 成为不链接 Tauri 的独立程序，不包含 WebView、GTK 或桌面运行时；Windows `asInvoker` 清单在链接时嵌入。桌面构建通过新的 `desktop` Cargo 特性启用 Tauri。
- 界面文案按前端文案规范统一标点、空格与括号，中英文按 `docs/FRONTEND.md` 的取证术语表一一对应：数据源统一称「检材」（evidence），「原镜像」「原始镜像」改为「源镜像」（source image），搜索结果统一称「命中」（hit），页签统一称「标签页」，「磁盘间隙」改为「分区间隙」，进行中的任务统一用「取消」，「载入」改为「加载」，RAID 缺盘统一为「缺失」，坏区补零统一为「补零」，雕刻结果目录改名「签名雕刻」，「遗失分区」改为「丢失分区」，E01 采集记录的「取证员」改为「检验人」；「啃不动」「落库」「持久化」「补页」等口语和开发用语改为通俗说法。
- 后端返回的错误与任务提示按同一术语表和标点规范统一：「原镜像」改为「源镜像」，「文件夹证据」改为「文件夹检材」，「合成零字节」改为「补零字节」，文件恢复的扫描范围改称「整个镜像」「分区间隙」，任务调度提示里的「worker」改为「执行器」，「raw key」改为「原始密钥」，中文提示统一使用全角冒号；错误码判定保持不变。离线索引会话的分区根目录改名为「分区1」，与在线会话的文件树和 CLI 路径一致。

### Fixed

- 卷导航名称中的空格、括号、`·` 等分隔符统一为 `_`，覆盖分区、RAID/LVM、APFS、Btrfs 子卷、Docker、卷影副本和目录／归档根，便于脚本使用；CLI 路径首段也支持根节点 ID（如 `/part:0/Users`）来区分重名卷，真实文件名、原始卷标元数据与证据身份保持不变。
- CLI 与共享后端的文件、目录 ZIP、命名数据流和时间线／搜索导出不再覆盖已有主机文件；目录树要求新目标目录，单文件／数据流导出失败不留半成品。文件哈希新增本次读取的坏区与补零审计，桌面提示并拒绝将含补零摘要保存为普通哈希；`files read` 在单次、JSONL 与常驻会话遇到读故障时明确失败，避免脚本把补零当成真实源数据。
- CLI 可用 `context set --node-id`、shell／常驻连接中的 `cd --node-id` 进入同名卷；无案件时也可按节点 ID 查询属性。递归列表返回完整检材绝对路径，NTFS、FAT/exFAT、HFS+ 与不区分大小写的 APFS 路径支持唯一的大小写回退匹配。
- 插件任务按运行 ID 精确删除结果，避免删除历史任务时误删后续分析或其他插件的结果；取消、超时及关闭案件与结果发布互斥。分页与 CSV 导出固定运行 ID，翻页期间新发布的结果不会混入。
- 插件批量读取预留协议帧开销，插件文件系统补齐随机读取及短读错误。

- E01、VMDK、VHD/VHDX、PMFX 容错读取失败时按扇区隔离坏区，只对不可读扇区补零并报告；哈希、RAW 导出与缓存读取保留坏区前后的可读数据，不再把大块请求开头至坏区之间的正常数据一并替换为零，并避免反复读取、解码整个剩余范围。
- Windows 物理磁盘检材读取设备报告的硬盘序列号，用于 Intel IMSM 成员定位；ATA 字节交换的序列号也须唯一匹配元数据记录，避免同容量成员盘因缺少 E01 采集信息而只能手动重组。查询失败或序列号不明确时仍按已有规则处理，不猜测成员顺序。
- 重新打开案件时不再解码 ZIP 检材里的全部小米 / Android 备份：首次展开后，备份目录清单保存在案件的检材缓存中，再次打开直接恢复目录，读取某个备份内的文件时才解码该备份。打开含大量备份的手机 ZIP 不再长时间占满 CPU 与磁盘、写出与备份等量的临时 TAR，切换或关闭案件也不再等待删除这些临时文件。
- 重组镜像读到成员盘的截断或越界位置时明确报错，不再返回截短的数据；降级重建不再把缺少的对端数据当作零参与校验运算。
- 重组的 md 阵列、固件 RAID 卷与跨物理卷的逻辑卷读到成员检材的坏扇区时，源盘哈希、RAW 导出与文件导出结果的 `bad_regions`、`synthetic_bytes`、`read_faults_detected` 按阵列偏移报告补零的字节，严格读取策略也会因此终止；此前源盘哈希不计入这些字节，导出结果则按成员盘的偏移报告。RAID1、RAID10 改从其他副本读取成员补零的字节，RAID4/5/6 按校验重建，冗余也无法提供的字节才保持为零并上报；降级重建不再用补零的字节参与校验运算。
- 无 RAID 元数据的阵列（如 mdadm 头被清空的 NAS 成员盘）自动检测时，每块成员盘的奇偶校验、占用与数据偏移采样只读取一次，各成员并行读取，不再为每项检查和每个候选成员组合重复读取、解压同一批数据块。重新打开含此类阵列的案件时，打开标签页前的 RAID 检测不再等待数秒；检测出的阵列、重组参数和镜像 ID 不变。
- 解码备份、`.tar.gz` 与 DMG 得到的临时文件改为关闭即删除，程序退出或异常结束时由系统清理；此前桌面程序退出后它们会留在系统临时目录，每次最多与已解码内容等量。
- 英文界面不再夹带中文括号、冒号、引号与顿号（列表改用英文逗号分隔），错误提示的冒号后补上空格；锁定 / 解锁案件、构建 / 取消快照失败等提示不再因拼接显示「Failed to Lock case」一类的大小写与语序错误，从案件移除检材的确认按钮不再显示「Unmount」。

### Removed

- 直接分析单个文件的 `plugin_analyze_file`、`plugin_analysis_list` 与暂停插件任务的 `sched_task_pause` 命令，以及对应的 CLI `plugins analyses create`、`plugins analyses list`、`plugins tasks pause`；文件分析改为创建任务（文件列表右键「插件分析任务…」或 `plugins tasks create --node-id`）。

## [1.1.1] - 2026-10-16

### Added

- ZIP 检材中的小米 `.bak` 备份自动展开为只读目录，可直接浏览、预览和导出应用数据；原 ZIP 保持不变，无法解析或需要密码的备份保留为原始文件。
- 支持直接打开 Android `.ab` 与小米 `.bak` 备份，按 Android Backup 1–5 解析未压缩、zlib / GZIP 载荷，保留原始容器字节；ZIP / 文件夹内的 `.ab` 也会自动展开，加密备份明确拒绝。

- 插件日志（SDK 的 `Context::log`）按插件落盘到软件 exe 目录下的 `logs/plugins/<插件 id>.log`，单文件超过 8 MiB 自动轮转并保留一代；写入由独立线程与有界队列完成，不阻塞插件调用，也不受默认 `warn` 过滤影响。

- 文件恢复：读取 FAT12/16/32、NTFS、exFAT 的删除记录，按引导扇区和残留 `$MFT` 重建遗失分区，并还原回收站中文件的原名和路径；导出时按卷和原目录结构写出文件，附带 SHA-256 与 JSONL 来源报告。

- 界面支持简体中文与英文，可在设置中即时切换并保存偏好，主窗口与独立预览窗口同步语言。

- 新增纯 Rust Parallels PHDI 读取器，支持 v2 Plain / Sparse / Split 与差分父链，保留随机读取和完整性校验。

- RAW / 解密镜像导出接入任务中心，显示目标路径、进度和终态，并共用进度提示的取消入口。

- CLI JSONL 会话支持 `session --jobs N` 并发查询，保留案件／检材切换屏障与结果引用依赖；命令清单公开并发能力，响应按 ID 关联，便于 AI agent 自动化。

- QCOW 读取补齐 v1、DEFLATE 压缩、RAW/QCOW 差分父链和 legacy AES 密码/原始密钥入口，提供 libqcow 全部 42 API 对照；修复零簇覆盖父镜像、现代 v3 头部与读取边界校验。

- 新增参照 libsmraw 重写的纯 Rust `smraw` vendor 库，支持单文件/分段 RAW 读写；应用和 CLI 从首段读取完整镜像，检查编号缺段与所有源段的稳定性，提供 72 个公开 API 对照与格式限制说明。

### Changed

- 「文件雕刻」并入「工具 → 文件恢复」：一次扫描可同时进行文件系统恢复与签名雕刻，新增扇区范围；结果像文件列表一样按目录树、地址栏和文件表浏览，雕刻结果按格式归入「签名恢复」文件夹，可一并勾选恢复。CLI 通过 `carve_start` 的 `filesystems` / `signatures` 选项、`carve_filesystem_results` 与 `carve_recover` 的 `file_ids` 使用同一流程。

### Fixed

- 修复 NTFS AF_UNIX 重解析点的尾部字节触发长度误报，以及扫描已删除记录时把无关属性链的过期引用或已释放属性表误报为重解析错误；保留实际重解析引用和内容读取的完整性校验。

- 逻辑归档与手机备份的信息页不再显示 RAID 检测卡片；平台识别标签合并重复的厂商和“备份”文字，完整识别描述保留在悬停提示中。

- 已展开的小米 / Android 备份显示为可进入的文件夹，名称隐藏 `.bak` / `.ab` 后缀；打开旧案件时自动重建不兼容的目录索引，避免仍按原文件预览时报“directory”。

- 压缩检材先打开证据标签页，后台解包完成后加载内容，期间可切换标签和操作案件；任务中心显示解压进度并支持取消，关闭标签或切换案件会取消在途加载，避免旧结果进入新案件。开发版优化 DEFLATE / CRC 路径，缩短小米备份解包等待。

- 修复 EWF 回归测试的三项错误断言与合成镜像布局，补充压缩块精确长度、不可压缩数据及 eager/lazy 读取一致性验证。

- E01 / Ex01 镜像信息的采集与系统时间按头部编码格式化，区分未记录时区的采集机本地时间与 Unix 秒；保留原始值和解析失败回退，并补齐 Ex01 的 `at` / `tt` 日期字段。

- 修复 RAW / 解密镜像导出完成、失败或后端确认取消后任务状态未释放，导致同一镜像导出按钮持续置灰、无法重试的问题。

- TAR.GZ / TGZ、Docker / OCI 压缩层与小米备份的 GZIP 读取接入纯 Rust `gzipf`，完整读取拼接成员并校验全部尾部，避免忽略后续成员或损坏校验值；GZIP 备份提取前先验证完整压缩流。

- FAT 删除项的元数据地址保留短目录项的绝对镜像偏移，支持非零分区基址、固定根目录和不连续的目录簇链。

- 修复 NTFS LZNT1 解压把簇尾对齐填充误当作下一数据块的问题。

## [1.1.0] - 2026-10-13

补齐分区表、卷管理与加密容器的读取能力，接入 FileVault 2 并扩展 APFS 与 HFS+ 读取，与 libyal 系列库逐项对照并修正一批取证读取问题，同时重新整理 README 与文档。

### Added

- 普通磁盘与 RAID 重组镜像顶部提供原始 RAW 导出；已解锁的 LUKS、VeraCrypt 和 BitLocker 分区按明文导出，保留整盘布局与大小。
- BitLocker 支持 AES-256 Diffuser（8001）、Vista、Used Disk Space Only（EOW）与 4 KiB 扇区卷，新增明文密钥、BEK 启动密钥、FVEK / TWEAK 与 VMK 直接解锁，并提供 libbde 能力对照。
- XFS 读取覆盖格式 1–5、目录 v1–v3 的全部布局、扩展属性、BIGTIME 与 metadata UUID，支持文件范围读取与来源区间映射，并记录 libfsxfs 全部 82 个公开 API 的能力对照。
- 补齐 VSS 原始块/存储区间枚举、签名检查与有界 seek/read，增加只读检查入口和 libvshadow 全部 48 个公开 API 的能力对照。
- 补齐 LVM2 的 VG/PV/LV/segment/stripe 元数据与原始 LV 范围读取，支持单 PV 碎片多段卷，提供 libvslvm 全部 69 个公开 API 的能力对照。
- 补齐 GPT 原始槽位、类型/唯一 GUID、属性、UTF-16 名称、主备头校验与有界 seek/read，增加分区探针 `--gpt` 及 libvsgpt 全部 42 个公开 API 对照。
- 补齐 MBR/EBR 原始类型、启动标志、CHS、槽位来源和有边界限制的 seek/read 接口，提供分区探针 `--mbr` 及 libvsmbr 全部 38 个公开 API 的能力对照。
- 补齐 LUKS 的 AES-CBC/ECB、Blowfish、Serpent、ARC4、更多 IV 和 SHA-224/384，提供 LUKS1/2 主密钥解锁入口及 libluksde 全部 36 个公开 API 的能力对照。
- 补齐 FAT/exFAT 文件范围读取、原始属性与目录项偏移等后端元数据接口，并记录 libfsfat 全部 53 个公开 API 的能力对照。
- 补齐 ext2/3/4 内联文件与目录、EA-inode 扩展属性、旧式目录和 meta_bg 读取，并记录完整 libfsext 能力对照。
- ext 读者提供卷挂载历史、feature masks、UID/GID、链接数和设备编号等元数据 API。
- 接入 filevault-core / filevault-forensic：CoreStorage 识别、逻辑卷库存与审计、密码/恢复/VMK 解锁、受检多 extent / 主备元数据，复用原分区解密视图；完整 libfvde 对照见 docs/formats/FILEVAULT.md。
- HFS+ / HFSX 对照 libfshfs：完整 data/resource/attribute 映射、固定 Unicode 规则、硬链接、压缩/随机读取和元数据边界；完整 95 API 对照见 docs/formats/HFS.md。
- APFS 提供直接范围读取与原检材数据区间，补齐容器/卷身份、OID 文件访问、可寻址扩展属性与原生快照元数据 API，并记录 libfsapfs 全部 110 个公开 API 的能力对照；APFS 原生加密解锁和历史快照浏览仍未实现。

### Changed

- 插件 SDK、隔离宿主与 `linuxinfo` 改由独立的 [LovelyCarve-Plugins](https://github.com/LovelyTeams/LovelyCarve-Plugins) 子模块维护；源码构建需递归克隆或运行 `just bootstrap` 初始化子模块。
- RAID 自动重组的标签页与页面标题统一为「RAID N 重组镜像」，完整会话标识移至可复制的详情字段。
- 重写 README 并加入界面截图；整理文档，格式与读取器专题移至 `docs/formats/`。

### Fixed

- VSS 损坏或循环 catalog 明确报错，存储头完整读取并校验；异常 catalog 卷尺寸按 NTFS 主备几何恢复可读范围，保留原始值，长副本链不再依赖递归栈。
- LVM2 验证标签、元数据头及文本 CRC，拼接活动环形缓冲回绕并读取远端备份；修复同大小 PV 身份、4Kn 的固定 512 字节单位、首段截断与未使用 PE 判定，跨镜像缺失/冲突成员不再组装为残缺 LV。
- GPT 优先采用头与数组 CRC 完整的副本，磁盘 GUID 与分区保持同一来源；修复 1024/2048/4096 字节几何、单扇区分区和完整范围校验，超过 256 个可浏览分区明确报错，避免 ID 回绕。
- 修复 Vite 8 干净安装后前端构建因缺少 esbuild 失败，改用内置 Oxc 压缩器。
- Windows 默认构建恢复 MSVC 链接器，移除对额外 LLVM 链接器的强制要求；完整 QR/OCR 构建仍需 libclang。
- 修复含主数据分区的 1024/2048/4096 字节扇区 MBR 几何识别，支持多个扩展入口及分叉 EBR，并校验完整分区/链接范围；循环、损坏和遍历限额提供告警，分区 ID 不再回绕。
- LUKS 密钥材料按扇区补齐，LUKS2 密钥槽支持与卷主密钥不同的长度；解密 seek 溢出、无效 PBKDF2 轮数和不合法的算法组合明确报错。
- 修复 exFAT 文件初始化尾部、负时区与 10 毫秒时间精度、跨目录槽位 UTF-16 名称及连续子目录的删除项扫描。
- FAT 按数据簇数识别格式并支持大逻辑扇区；FAT/exFAT 读取校验损坏簇链与短读，保留同名删除记录，并避免把未知本地时区标成 UTC。
- ext 文件范围与流式读取统一完整间接块映射，未写入 extent 读零，越过卷边界或来源短读时报错。
- 修复 ext signed/扩展 epoch/纳秒时间戳及 birth 投影、32768-block extent 长度、64 KiB 目录记录和旧组描述符 CRC16 校验。
- 安装包、便携包与 CLI 包随附 VC++ 运行库（`vcruntime140.dll`、`vcruntime140_1.dll`、`msvcp140.dll`、`msvcp140_1.dll`），未安装 Visual C++ 运行库的电脑也能启动主程序与 CLI、加载 OpenSSL 并启动插件宿主。
- APFS 对象映射遵守检查点/卷事务上限与删除记录；完整、流式与范围读取统一校验，正确处理显式空洞，并拒绝缺失尾部、重叠、溢出、截断与越过容器的数据。
- APFS / HFS+ 共享压缩解码器支持 LZFSE 的原样存储块，并校验 RAW resource block 标记与偏移表边界，避免将损坏数据当作文件正文。
- APFS 支持两类目录键及卷内大小写/Unicode 规范化查找；独立 APFS 分区镜像可识别，更大 superblock 按完整块校验，目录索引保留压缩文件逻辑长度和符号链接目标。

## [1.0.0] - 2026-10-12

首次公开源码发布，对应 Git 标签 `v1.0.0`，采用 AGPL-3.0-only 许可证。桌面开发与发布配方面向 Windows x64。
当前案件格式不兼容早期开发版的 `.carve` 案件，需要新建案件。

### Added

- 中文桌面工作区，提供浅色、深色、樱花色主题及可配置的界面动画。
- 案件创建、打开与最近案件记录，支持多检材登记、文件标签和操作审计。
- 卷目录快照、文件索引及分析结果持久化；原镜像缺失时，可通过已验证的索引浏览目录和元数据。
- RAW、E01/EWF、VMDK、VHD/VHDX、QCOW2、VDI、DMG、AD1 镜像及 Windows 物理磁盘的只读访问。
- 文件夹、归档与 iOS 本地备份检材，支持 Docker/OCI 镜像及磁盘中 Docker 容器的合并文件视图。
- GPT、MBR/EBR、APM、BSD 分区识别，LVM 逻辑卷浏览，以及 mdadm 成员检测与 RAID0/RAID5 重组。
- NTFS、Ext4、FAT16/32、exFAT、APFS、HFS+/HFSX、Btrfs、ZFS、XFS、UFS/UFS2、SquashFS、ReFS 文件系统读取。
- NTFS 命名流、LZNT1/WOF 压缩文件读取，以及 ReFS 文件快照流浏览。
- BitLocker、LUKS、VeraCrypt 和加密 iOS 本地备份解锁，建立按需读取的只读解密视图。
- NTFS 卷影副本枚举与只读历史会话，可浏览快照时刻的文件内容。
- 目录树、分页文件列表、排序与筛选，按文件系统能力展示删除项、未分配空间、符号链接及元数据节点。
- 文本、Hex、图片、音视频、PDF、办公文档及归档等原类型预览；文件预览可拆出为独立窗口并重新停靠。
- SQLite、Realm 数据库与 PE、ELF、Mach-O、GGUF 等结构化预览，以及 SQLite 删除记录恢复。
- 镜像与文件的 MD5、SHA-1、SHA-256、SM3 校验，文件、目录、ZIP、RAW 镜像及解密镜像导出。
- 多编码关键词与正则全局搜索，支持范围筛选、任务历史、分页命中、源文件定位及 CSV 导出。
- 文件修改时间、插件事件与 NTFS USN 日志的时间线投影，提供热力图、趋势图、筛选和导出；可查看 NTFS USN 与 Ext4 日志。
- 图片、音频、归档、PDF、SQLite 等格式的结构化文件雕刻，支持暂停、继续、取消、结果恢复及 SHA-256/DFXML 输出。
- LPP 动态库插件接口与独立进程宿主，内置 `linuxinfo`，分析 Linux 系统、用户、登录、网络、服务、软件与定时任务等信息。
- 任务中心统一展示分析与后台任务的进度、控制操作和错误，分析结果支持分页、详情、源文件定位与 CSV 导出。
- BCP 索引与字段说明、按数据集分类的分页浏览、当前页筛选及来源文件查看。
- 独立 `lovelycarve-cli`，支持交互式证据浏览、哈希、导出、分析命令及 JSONL 自动化会话。
- Windows Dokany 只读挂载，可将支持的卷与 Docker 合并视图挂载为盘符或文件夹。
- 可选二维码识别与 OCR 构建；默认轻量构建关闭这些功能，完整构建通过 `*-full` 配方启用。
- 源码构建、Windows 安装包与便携包、CLI 和插件的本地打包配方，以及使用、开发、接口和第三方来源说明。

[Unreleased]: https://github.com/LovelyTeams/LovelyCarve/compare/v1.6.0...HEAD
[1.6.0]: https://github.com/LovelyTeams/LovelyCarve/compare/v1.5.0...v1.6.0
[1.5.0]: https://github.com/LovelyTeams/LovelyCarve/compare/v1.4.0...v1.5.0
[1.4.0]: https://github.com/LovelyTeams/LovelyCarve/compare/v1.3.0...v1.4.0
[1.3.0]: https://github.com/LovelyTeams/LovelyCarve/compare/v1.2.0...v1.3.0
[1.2.0]: https://github.com/LovelyTeams/LovelyCarve/compare/v1.1.1...v1.2.0
[1.1.1]: https://github.com/LovelyTeams/LovelyCarve/compare/v1.1.0...v1.1.1
[1.1.0]: https://github.com/LovelyTeams/LovelyCarve/compare/v1.0.0...v1.1.0
[1.0.0]: https://github.com/LovelyTeams/LovelyCarve/releases/tag/v1.0.0
