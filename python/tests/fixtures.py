"""Independent, invented fixtures: a FAT12 floppy, an MBR disk around it,
archives built with the standard library, and a truncated flat VMDK."""

from __future__ import annotations

import io
import struct
import tarfile
import zipfile
from pathlib import Path

SECTOR = 512
# The first data sector of a 1.44 MiB floppy: boot sector, two 9-sector FATs
# and a 14-sector root directory.
DATA_SECTOR = 33

HELLO = b"LovelyCarve read-only Python reader\n" * 7
NESTED = bytes(range(256)) * 2
REMOVED = b"deleted but recoverable\n"

# 2024-01-02 03:04:06, as FAT stores local time.
FAT_DATE = ((2024 - 1980) << 9) | (1 << 5) | 2
FAT_TIME = (3 << 11) | (4 << 5) | (6 // 2)


def fat12_table(entries: dict[int, int]) -> bytes:
    count = max(entries) + 2
    table = bytearray(count * 3 // 2 + 1)
    for cluster, value in entries.items():
        offset = cluster * 3 // 2
        if cluster % 2 == 0:
            table[offset] = value & 0xFF
            table[offset + 1] = (table[offset + 1] & 0xF0) | (value >> 8)
        else:
            table[offset] = (table[offset] & 0x0F) | ((value & 0x0F) << 4)
            table[offset + 1] = value >> 4
    return bytes(table)


def directory_entry(
    name: bytes,
    attributes: int,
    cluster: int,
    size: int,
    *,
    lowercase: bool = False,
    deleted: bool = False,
) -> bytes:
    entry = bytearray(32)
    entry[:11] = name
    if deleted:
        entry[0] = 0xE5
    entry[11] = attributes
    # Windows NT stores an all-lowercase 8.3 name as flags on the short name.
    entry[12] = 0x18 if lowercase else 0
    struct.pack_into("<HHH", entry, 14, FAT_TIME, FAT_DATE, FAT_DATE)
    struct.pack_into("<HH", entry, 22, FAT_TIME, FAT_DATE)
    struct.pack_into("<H", entry, 26, cluster)
    struct.pack_into("<I", entry, 28, size)
    return bytes(entry)


def cluster_offset(cluster: int) -> int:
    return (DATA_SECTOR + cluster - 2) * SECTOR


def fat12_volume() -> bytearray:
    """A 1.44 MiB FAT12 floppy:

    - ``hello.txt`` (cluster 2), stored as a lowercase short name;
    - ``SUBDIR`` (cluster 3) holding ``NESTED.BIN`` (cluster 5);
    - a deleted ``ONE.TXT`` whose cluster 4 is free but intact.
    """
    volume = bytearray(2880 * SECTOR)
    volume[:3] = b"\xeb\x3c\x90"
    volume[3:11] = b"LC-PY   "
    struct.pack_into(
        "<HBHBHHBHHHII", volume, 11, SECTOR, 1, 1, 2, 224, 2880, 0xF0, 9, 18, 2, 0, 0
    )
    volume[38] = 0x29
    volume[43:54] = b"LOVELYCARVE"
    volume[54:62] = b"FAT12   "
    volume[510:512] = b"\x55\xaa"
    table = fat12_table({0: 0xFF0, 1: 0xFFF, 2: 0xFFF, 3: 0xFFF, 5: 0xFFF})
    for sector in (1, 10):
        volume[sector * SECTOR : sector * SECTOR + len(table)] = table
    root = [
        directory_entry(b"HELLO   TXT", 0x20, 2, len(HELLO), lowercase=True),
        directory_entry(b"SUBDIR     ", 0x10, 3, 0),
        directory_entry(b"ONE     TXT", 0x20, 4, len(REMOVED), deleted=True),
    ]
    for index, entry in enumerate(root):
        offset = 19 * SECTOR + 32 * index
        volume[offset : offset + 32] = entry
    subdirectory = [
        directory_entry(b".          ", 0x10, 3, 0),
        directory_entry(b"..         ", 0x10, 0, 0),
        directory_entry(b"NESTED  BIN", 0x20, 5, len(NESTED)),
    ]
    for index, entry in enumerate(subdirectory):
        offset = cluster_offset(3) + 32 * index
        volume[offset : offset + 32] = entry
    for cluster, data in ((2, HELLO), (4, REMOVED), (5, NESTED)):
        volume[cluster_offset(cluster) : cluster_offset(cluster) + len(data)] = data
    return volume


#: The sector a far cluster of the floppy starts at: outside every block the
#: format probes read when an image opens.
FAR_SECTOR = 1300


def far_nested_volume() -> bytearray:
    """:func:`fat12_volume` with ``NESTED.BIN`` moved to :data:`FAR_SECTOR`."""
    volume = fat12_volume()
    far = FAR_SECTOR - DATA_SECTOR + 2
    struct.pack_into("<H", volume, cluster_offset(3) + 64 + 26, far)
    table = fat12_table({0: 0xFF0, 1: 0xFFF, 2: 0xFFF, 3: 0xFFF, far: 0xFFF})
    for sector in (1, 10):
        volume[sector * SECTOR : sector * SECTOR + len(table)] = table
    volume[cluster_offset(5) : cluster_offset(5) + len(NESTED)] = bytes(len(NESTED))
    volume[cluster_offset(far) : cluster_offset(far) + len(NESTED)] = NESTED
    return volume


def bitlocker_volume(size: int = 2 * 1024 * 1024) -> bytearray:
    """A volume that carries only the BitLocker boot sector signature."""
    volume = bytearray(size)
    volume[:3] = b"\xeb\x58\x90"
    volume[3:11] = b"-FVE-FS-"
    volume[510:512] = b"\x55\xaa"
    return volume


def mbr_disk(*partitions: tuple[int, int, bytes]) -> bytearray:
    """An MBR disk holding each ``(type, start sector, volume)`` partition."""
    end = max(start * SECTOR + len(volume) for _, start, volume in partitions)
    disk = bytearray(end)
    for index, (kind, start, volume) in enumerate(partitions):
        disk[start * SECTOR : start * SECTOR + len(volume)] = volume
        entry = 446 + 16 * index
        disk[entry + 4] = kind
        struct.pack_into("<II", disk, entry + 8, start, len(volume) // SECTOR)
    disk[510:512] = b"\x55\xaa"
    return disk


def _vmdk(directory: Path, name: str, extents: list[tuple[int, str]]) -> Path:
    descriptor = directory / name
    lines = [f'RW {sectors} FLAT "{file}" 0' for sectors, file in extents]
    descriptor.write_text(
        '# Disk DescriptorFile\ncreateType="monolithicFlat"\n' + "\n".join(lines) + "\n"
    )
    return descriptor


def truncated_vmdk(directory: Path, disk: bytes, *, keep: int) -> Path:
    """A flat VMDK over ``disk`` whose extent ends after ``keep`` bytes, so
    the rest of the disk is unreadable."""
    (directory / "truncated-flat.bin").write_bytes(disk[:keep])
    return _vmdk(directory, "truncated.vmdk", [(len(disk) // SECTOR, "truncated-flat.bin")])


def holed_vmdk(directory: Path, disk: bytes, *, start: int, sectors: int) -> Path:
    """A flat VMDK over ``disk`` with ``sectors`` unreadable sectors from
    ``start``: their extent file is empty."""
    end = start + sectors
    (directory / "head.bin").write_bytes(disk[: start * SECTOR])
    (directory / "hole.bin").write_bytes(b"")
    (directory / "tail.bin").write_bytes(disk[end * SECTOR :])
    total = len(disk) // SECTOR
    return _vmdk(
        directory,
        "holed.vmdk",
        [(start, "head.bin"), (sectors, "hole.bin"), (total - end, "tail.bin")],
    )


def tree_tar(path: Path) -> None:
    """A tar tree with directories, files and symbolic links:

    - ``etc/os-release`` → ``../usr/lib/os-release``;
    - ``etc/localtime`` → ``/usr/share/zoneinfo/UTC``, whose target is missing;
    - ``bin`` → ``usr/bin`` and ``lib`` → ``/usr/lib``;
    - ``loop-a`` and ``loop-b`` point at each other;
    - ``Docs/Guide.txt`` and ``Docs/guide.txt`` differ only in case.
    """
    with tarfile.open(path, "w") as archive:

        def add(name: str, data: bytes | None = None, *, target: str | None = None) -> None:
            info = tarfile.TarInfo(name)
            info.mtime = 1_700_000_000
            if target is not None:
                info.type = tarfile.SYMTYPE
                info.linkname = target
                archive.addfile(info)
            elif data is None:
                info.type = tarfile.DIRTYPE
                info.mode = 0o755
                archive.addfile(info)
            else:
                info.size = len(data)
                info.mode = 0o640
                archive.addfile(info, io.BytesIO(data))

        for directory in ("etc", "usr", "usr/lib", "usr/bin", "Docs"):
            add(directory)
        add("usr/lib/os-release", b"NAME=Invented\n")
        add("usr/bin/bash", b"\x7fELF invented")
        add("etc/os-release", target="../usr/lib/os-release")
        add("etc/localtime", target="/usr/share/zoneinfo/UTC")
        add("bin", target="usr/bin")
        add("lib", target="/usr/lib")
        add("loop-a", target="loop-b")
        add("loop-b", target="loop-a")
        add("Docs/Guide.txt", b"upper\n")
        add("Docs/guide.txt", b"lower\n")
        add("README.md", b"# invented\n")


def nested_zip(path: Path, *, compression: int = zipfile.ZIP_DEFLATED) -> None:
    with zipfile.ZipFile(path, "w", compression) as archive:
        archive.writestr("hello.txt", HELLO)
        archive.writestr("a/b/c.bin", NESTED)
        archive.writestr("a/notes.txt", b"one\r\ntwo\r\n")
