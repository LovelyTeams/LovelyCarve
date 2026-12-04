# Vendored upstream audit

核对日期：2026-10-12。核对上游默认分支、已声明的来源分支和 crates.io 发布版本。

更新保留 LovelyCarve 的只读接口、边界检查、线程保护、取消支持及独立测试夹具。
表中的提交是核对或选用的源码基准；本地移植/兼容补丁并不等于整个上游仓库。
同一版本的上游维护改动也按源码核对；不通过修改版本号伪造升级。

仓库只保留当前构建使用的依赖源码，不保留 vendor 中不在本仓库运行的上游 GitHub Actions；保留各读取器的许可证、来源和回归样本。

| 目录 | 当前版本 | 上游提交 / 来源 | 本次处理 |
| --- | --- | --- | --- |
| `lamfold` / `lamfold-cramfs` / `lamfold-romfs` | `0.1.5` / `0.1.0` / `0.1.1` | crates.io 包；core/ROMFS [fabaad6af0c2](https://github.com/lamco-admin/lamfold/commit/fabaad6af0c28b80535307b339b84110f3a3c12e)，CramFS [44f0343b2487](https://github.com/lamco-admin/lamfold/commit/44f0343b2487f65cfb84508bff375fdda18c18a5) | 2026-10-21 先独立验证再复用；CramFS v2 大小端、CRC、按页范围读取；ROMFS 声明长度/校验和、链循环检查；本地补丁与限制见各 LOVELYCARVE.md 和 [ROM_IMAGES](../../docs/formats/ROM_IMAGES.md)。 |
| `jffs2` | `0.2.1` | [52e1234ce66b](https://github.com/xmoezzz/jffs2-rs/commit/52e1234ce66b0e099b35afabff3fc3e3078a2c0e) | 复用 Rust 节点 / RTIME 并改为有界库；修正 CRC、大小端、硬链接与版本化片段，不引入 C LZO / Rubin；范围见 [JFFS2](../../docs/formats/JFFS2.md) 和 LOVELYCARVE.md。 |
| `yaffs2-reader` | `0.1.0` | 本仓库原创；Rust 前缀参考 binwalk-ng [845806c16374](https://github.com/binwalk-ng/binwalk-ng/blob/845806c163747eb524d66b5fe3de2ed86ea3aaad/src/formats/yaffs.rs) | AGPL-3.0-only；复用的 MIT Rust 结构保留独立版权与许可，补 YAFFS2 page / spare、tags / ECC、版本、shrink / shadow、命名空间和范围读取。YAFFS1 扩展独立实现分散 tags、两位 serial、页正文 ECC 与显式长度策略，共用 Rust 目录接口。没有引入 C 或外部提取入口；原始夹具 CC0，范围见 yaffs2-reader/LOVELYCARVE.md。 |
| `ubidump` | `0.1.0` | [19782c3eabc2](https://github.com/aspnmy/rust_ubidump/commit/19782c3eabc25a1baab7faefe12fe6f4bd362dac) | UBI 层改为有界只读库，修正 VTBL 长度与名称边界，重写逻辑块映射及校验；增补有界 UBIFS v4/v5 已提交索引、主节点副本和按块文件读取，复用 Rust 解码库，不引入 CLI / C LZO。见 LOVELYCARVE.md 与 [UBI](../../docs/formats/UBI.md) / [UBIFS](../../docs/formats/UBIFS.md)。 |
| `ad1` | `0.1.2` | [afc3963659a1](https://github.com/SecurityRonin/ad1-forensic/commit/afc3963659a13acf10082e7d76194d3ab789583e) | 来源记录与上游最新提交一致，保留现有本地补丁。 |
| `apfs` | `0.4.1` | [3a73ee28fdab](https://github.com/Dil4rd/dpp/commit/3a73ee28fdab192fcdfbe8edcad7b520867f2417) | 本地补事务 OMAP、目录键、seek/range、inode/xattr/快照元数据和来源边界；历史视图按冻结 APSB 和对应事务的 OMAP 读取。新增双设备 Fusion 和 ONEKEY 软件加密解锁。见 [APFS](../../docs/formats/APFS.md)。 |
| `sercomm-firmware` | `0.1.0` | 本仓库原创 Rust（AGPL-3.0-only） | 先复用 zip / flate2 / ubidump；验证 Sercomm ZIP32 NAND 布局、长度、CRC、EOF 与取消，宿主通过独立 native view 保留源身份 / 压缩几何；格式依据与边界见 sercomm-firmware/LOVELYCARVE.md。 |
| `backhand` | `0.25.5` | [bf678c7f9237](https://github.com/wcampbell0x2a/backhand/commit/bf678c7f923799a57d972cf695daf69d8c6ddafb) | 升级 0.25.1 → 0.25.5；保留精简特性、std I/O 别名及可读错误信息，修复 Windows 根路径判断；2026-10-21 对照 FMK c72f45d7a062 补 DD-WRT v3 hsqt/tqsh、逐块 LZMA 参数与 v3/v4 精确范围读取；v3 adaptive / 标准 LZMA 复用 lzma-rust2 并去除 adaptive C/C++ 依赖，补终止、EOF 与输出限制，另补 v1/v2 有界大小端读者、尾片段、跨元数据块及有符号 / 缺失时间；无 EOS 块以 Rust lzma-rs 交叉验证最终 range code，另将 XZ / Zstandard 读取改用 lzma-rust2 / ms-compress-ruzstd，补完整输入、校验和、索引和内存上限；C Zstandard 写入仅保留为宿主不启用的独立特性。见 backhand/LOVELYCARVE.md。 |
| `lzma-rs` | `0.3.0` | [da82bd118299](https://github.com/gendx/lzma-rs/commit/da82bd1182993a07db035e285a8f8a87d32a30c2) | 发布包保留原始 MIT 来源；补显式严格 LZMA 完成接口，校验已知输出长度后的 range code 与真实 EOF，供旧 SquashFS 无 EOS 块独立核对；未引入 C 开发依赖，见 LOVELYCARVE.md。 |
| `bitlocker` | `0.3.5` | [e6674dcda241](https://github.com/SecurityRonin/bitlocker-forensic/commit/e6674dcda2413b1a02a915f2255af8fda787a154) | 2026-10-13 对照 libbde 补六种 AES、变长扇区、Vista/EOW、BEK/clear/VMK/FVEK 和 metadata 查询；验证边界见 [BITLOCKER](../../docs/formats/BITLOCKER.md)。2026-11-30 读取改为经 `ReadAt` 按偏移、成段读入并原地解密，见 LOVELYCARVE.md。 |
| `btrfs-diskformat` | `0.5.1` | [bb84745422ed](https://github.com/GodTamIt/btrfs-diskformat/commit/bb84745422ed2c2aa99b3b151f6247a3b51638f4) | 已最新；保留 zerocopy Immutable 兼容补丁。 |
| `cdfs` | `0.2.3` | [8cc434a31983](https://git.sr.ht/~az1/iso9660-rs/commit/8cc434a319832ae43d1c7685477809d75f313990) | 发布版本及核心解析器已最新；保留现有独立 crate 布局。 |
| `cmpfs` | `0.1.0` | [3a73ee28fdab](https://github.com/Dil4rd/dpp/commit/3a73ee28fdab192fcdfbe8edcad7b520867f2417) | 共享 Apple decmpfs 解码器；libfsapfs 对照补 LZFSE stored marker、RAW 标记与资源偏移表边界，供 APFS/HFS+ 使用；压缩文件按块解码，可从任意偏移读取。 |
| `elephant-diffuser` | `0.1.2` | crates.io 包，[de038b9fa8f6](https://github.com/SecurityRonin/elephant-diffuser/commit/de038b9fa8f641589667d279299c4fbff24fb003) | 2026-11-30 带入，供 BitLocker 0x8000 / 0x8001 使用：真实扇区长度的解密改为一次转换成字、只在首尾五个字取模、四字一组按常数轮换，更新及其顺序不变；其他长度与 `encrypt` 保持上游实现。见 LOVELYCARVE.md。 |
| `ewf` | `0.4.10` | [c456f993f683](https://github.com/SecurityRonin/ewf-forensic/commit/c456f993f68385f3438b3ff16ba5ab6fd0850fb4) | 来源记录与上游最新提交一致，保留现有本地补丁。 |
| `exfat` | `0.1.0` | [b930023e0636](https://github.com/obhq/exfat/commit/b930023e06363371b1f26df1f45e17eaa0c7a290) | 保留删除项修复；本地 VDL 尾部、严格簇链、簇链按需读取、没有结束标记或没有簇的目录、良性条目、原始属性/extent、UTF-16 与时间补丁见 [FAT](../../docs/formats/FAT.md)。 |
| `ext4-view` | `1.0.0` | [8facbf4c2986](https://github.com/nicholasbishop/ext4-view-rs/commit/8facbf4c2986b7e2dbdef92514d696f1559a2b90) | 升级 0.9.3 → 1.0.0；保留 inode 索引 API（含 `inode_location`）、128 字节 inode 校验和；日志回放自行实现，支持所有 jbd2 格式、日志绕回与跨事务撤销；块缓存的空槽不再冒充第 0 块；`Layout` 供重复打开、组相联块缓存与顺序预读、成批读组描述符、CRC32C 硬件指令、按块读目录，见 [LOVELYCARVE.md](ext4-view/LOVELYCARVE.md)；本地内联数据、EA-inode、meta_bg 等能力补丁见 [EXT](../../docs/formats/EXT.md)。 |
| `fatfs` | `0.4.0` | [2aefc2a027ce](https://github.com/rafalh/rust-fatfs/commit/2aefc2a027ce94ed0671752814dac203f0450e11) | 保留显式 root_dir 生命周期；本地目录项偏移与起始簇、可单独保留的目录项、簇链防环、有限 extent 与大扇区补丁见 [FAT](../../docs/formats/FAT.md)。 |
| `gpt` | `4.1.0` | [73086deff58c](https://github.com/Quyzi/gpt/commit/73086deff58cb3c741b2ba51a53a2a7c6231a3f1) | 同步上游整数边界测试修正；保留精简测试依赖。 |
| `hfsplus` | `0.4.0` | [3a73ee28fdab](https://github.com/Dil4rd/dpp/commit/3a73ee28fdab192fcdfbe8edcad7b520867f2417) | 2026-10-13 对照 libfshfs 95 API：完整 fork 与属性续接、固定名称规则（名称里的 `/` 在路径中为 `:`）、硬链接、逻辑压缩读取及严格 B-tree / 来源校验；Apple 表 APSL 归属见 LOVELYCARVE.md。 |
| `dokan-rust`（`dokan` / `dokan-sys`） | `0.3.1+dokan206` | crates.io 包，[d88cbf15d681](https://github.com/dokan-dev/dokan-rust/commit/d88cbf15d681b37b4cb5cd5e79f0f90d877219b5) | 2026-11-28 带入：去掉 `dokan-sys` 的构建脚本与随包 Dokany C 源码，改为与 MemProcFS 相同的运行时加载 `dokan2.dll`（先 System32，再程序目录），x64 与 ARM64 共用；调用约定改为 `extern "system"`；上游 master 已升至 Dokany 2.3 头文件但未发布，绑定仍停在 2.0.6 API。见 dokan-rust/LOVELYCARVE.md。 |
| `ios-backup` | `0.1.0` | [8d8cef447ae2](https://github.com/SecurityRonin/ios-backup-forensic/commit/8d8cef447ae212e7dd22dc0425156bf4ddfcfa05) | 来源记录与上游最新提交一致，保留现有本地补丁。 |
| `luks` | `0.1.8` | [284f06487d7a](https://github.com/SecurityRonin/luks-forensic/commit/284f06487d7a66f13ed27c61be5e26f0863c0e4f) | 来源记录与上游最新提交一致，保留现有本地补丁。2026-11-30 数据段读取改为经 `ReadAt` 按偏移、成段读入并原地解密，见 LOVELYCARVE.md。 |
| `magika` | `1.1.1-dev` | [26b6a9ba7e92](https://github.com/google/magika/commit/26b6a9ba7e92f2b0a3745970a9190ec0dde9bf83) | 同步最后的 ORT 兼容源码（RAR MIME 修正）；上游 2.0.0-dev 已迁至 tract 且未发布，本次不迁移推理运行时，也不降级至 1.1.0。 |
| `ort-sys` | `2.0.0-rc.12` | crates.io 包，[079ecb47034e](https://github.com/pykeio/ort/commit/079ecb47034ec8188e3a06fc04f49ec28a6499e8) | 仅供 `src-tauri/components` 通过 `[patch.crates-io]` 使用；`copy_dylibs` 改为从最近的 `build` 目录推出 profile 目录，适配 Cargo 新的 build-dir 布局，其余源码与下载清单不变，见 LOVELYCARVE.md。 |
| `notatin` | `1.0.1` | [ae3a70611bc3](https://github.com/strozfriedberg/notatin/commit/ae3a70611bc37b2ca04637671ceb14ccab9d5a87) | 同步默认分支的 nom 8 / thiserror 2 解析器和版权更新；保留独立 crate 布局。2026-11-29 修正已删除单元恢复漏扫最后一个 hive bin，供注册表原类型视图使用，见 LOVELYCARVE.md 与 [REGISTRY](../../docs/formats/REGISTRY.md)。 |
| `evtx` | `0.15.1` | crates.io 包，[7653a95c81d2](https://github.com/omerbenamram/EVTX/commit/7653a95c81d23fb3f2bf111ccd7d8df377ddd693)（`v0.15.1`） | 2026-11-29 带入，供事件日志原类型视图使用；源码不变，清单去掉 serde_json `preserve_order`（避免特性合并改变宿主全部 JSON 的键序）与 log 的静态级别，不带 `evtx_dump` / 基准程序及其依赖；上游单元测试所需样本不随仓库提供。见 LOVELYCARVE.md 与 [EVTX](../../docs/formats/EVTX.md)。 |
| `ntfs` | `0.4.0` | [47ae0168f6c6](https://github.com/ColinFinck/ntfs/commit/47ae0168f6c607208b27c61ed89b4ffac9a3c99a) | 默认分支运行时代码已最新；保留损坏 attribute-list 迭代终止修复；按属性类型在解引用前过滤，避免重解析查询展开无关的过期引用；成批读取文件记录，按运行读取属性值，并新增 WOF 的 XPRESS 解码器，见 ntfs/LOVELYCARVE.md。 |
| `qcow2` | `0.1.3-lovelycarve` | [3ed3ff55b96a](https://github.com/vasi/qcow2-rs/commit/3ed3ff55b96a2f519216ace7b3a02ac29bf8ba65) | 2026-10-13 对照 libqcow 全部 42 API；原创 Rust v1/2/3、DEFLATE、RAW/QCOW 父链、legacy AES、元数据/seek/cancel；边界及许可证见 LOVELYCARVE.md 与 [QCOW](../../docs/formats/QCOW.md)。 |
| `realm-db-reader` | `0.2.1` | [e6c90c65c04b](https://github.com/maartenstaa/realm-db-reader/commit/e6c90c65c04b1e3fcfef796571a664bfa98e2f5b) | 发布版本和运行时代码已最新；保留内存读取及空表补丁。 |
| `refs-reader` | `0.1.0` | [391c1bd56986](https://github.com/b3nguang/refsprogs/commit/391c1bd56986142fc359288b7d2cb41cb3eb3680) | 核对 feature/build-librefs-dll；指定来源分支未变化。Rust 移植不能直接覆盖为 C 源码。 |
| `rsqlite-vfs` | `0.2.0` | [3d8318430bac](https://github.com/Spxg/sqlite-wasm-rs/commit/3d8318430bacd7d6a1aafdf5b5e54fb0fee8d451) | 升级 0.1.1 → 0.2.0；文件表、文件内容和错误槽使用 Arc/Mutex，注册操作串行化；应用改用新导入 API。 |
| `rufs` | `0.6.0` | [36bc35a5fb9e](https://github.com/realchonk/fuse-ufs/commit/36bc35a5fb9e05e214fa3d9619822763d7d8cb9b) | 同步 bincode-next 3.1.1 和 MSRV 1.90；保留 Windows 只读移植和解码器 API。 |
| `sqlite-core` | `0.12.0` | [df511309e086](https://github.com/SecurityRonin/sqlite-forensic/commit/df511309e086825fb194ea8a721e94bbd0033fe0) | 来源记录与上游最新提交一致，保留现有本地补丁。 |
| `udif` | `0.4.2` | [3a73ee28fdab](https://github.com/Dil4rd/dpp/commit/3a73ee28fdab192fcdfbe8edcad7b520867f2417) | 升级 0.3.4 → 0.4.2；采用上游有边界的块解码及纯 Rust XZ。本地新增 `partition` 模块按块表按需读取分区（`PartitionReader`、`ReadAt`），数据分叉校验和分段流式计算，mish 块数预留受数据长度限制，见 `udif/LOVELYCARVE.md`。 |
| `vdi` | `0.2.0` | [f1f88806c260](https://github.com/cohaereo/vdi-rs/commit/f1f88806c26042de342d1fbcb7f286590686e2fc) | 发布版本已最新；保留稀疏块、边界检查和 positioned I/O 重写。 |
| `veracrypt` | `0.3.0` | [e3883a5b347f](https://github.com/SecurityRonin/veracrypt-forensic/commit/e3883a5b347f50b51de70ca08655b2fd4b0885b2) | 2026-11-24 以 VeraCrypt 源码为准改写：BLAKE2s / Argon2id、TrueCrypt 迭代次数、Camellia / Kuznyechik 及全部级联、密钥文件、隐藏 / 备份 / 系统加密卷头、并行头部搜索与按偏移读取；见 LOVELYCARVE.md 与 [VERACRYPT](../../docs/formats/VERACRYPT.md)。 |
| `vhd` | `0.1.4` | [2835523fe39c](https://github.com/SecurityRonin/vhd-forensic/commit/2835523fe39c16740133dc8d51932cad46bcc4b6) | 来源记录与上游最新提交一致，保留现有本地补丁。 |
| `vhdx` | `0.4.1` | [b03f1f5c1be9](https://github.com/SecurityRonin/vhdx-forensic/commit/b03f1f5c1be960d79af73f895017169171c00996) | 增加父盘定位器解析及父盘身份与几何校验，见 [VHD / VHDX](../../docs/formats/VHD.md)。 |
| `vmdk` | `0.8.4` | [8a9831125c6d](https://github.com/SecurityRonin/vmdk-forensic/commit/8a9831125c6db5cff9a24414481037487a92d410) | 来源记录与上游最新提交一致，保留现有本地补丁。 |
| `vsc` | `0.2.2` | [0af70bed6910](https://github.com/SecurityRonin/vsc-forensic/commit/0af70bed6910fef542224ecd94928b4bc0ae920b) | 2026-10-13 对照 libvshadow 全部 48 个 API；补块/区间枚举、seek/read、严格 catalog/存储头与 NTFS 尺寸校验；真实双副本验证及限制见 [VSS](../../docs/formats/VSS.md)。 |
| `xfs-fuse` | `0.6.0` | [2ea4e250db00](https://github.com/KhaledEmaraDev/xfuse/commit/2ea4e250db00d3f0f845499c8a83f85b9a77b7f8) | 合入上游 v1 inode / real-time 标记；本地 XFS 1–5、目录、属性、checked extent/范围读取、纳秒时间与 meta UUID 补丁见 [XFS](../../docs/formats/XFS.md)。无独立 real-time 设备时拒绝正文。未引入上游 FUSE 服务或 libfsxfs C 实现。 |
| `xts-mode` | `0.5.1` | crates.io 包，[0f8aca7a340a](https://github.com/pheki/xts-mode/commit/0f8aca7a340af8a33ea3bc149303812370e84f6e) | 2026-11-30 带入，BitLocker、LUKS、FileVault 与 APFS 共用：扇区内的整块每批 32 块交给 AES 后端并行处理，tweak 序列、密文窃取与接口不变；发布包不含上游的 OpenSSL 样本，改用 Python `cryptography`（OpenSSL）生成的独立向量。见 LOVELYCARVE.md。 |
| `zfs` | `0.1.0` | [原来源](https://github.com/Hopffenn/zfs-rs) | 原来源不可访问。现有稳定 Rust 移植已加入四份标签校验、可变 uberblock 槽、大 dnode 和系统属性 spill，文件的数据位置可脱离对象集保存，LZ4 块按块指针记录的逻辑大小解码。磁盘格式参照 [OpenZFS](https://github.com/openzfs/zfs)。 |

`leveldb-rs-binding` 是已移除 LevelDB/MMKV 功能后遗留的空目录，没有被 Git 跟踪的源码或 Cargo 依赖，不属于待更新库。

## 验证入口

- 后端：`just fmt`、`just check`、`just clippy`、`just test --jobs 1`。Windows 页面文件不足时避免并行编译全部示例。
- 独立库：`just test-vendor <目录名>`；已有专用 reader 配方仍优先使用。
- ext4 原始夹具来自上游并校验 SHA-256，详见 `ext4-view/test_data/README.md`；测试通过 Rust zstd 在内存解码，不依赖系统 zstd 程序。`Ext4::size_from_superblock` 将主超级块的解析和尺寸校验复用于宿主的签名恢复。
- 可选外部镜像/oracle 未提供时，忽略的测试不代表真实镜像已验证。

| 新增 vendor | 来源 | 本地范围 |
| --- | --- | --- |
| `phdi` | [libyal/libphdi fb132dceb2a1](https://github.com/libyal/libphdi/commit/fb132dceb2a1a43c2597b10bbf9e65757d08cf7c)，能力 / 格式参照；原创 Rust 0.1.0 / AGPL-3.0-only | v2 XML、Plain / Sparse / Split / 差分父链、可取消读取、seek / 元数据 / 限额；只读接入宿主与 CLI，无 C/DLL。56 API 对照、公开单 extent 验证与限制见 [PHDI](../../docs/formats/PHDI.md) 和目录内 ORIGIN.md。 |
| `smraw` | [libyal/libsmraw adfa6b8bc861](https://github.com/libyal/libsmraw/commit/adfa6b8bc8617226805926180244c774366aad30)，公开能力参照；原创 Rust 0.1.0 / AGPL-3.0-only | 单文件/分段 RAW I/O、数字/字母发现、缺段与稳定性检查、取消、句柄上限、新输出写入和调用者元数据；显式强行模式提供连续前缀、短读诊断、越界清零与 Windows 单次临时重试，宿主审计补零。无 C/DLL，不解析 .info。读取接入宿主；72 API 对照见 [SMRAW](../../docs/formats/SMRAW.md) 与目录内 ORIGIN.md。 |
| `gzipf` | [libyal/libgzipf d1b4e6ba5911](https://github.com/libyal/libgzipf/commit/d1b4e6ba5911e1b86a3f9d4ca3fd31f1d69a6b68)，公开能力参照；原创 Rust 0.1.0 / AGPL-3.0-only | GZIP 流与多成员元数据读取、CRC/长度校验、seek、限额和取消；不含上游 C 源码或 DLL，接入 tar.gz / tgz、Docker / OCI GZIP 层与小米备份。42 API 对照与验证边界见 [GZIP](../../docs/formats/GZIP.md)、目录内 ORIGIN.md。 |
| `filevault` (`core` / `forensic`) | [857e04033e09](https://github.com/SecurityRonin/filevault-forensic/commit/857e04033e09c84324948b2cbfdd9e043b24d62b)，0.1.5 / Apache-2.0 | libfvde 对照补受检 metadata copies、多 LV、碎片映射、CF plist、恢复 key、取消与读完整性；实际调用 audit_info。见 [FILEVAULT](../../docs/formats/FILEVAULT.md) 和目录内 LOVELYCARVE.md。 |

## KeePass KDBX 读取库

`kdbx`（`kdbx-reader` 0.1.0）是 pykeepass 4.2.0 读取部分的 Rust 改写，来源
[libkeepass/pykeepass aec256659e7b](https://github.com/libkeepass/pykeepass/commit/aec256659e7b2b497a37891476241b720f60c84e)
（GPL-3.0），按 GPL-3.0-only 分发并保留许可证全文。保留头部、密钥派生、载荷解密与校验、受保护值、XML 模型和只读查询；
写入、保存与种子轮换没有移植。按 KeePass 2.x 补充 `Meta/HeaderHash` 比对、受保护附件的内部流顺序、Argon2 密钥参数与关联数据、
未标明时区的时间和资源上限；Salsa20 在库内实现，其余使用 RustCrypto。pykeepass 自带的 KeePass / KeePassXC 测试库保留原许可证
与哈希，独立合成语料由 `scripts/make-kdbx-fixtures.py` 生成。改写范围见 [ORIGIN.md](kdbx/ORIGIN.md)，能力与验证见
[KDBX](../../docs/formats/KDBX.md)。

## MINIFS 原创读取库

`minifs` 0.1.0 是本仓库原创、AGPL-3.0-only 的独立 Rust 库，没有外部解析器源码上游。
格式参照 [MiniFS 2024 论文](https://arxiv.org/html/2407.05064v1) 并核对官方 Archer C6 v4 固件；
LZMA 复用 Apache-2.0 的 `lzma-rust2`。没有复制无明确代码许可的 H4lo Python 提取器。
库接口、限额、夹具许可与验证来源见 [minifs/README.md](minifs/README.md) 和
[MINIFS](../../docs/formats/MINIFS.md)。

## F2FS / EROFS

- `f2fs-reader`：只读元数据解码改造自 `KarpelesLab/fstool` 0.5.0 / MIT，独立 inode / 目录 / 读路径
  为本仓库 AGPL-3.0-only；固定来源见 [ORIGIN.md](f2fs-reader/ORIGIN.md)，未引入 writer。
- `lamfold-erofs` 0.1.3，`fabaad6af0c28b80535307b339b84110f3a3c12e` / MIT OR Apache-2.0；
  复用已 vendored 的 lamfold，校验和、卷边界、限额和时间补丁见 [LOVELYCARVE.md](lamfold-erofs/LOVELYCARVE.md)。
- mkfs 工具生成的公开样本保留原许可证与哈希；F2FS 的 syzkaller 样本为 Apache-2.0。

## qnx-reader（原创）

纯 Rust QNX4 / QNX6 Power-Safe / MMI 只读库，AGPL-3.0-only；未移植内核 C 驱动。格式参考 Linux v6.12 公开布局及 NFI qnxmount 的 Apache-2.0 Kaitai 结构。真实 QNX6 工具生成夹具与 TAR 来自 NFI qnxmount `11c8a7f9ee9b945d584263743f6ea8524e8776d2`，其许可证和生成脚本保留在 `qnx-reader/tests/fixtures/`，来源与 SHA-256 见 manifest.json。合成数据及生成器为 CC0；能力、拒绝策略与验证边界见 [QNX](../../docs/formats/QNX.md)。

QNX ETFS 支持对照 [QNX mketfs 文档](https://qnx.com/developers/docs/7.1/com.qnx.doc.neutrino.utilities/topic/m/mketfs.html) 和同一提交的 [NFI ETFS 位布局](https://github.com/NetherlandsForensicInstitute/qnxmount/blob/11c8a7f9ee9b945d584263743f6ea8524e8776d2/qnxmount/etfs/parser.ksy)。原生 ETFS 闪存镜像、QNX TAR 与事务导出沿用该许可证，哈希见同一 manifest。[ETFS 支持范围](../../docs/formats/QNX_ETFS.md)

QNX EFS 支持对照 [QNX mkefs 文档](https://www.qnx.com/developers/docs/7.1/com.qnx.doc.neutrino.utilities/topic/m/mkefs.html) 和同一提交的 [NFI EFS 位布局](https://github.com/NetherlandsForensicInstitute/qnxmount/blob/11c8a7f9ee9b945d584263743f6ea8524e8776d2/qnxmount/efs/parser.ksy)。原生 F3S 镜像与 QNX TAR 沿用 Apache-2.0。[EFS 支持范围](../../docs/formats/QNX_EFS.md)

## UDF

`lamfold-udf` 0.1.1 来源于 [lamco-admin/lamfold fabaad6af0c28](https://github.com/lamco-admin/lamfold/tree/fabaad6af0c28b80535307b339b84110f3a3c12e/crates/lamfold-udf)，MIT OR Apache-2.0。复用既有 lamfold；补 descriptor tag / CRC、物理 / metadata / VAT / sparable 分区映射与边界检查、512–4096 字节块、FE / EFE、AED 续链、稀疏区、符号链接、时间与资源限额；不含 C/DLL。固定来源、本地改造和上游 mkudffs / Linux 内核夹具见 [LOVELYCARVE.md](lamfold-udf/LOVELYCARVE.md) 与 [UDF](../../docs/formats/UDF.md)。

## Minix FS

`minix-reader` 0.1.0 元数据解析改造自 [danifunker/rusty-backup 6e044a314f65](https://github.com/danifunker/rusty-backup/blob/6e044a314f6523045999058f85a882c1eeb64b50/src/fs/minix.rs)，保留 Dani 作者署名和 AGPL v3，独立库按 AGPL-3.0-only 分发。补大小端、位图 / 数据边界、V3 派生 first zone、完整间接寻址、多 block zone、精确范围读、缓存限额和时间角色；没有复制写入 / 修复或内核 C 实现。util-linux 官方 mkfs / fsck 转储提供独立布局样本，来源 / 许可 / 哈希见 [ORIGIN.md](minix-reader/ORIGIN.md)；功能与方言边界见 [Minix FS](../../docs/formats/MINIX.md)。

## 传统 HFS 只读适配

`classic-hfs` 0.1.0：元数据 / MacRoman 来自 fstool 0.5.0 固定提交
`b30823f25b6eef5ea9b6de45876f31c2b8f2d70a`（MIT）；HFS collation 来自 rusty-backup
`6e044a314f6523045999058f85a882c1eeb64b50`（AGPL-3.0，继承 hfsutils GPL-2.0-or-later 表）。
改造为严格 B-tree / 位图 / extent 校验、双 fork 范围读取及独立本地时间；不含 C 或写入代码。
外部 hfsutils 样本与原创 Python 样本均保留来源和哈希；详见 [ORIGIN.md](classic-hfs/ORIGIN.md)
和 [CLASSIC_HFS.md](../../docs/formats/CLASSIC_HFS.md)。`lamfold` 新增默认空值的 `LocalFileTimes`
/ `local_timestamps` 接口，避免把传统 HFS 无偏移本地时间标成 UTC；现有 UTC 接口不变。

## Reiser4 只读适配

`reiser4-reader` 0.1.0 是原创 Rust 读取器，参考维护者的 reiser4progs 1.2.2 与内核树。
原生工具仅用来生成和对照两种测试卷。固定提交、生成方法和校验值见
[ORIGIN.md](reiser4-reader/ORIGIN.md) 与 [Reiser4 能力说明](../../docs/formats/REISER4.md)。

## ReiserFS v3 只读适配

`reiserfs-reader` 0.1.0：格式布局与读取算法来自 rusty-backup 0.1.0 固定提交
`6e044a314f6523045999058f85a882c1eeb64b50`（AGPL-3.0）；适配前也检查了 unearth 0.4.0，
后者仅有识别器，未复制或链接。改为按键区间遍历，补足旧 / 新位图、混合键、目录可见位、
对象身份、稀疏 / 尾部映射、分配与完整性校验；无 C / 驱动 / 写入 / 日志回放。
外部样本和独立 Python 夹具保留许可与哈希，见 [ORIGIN.md](reiserfs-reader/ORIGIN.md)
和 [REISERFS.md](../../docs/formats/REISERFS.md)。

## Linux JFS 只读适配

`jfs-reader` 0.1.0：布局与读取算法来自 rusty-backup 0.1.0 固定提交
`6e044a314f6523045999058f85a882c1eeb64b50`（AGPL-3.0），树校验参考 / 改造自
partmgr 0.1.2 提交 `d074f660e81dfa6ade66cd07400b7421ad9eb9b9`（MIT）。
修正位图字索引、内部 xtree 逻辑寻址与续槽语义，扩展多 IAG、块大小、目录索引、链接和 EA；
不包含 C 文件系统代码、写入或日志回放。来源与许可见 [ORIGIN.md](jfs-reader/ORIGIN.md)，
能力与限制见 [JFS.md](../../docs/formats/JFS.md)。

## Amiga OFS / FFS 与 RDB

`amiga-ffs` 0.4.0、`amiga-rdb` 0.4.1，Simon Dick，MIT OR Apache-2.0。
保留发布包与原许可，固定提交 / crate 哈希见各目录的 ORIGIN.md。均添加独立 workspace；
FFS 的唯一源码补丁在 `src/file.rs`：收集数据指针前按逻辑大小限制总数，避免畸形链扩大分配。
RDB 的大型上游 lib.rs 保持原样。检材仅实现只读 BlockSource，不能调用写入 API。

`amiga-reader` 为 AGPL-3.0-only 适配：分配位图、头 / 名称 / 目录哈希校验、硬链接身份、
Latin-1、无时区日期、精确范围读取与 FFS 连续块合并。lamfold 增加默认
`inode_identity` / `read_link_text`：名称头日期与共享对象身份分开，显示文本与链接原始字节分开。
RDB 保留设备分区跨度和 DosEnvec 文件系统几何，限制链与读次数，拒绝 BADB 重映射。
来源和独立 amitools 夹具边界见 [ORIGIN.md](amiga-reader/ORIGIN.md) 与
[格式说明](../../docs/formats/AMIGA.md)。

## BeFS（BeOS / Haiku BFS）

`befs-reader` 0.1.0：读取布局 / 算法适配自 rusty-backup 0.1.0 的 `src/fs/bfs.rs`，
固定提交 `6e044a314f6523045999058f85a882c1eeb64b50`（AGPL-3.0）。
以 Haiku `660ea78079ca9ee36623a0562208476bce89b11e` 的原生定义核对几何、B+tree、
run 范围、属性及时间语义；保留 MIT 参考代码许可。实现为只读 BlockSource 上的独立纯 Rust 库，
加入位图 / 重叠校验、有限缓存、精确范围读取、明确 dirty 拒绝与无损 UTF-8。

默认不把 BeOS 计数位解释为 Haiku 亚秒，也不将保留字虚构为 ctime；原始时间字和显式
Haiku 编码解释在 Rust API 中提供。原生 Haiku 官方镜像及独立发布系统包通过完整校验和审计，
不随仓库分发；自制夹具为 CC0-1.0。见 [ORIGIN.md](befs-reader/ORIGIN.md) 与
[格式说明](../../docs/formats/BEFS.md)。

## GFS1

`gfs1-reader` 0.1.0（AGPL-3.0-only）由 LovelyCarve 以 Rust 实现。磁盘布局和日志头检查依据 Red Hat GFS 源码，
卷由 Cluster 2.03.05 原生工具格式化并对照验证。[ORIGIN.md](gfs1-reader/ORIGIN.md)

## GFS2

`gfs2-reader` 0.1.0：适配前检索现有 Rust 代码，复用 unearth 的 MIT 超级块识别布局，
新增纯 Rust 的资源组、目录、文件、日志及 EA 读取；固定版本、许可和原生
mkfs / Linux kernel / fsck 验证见 [ORIGIN.md](gfs2-reader/ORIGIN.md)。

## OCFS1

`ocfs1-reader` 0.1.0 是原创纯 Rust 读取器，参考 Oracle 原始提交归档中的
OracleCFS 1.2 磁盘结构。原始来源与独立夹具见 [ORIGIN.md](ocfs1-reader/ORIGIN.md)。

## OCFS2 (2026-10-24)

`ocfs2-reader` 0.1.0：先检索现有 Rust 库，复用 unearth 的 MIT 超级块前缀布局
[bc891261221f](https://github.com/MarcelRoozekrans/unearth/blob/bc891261221f5f5134269780d6c206725b21d52e/src/ocfs2.rs)，
新增分配链 / 位图、内联和索引目录、extent / refcount、稀疏 / unwritten、扩展属性
及全部 slot 干净状态检查。Linux 四种块大小的原生逐文件核对和来源哈希见
[ORIGIN.md](ocfs2-reader/ORIGIN.md)；能力与限制见 [OCFS2](../../docs/formats/OCFS2.md)。
原创 Rust 为 AGPL-3.0-only；没有引入 C / FUSE / 外部提取器。

## NILFS2 (2026-10-24)

`nilfs2-reader` 0.1.0：先检索现有 Rust 库，复用 unearth 的 MIT 超级块前缀位置
[bc891261221f](https://github.com/MarcelRoozekrans/unearth/blob/bc891261221f5f5134269780d6c206725b21d52e/src/nilfs2.rs)，
新增双副本 / 日志 CRC、DAT、分配位图、direct / B-tree、当前与历史检查点读取。
原生 Linux 五组镜像包含实际 GC 搬移和两个保留 snapshot，完整来源、哈希及限制见
[ORIGIN.md](nilfs2-reader/ORIGIN.md) 与 [NILFS2](../../docs/formats/NILFS2.md)。
原创 Rust 为 AGPL-3.0-only；没有引入 C 文件系统库、挂载依赖或外部提取器。

## bcachefs

先检索现有 Rust 库，选择 MIT `rust-fs-bcachefs` 0.4.2，固定提交
`53eb12044f3f6dab498c11c2044748f4591cb4e5`，以及其固定的 MIT
`rust-fs-core` 0.3.14 / `19449ad4926d09447d19440c6312ba544b50bf4b`。
生产只启用 Rust 只读接口，证据不实现写接口；原生工具只用于外部测试。
本地补丁保留子卷 / snapshot 身份，限制范围读取的分配和缓存，验证桶边界和父链；
独立适配器保留原生 inode、时间角色和源读取错误。来源和全部补丁见
[读取器](rust-fs-bcachefs/ORIGIN.md)、[框架](rust-fs-core/ORIGIN.md) 与
[适配器 / 验证](bcachefs-reader/ORIGIN.md)；能力边界见
[BCACHEFS](../../docs/formats/BCACHEFS.md)。

## VMFS 5 / 6

`vmfs-reader` 0.1.0（AGPL-3.0-only）由 LovelyCarve 以 Rust 实现。格式对照采用 Fox-IT 的
`dissect.vmfs`（AGPL-3.0-or-later）固定提交 `0a385a1d80f5881f73402b7b847305dc478eae1c`。
上游 Python 读取器与测试镜像用于独立核验，构建和运行无需这些文件。样本来源、哈希验证和覆盖范围见
[ORIGIN.md](vmfs-reader/ORIGIN.md) 与 [VMFS](../../docs/formats/VMFS.md)。

## HPFS

`hpfs-reader` 0.1.0（AGPL-3.0-only）由 LovelyCarve 以 Rust 实现。磁盘结构对照 Linux HPFS
定义与 nepx 的 BSD-3-Clause `hpfsutils`。验证镜像由固定版本的工具生成，未引入 C 源码或运行时组件。
具体提交、临时工具修正和样本哈希见 [ORIGIN.md](hpfs-reader/ORIGIN.md)。

## VxFS

`vxfs-reader` 0.1.0 适配 `fs-unix` 0.2.1 的 MIT VxFS 读取算法，固定源码提交
`4969de813a1ec4439ccce69a1247c2ecf3f50cb4`。本地实现增加有界读取、链式对象定位表、
可寻址的逻辑范围读取、格式校验和宿主适配。原始许可、样本来源与哈希见
[ORIGIN.md](vxfs-reader/ORIGIN.md)。

## AIX JFS1

`aix-jfs-reader` 0.1.0 适配 `fs-unix` 0.2.1 的 MIT AIX JFS 读取算法，固定源码提交
`4969de813a1ec4439ccce69a1247c2ecf3f50cb4`。本地实现补齐备用超级块选择、打包片段与有界范围读取。
原始许可见 `LICENSE-MIT`，样本和来源见 [ORIGIN.md](aix-jfs-reader/ORIGIN.md)。

## UnixWare BFS

`unixware-bfs-reader` 0.1.0（AGPL-3.0-only）由 LovelyCarve 以 Rust 实现。磁盘字段对照 Linux、
util-linux 与 UnixWare 文档。空卷由 util-linux 格式化，含文件的测试卷以该卷为基础构造。
具体版本、样本与哈希见 [ORIGIN.md](unixware-bfs-reader/ORIGIN.md)。

## XDVDFS

`xdvdfs-reader` 0.1.0（AGPL-3.0-only）调用 crates.io 的 MIT 读取库 `xdvdfs` 0.8.3，增加
有界二叉目录遍历和文件范围读取。样本由 XboxDev 的独立工具生成，来源见
[ORIGIN.md](xdvdfs-reader/ORIGIN.md)。

## Xbox FATX / XTAF

`fatx-reader` 0.1.0（AGPL-3.0-only）由 LovelyCarve 以 Rust 实现。磁盘结构对照 XboxDev、
Velocity 和 Xbox 格式研究。样本由 libfatx 与 fatx-rs 独立生成并验证，具体版本与哈希见
[ORIGIN.md](fatx-reader/ORIGIN.md)。

## Macintosh MFS

`mfs-reader` 0.1.0（AGPL-3.0-only）由 LovelyCarve 以 Rust 实现。磁盘布局对照 Apple MFSLives
与 CiderPress II 的格式记录。常规样本由 macfs 生成并由 fs-mac 交叉验证。Apple 的 Disk Copy 4.2
样本作为外部对照，来源及双叉哈希见 [ORIGIN.md](mfs-reader/ORIGIN.md)。

## LittleFS

`littlefs-reader` 0.1.0（AGPL-3.0-only）由 LovelyCarve 以 Rust 实现。布局依据 LittleFS
v2.11.0 官方规范，外部官方实现生成并回读 2.0 / 2.1 测试镜像。来源、几何和哈希见
[ORIGIN.md](littlefs-reader/ORIGIN.md)。

## SPIFFS

`spiffs-reader` 0.1.0（AGPL-3.0-only）由 LovelyCarve 以 Rust 实现。布局对照 pellepl/spiffs，
样本由 ESP-IDF 官方生成器写入，小端样本经上游回读。来源及 SHA-256 见 [ORIGIN.md](spiffs-reader/ORIGIN.md)。

## HAMMER

`hammer-reader` 0.1.0（AGPL-3.0-only）由 LovelyCarve 以 Rust 实现。磁盘格式对照 DragonFly BSD，
样本由 `lh1` 的 HAMMER 格式化工具及其分配器生成。[ORIGIN.md](hammer-reader/ORIGIN.md)

## HAMMER2

`hammer2-reader` 0.1.0（AGPL-3.0-only）由 LovelyCarve 以 Rust 实现。磁盘格式对照 DragonFly BSD
和 libhammer2，原生样本由独立的 HAMMER2 makefs 生成。固定提交、样本及验证记录见
[ORIGIN.md](hammer2-reader/ORIGIN.md)。
