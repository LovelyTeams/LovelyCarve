# lovelycarve

`lovelycarve` 是 LovelyCarve 的 Python 只读读取库。它复用项目的 Rust 读取器，在脚本中打开磁盘镜像和归档，按路径浏览其中的卷与文件系统，读取文件、已删除条目和原始字节。安装 wheel 后可直接使用，无需安装桌面版或 CLI。

## 安装

使用 CPython 3.10 或更新版本。

```sh
python -m pip install lovelycarve
```

| 平台 | wheel 架构 |
| --- | --- |
| Windows | x64、ARM64 |
| macOS 15 或更新版本 | Apple Silicon、Intel |
| Linux（glibc 2.34 或更新版本） | x64、ARM64（`manylinux_2_34`） |

安装包与导入名均为 `lovelycarve`。各平台的 wheel 也随 GitHub Release 提供。[PyPI](https://pypi.org/project/lovelycarve/) · [GitHub Releases](https://github.com/LovelyTeams/LovelyCarve/releases)

## 快速开始

打开一份 E01，列出卷，再从 NTFS 卷中读出 SAM 配置单元、找出所有事件日志。把 `disk.E01` 换成你的镜像路径，`part:2` 换成 `image.volumes` 中的卷。

```python
import lovelycarve as lc

with lc.open("disk.E01") as image:
    print(image.format, image.size, image.partition_table)
    for volume in image.volumes:
        print(volume.id, volume.name, volume.filesystem, volume.size, volume.locked)

    system = image.volume("part:2")
    sam = (system / "Windows/System32/config/SAM").read_bytes()
    for log in (system / "Windows/System32/winevt/Logs").glob("*.evtx"):
        print(log, log.stat().size, log.stat().modified)
```

归档和目录检材只有一个卷，`image.root` 就是它的根目录。下面在 ZIP 中逐个计算 plist 的 SHA-256：

```python
from hashlib import sha256

import lovelycarve as lc

with lc.open("evidence.zip") as image:
    for path in image.root.rglob("*.plist"):
        digest = sha256()
        with path.open() as stream:
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(chunk)
        print(path, digest.hexdigest())
```

列目录时加 `deleted=True` 可看到已删除条目，它们和普通文件一样读取：

```python
for path in (system / "Users/alice/Documents").iterdir(deleted=True):
    stat = path.stat()
    if stat.deleted:
        print(path.name, stat.size, path.id)
        data = path.read_bytes()
```

## 镜像

`lc.open(path, faults="raise")` 只读打开镜像或归档并自动识别格式，返回 `Image`。用完调用 `close()`，或像上面一样用 `with`。

| 接口 | 说明 |
| --- | --- |
| `image.path`、`image.format`、`image.size`、`image.sector_size` | 路径、格式（如 `raw`、`ewf`、`vmdk`、`zip`）、逻辑字节数与扇区大小 |
| `image.partition_table`、`image.disk_id` | 分区表类型（`mbr`、`gpt`，整盘即一个卷时为 `volume`）与磁盘标识 |
| `image.volumes` | 镜像根下的卷，元组 |
| `image.volume(key)` | 按 ID（`part:2`）取卷，其次按唯一的名称；锁定分区列为 `unsupported:N`，也可写 `part:N` |
| `image.root` | 只有一个卷时，它的根目录 `Path`；有多个卷时抛 `ValueError` |
| `image.read(offset, size)` | 镜像逻辑字节，单次最多 64 MiB；对归档调用时读取容器本身 |
| `image.open()` | 镜像逻辑字节的可定位二进制流 |
| `image.bad_regions` | 读不出的源字节区间（`BadRegion(offset, length)`），见[坏区](#读取完整性与坏区) |

镜像的元数据在关闭后仍可查看，读取会抛 `ValueError`。

## 卷

`Volume` 是镜像根下的一个条目：分区、镜像根下的 Docker 容器集合，或归档 / 目录检材的根。

| 接口 | 说明 |
| --- | --- |
| `volume.id`、`volume.name` | 根条目 ID（`part:0`、`unsupported:1`、`zip:`）与显示名 |
| `volume.filesystem` | 文件系统或容器，如 `ntfs`、`ext4`、`fat12`、`apfscontainer`、`lvm`、`bitlocker`、`zip`；未识别时为 `None` |
| `volume.label`、`volume.guid` | 分区标签与 GPT 唯一分区 GUID（`uuid.UUID`） |
| `volume.offset`、`volume.size` | 分区在镜像中的字节偏移与长度；不是镜像中一段字节的卷为 `None` |
| `volume.encryption`、`volume.locked` | `bitlocker`、`luks` 或 `filevault`；加密且未解锁时 `locked` 为真 |
| `volume.root`、`volume / "a/b"`、`volume.joinpath(...)` | 卷内的 `Path` |
| `volume.node(id)` | 按节点 ID 找到节点的路径；在卷内逐层查找，含已删除条目，大卷上较慢 |
| `volume.read(offset, size)`、`volume.open()` | 分区的原始字节 |

锁定的卷和没有可读文件系统的卷不能浏览，分别抛 `LockedVolumeError` 和 `UnsupportedFormatError`；它们的原始字节仍可读取。解锁加密卷请使用桌面版或 CLI。

## 路径

`Path` 是卷内的路径，用法与标准库 `pathlib` 一致：`name`、`suffix`、`stem`、`parent`、`parents`、`parts`、`/` 与 `joinpath`、`with_name`、`with_suffix`、`with_stem`、`relative_to`（返回 `PurePosixPath`）、`is_relative_to`。`str(path)` 是卷内的 POSIX 路径（如 `/Windows/System32`），比较与哈希按卷和路径分量。`Path` 不代表主机文件，没有 `__fspath__`，不能传给 `open()` 或 `os` 函数。

路径在需要条目时才逐级查找，规则与 CLI 地址相同：

- 名称先精确匹配。没有精确匹配时，NTFS、FAT / exFAT、HFS+、HPFS、Xbox 文件系统、MFS 与不区分大小写的 APFS 卷接受唯一的忽略大小写匹配；其他文件系统只精确匹配。
- `..` 在符号链接之后按实际位置回到上级，不会越过卷根。
- 符号链接只在所在卷内跟随：相对目标从链接所在目录解析，绝对目标从链接所在卷的根解析（分区、逻辑卷、APFS 卷、btrfs 子卷或归档根），一条路径最多跟随 40 个链接。目标缺失、指向 Windows 盘符或成环时，链接视为断开。
- 按名称查找只看现存条目。`iterdir()`、`glob()`、`walk()` 返回的路径绑定到列出的条目，同名条目、已删除条目和虚拟文件都能直接使用；`path.id` 是节点 ID。

| 接口 | 说明 |
| --- | --- |
| `exists()`、`is_dir()`、`is_file()`、`is_symlink()` | 条目是否存在及其类型；断开或成环的链接不存在 |
| `stat()`、`lstat()` | `Stat`：`kind`（`dir`、`file`、`symlink`）、`size`、`inode`、`deleted`、`link_target` 与时间；`stat()` 跟随末尾的链接 |
| `readlink()`、`resolve()` | 链接中保存的目标，以及跟随路径上全部链接后的路径 |
| `iterdir(deleted=False, unallocated=False)` | 目录的条目；`deleted` 加入已删除条目，`unallocated` 加入 `$未分配簇`、`$DBR`、`$FAT1` 等虚拟文件 |
| `glob(pattern)`、`rglob(pattern)` | 与 `pathlib` 相同的通配；`case_sensitive` 默认按卷的规则，`**` 不进入符号链接，其他分量跟随链接，读不出的目录被跳过；同样接受 `deleted`、`unallocated` |
| `walk(top_down=True, on_error=None, follow_symlinks=False)` | 与 `pathlib.Path.walk` 相同，逐目录给出 `(目录, 子目录名, 文件名)`；`top_down` 时可原地修改子目录名来剪枝 |
| `open(mode="rb", buffering=-1)` | 只读二进制流；`"r"` 得到文本流，编码默认 UTF-8 |
| `read_bytes()`、`read_text(encoding=None)` | 整个文件的字节或文本（默认 UTF-8） |
| `details()` | `FileDetails`：权限位 `mode`、按文件头判断的 `mime`、`magic`、样本熵与数据段 `data_runs`；会读取文件开头 |

`Stat` 的时间为 `datetime`，精确到微秒：读取器给出时区偏移时带时区；FAT 等只记本地时间、偏移未知时不带时区，不会补成 UTC。`raw_times` 保留读取器给出的原始字符串，`datetime` 表示不了的值（如年份超出 9999）只在这里。`data_runs` 的物理偏移以文件系统读取器的约定为准。

## 读取文件

`path.open()` 返回可定位的只读二进制流，支持 `read`、`readinto`、`readline`、`peek`、`seek`、`tell` 与逐行迭代。小于 128 KiB 的读取经预读窗口，较大的读取直接交给读取器，无需再套 `io.BufferedReader`；`buffering` 改变预读窗口，`buffering=0` 关闭预读。

能按偏移读取的文件系统（NTFS、ext4、btrfs、XFS、APFS 等）直接读取所需范围。压缩归档成员和不支持随机访问的文件改为流式读取：向前读取和向前定位只经过一遍，向回定位时从文件开头重新读起。

## 读取完整性与坏区

默认 `faults="raise"`：源镜像有读不出的扇区（坏道、截断的分段或缺失的区段）时，读到它们的操作抛 `ReadFaultError`，异常的 `bad_regions` 列出这些区间，补零的字节不会交给调用方；打开镜像时的格式探测读到坏区同样失败。`faults="zero"` 时这些扇区按零返回并继续，所有补零的区间记入 `image.bad_regions`（关闭后仍可查看）。

读取到文件或镜像末尾时，结果截短到实际长度。格式定义的空洞和未初始化区域按格式返回零，不算坏区。文件在应有数据处读不全时抛 `CorruptDataError`。

## 异常

| 异常 | 含义 |
| --- | --- |
| `lovelycarve.Error` | 读取器失败的基类，`OSError` 的子类 |
| `UnsupportedFormatError` | 格式、版本或功能不受支持，或卷没有可浏览的文件系统 |
| `CorruptDataError` | 结构校验失败，或读取不完整 |
| `ReadFaultError` | 读到源镜像读不出的字节；`bad_regions` 列出区间 |
| `LockedVolumeError` | 卷已加密且未解锁 |
| `FileNotFoundError`、`NotADirectoryError`、`IsADirectoryError`、`PermissionError` | 与主机文件相同的情形；`filename` 为卷 ID 加路径，如 `part:2/Windows/x` |
| `ValueError`、`TypeError` | 参数无效，或在关闭的镜像 / 文件上操作 |

同名条目不唯一时抛 `Error`，请改用 `iterdir()` 返回的路径；符号链接成环时抛 `Error`，其 `errno` 为 `errno.ELOOP`。

## 线程与关闭

原生操作会释放 GIL，多个线程可以同时读取同一份镜像。每份镜像按需启动最多 8 个读取线程，每个线程保留已打开的文件系统，后续列目录和读取不必重新打开它；流式读取的文件各占一个线程，预读约 4 MiB。文件流的读取位置不在线程间同步，并行读取时各线程分别 `open()`。

`close()` 等待正在进行的调用结束，然后停止这些线程并释放镜像文件。之后镜像与已打开的文件流都不能再读取，关闭文件流只释放该流。

## 格式与范围

可读取 RAW / 分段 RAW、EWF、VMDK、VHD / VHDX、QCOW、VDI、DMG、AD1、TAR、ZIP、7z 等容器，并浏览其中支持的 NTFS、FAT / exFAT、ext、APFS 等文件系统。压缩容器可能使用读取器自行清理的临时文件。[格式与读取器指南](https://github.com/LovelyTeams/LovelyCarve/blob/main/docs/formats/README.md)

本库只读取镜像和归档，文件内容以字节返回，不解析文件格式。案件管理、索引、搜索、时间线、加密卷解锁、阵列组装、文件恢复与雕刻、导出、挂载和插件分析请使用桌面版或 CLI。[桌面版使用指南](https://github.com/LovelyTeams/LovelyCarve/blob/main/docs/USAGE.md) · [CLI 手册](https://github.com/LovelyTeams/LovelyCarve/blob/main/docs/CLI.md)

## 从源码构建

在仓库根目录运行以下命令。源码构建需要 Rust、uv 和目标平台的编译依赖。[开发指南](https://github.com/LovelyTeams/LovelyCarve/blob/main/docs/DEVELOPMENT.md)

```sh
just develop-python
just test-python
just build-python
```

开发环境位于 `python/.venv`，wheel 输出到 `dist-pack/python`，可用 `uv pip install <wheel路径>` 安装到目标环境。配方默认由 uv 使用 Python 3.15，可通过环境变量 `LOVELYCARVE_PYTHON` 或 just 变量 `python_version` 切换解释器。绑定的格式和 lint 检查分别使用 `just fmt-python` 与 `just clippy-python`。包的版本取自 `python/Cargo.toml`。

Windows 的 Python 扩展默认静态链接 `libssl_static.lib` 和 `libcrypto_static.lib`，采用与 Python 一致的动态 CRT。x64 默认从 OpenSSL 的 `lib/VC/x64/MD` 取库，构建 ARM64 时将 `OPENSSL_LIB` 指向 `lib/VC/arm64/MD`。可用 `OPENSSL_LIB` 和 `OPENSSL_LIBS` 覆盖目录与库名。

原生扩展通过 PyO3 使用 CPython 3.10 起的稳定 ABI，并以 Rust 后端的 `reader-library` 配置复用读取器。源码构建仍解析共享的 Cargo 依赖，扩展只链接读取所需的实现。
