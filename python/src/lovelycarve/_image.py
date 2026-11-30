"""Images and their volumes."""

from __future__ import annotations

import errno
import io
import operator
import os
import uuid
from typing import Any, Literal

from . import _native
from ._io import RangeFile
from ._path import Chain, Path, _Segment

_ENCRYPTION = frozenset({"bitlocker", "luks", "filevault"})
_FAULTS = ("raise", "zero")


def open(
    path: str | os.PathLike[str], *, faults: Literal["raise", "zero"] = "raise"
) -> Image:
    """Open the image or archive at ``path`` read-only, detecting its format.

    With ``faults="raise"`` (the default) a read that the source cannot
    fully supply raises :class:`ReadFaultError`, so no synthesized byte
    reaches the caller. With ``faults="zero"`` unreadable sectors read as
    zeros and are recorded in :attr:`Image.bad_regions`.
    """
    return Image(path, faults=faults)


def _unsigned(value: int, name: str) -> int:
    number = operator.index(value)
    if number < 0:
        raise ValueError(f"{name} must not be negative")
    return number


class Image:
    """An opened image or archive.

    Its metadata stays available after :meth:`close`; reads do not. Native
    work releases the GIL, and several threads may read at once.
    """

    def __init__(
        self, path: str | os.PathLike[str], *, faults: Literal["raise", "zero"] = "raise"
    ) -> None:
        if faults not in _FAULTS:
            raise ValueError(f"faults must be 'raise' or 'zero', not {faults!r}")
        self._faults = faults
        self._native = _native.Image(os.fspath(path), faults == "zero")
        try:
            info = self._native.info()
            self._path: str = info["path"]
            self._format: str = info["format"]
            self._size: int = info["size"]
            self._sector_size: int = info["sector_size"]
            self._partition_table: str | None = info["partition_table"]
            self._disk_id: str | None = info["disk_id"]
            # Folders and archives have no partitions: their one root is the source.
            self._logical = not info["partitions"]
            partitions = {partition["id"]: partition for partition in info["partitions"]}
            self._volumes = tuple(
                Volume._of(self, entry, partitions) for entry in self._native.roots()
            )
        except BaseException:
            self._native.close()
            raise

    @property
    def path(self) -> str:
        return self._path

    @property
    def format(self) -> str:
        """The detected source format, such as ``raw``, ``ewf``, ``vmdk`` or ``zip``."""
        return self._format

    @property
    def size(self) -> int:
        """Logical size in bytes: the disk an image holds, or an archive's own size."""
        return self._size

    @property
    def sector_size(self) -> int:
        return self._sector_size

    @property
    def partition_table(self) -> str | None:
        """The partition table scheme, such as ``mbr`` or ``gpt``; ``None`` without one."""
        return self._partition_table

    @property
    def disk_id(self) -> str | None:
        """The GPT disk GUID or MBR disk signature."""
        return self._disk_id

    @property
    def faults(self) -> str:
        return self._faults

    @property
    def volumes(self) -> tuple[Volume, ...]:
        """The entries of the image root: partitions, logical volumes found at
        the root, or the single root of an archive or folder."""
        return self._volumes

    def volume(self, key: str) -> Volume:
        """The volume with the ID ``key`` (``part:2``), or else the one volume
        named ``key``. A locked partition listed as ``unsupported:N`` also
        answers to ``part:N``."""
        for volume in self._volumes:
            number = volume.id.removeprefix("unsupported:")
            if volume.id == key or (number != volume.id and key == f"part:{number}"):
                return volume
        named = [volume for volume in self._volumes if volume.name == key]
        if len(named) == 1:
            return named[0]
        ids = ", ".join(volume.id for volume in (named or self._volumes))
        if named:
            raise ValueError(f"several volumes are named {key!r}; choose by ID: {ids}")
        raise KeyError(f"no volume {key!r}; volumes: {ids}")

    @property
    def root(self) -> Path:
        """The root of the image's only volume, as an archive or a single
        filesystem has it."""
        if len(self._volumes) != 1:
            raise ValueError(
                f"the image has {len(self._volumes)} volumes; choose one with image.volume()"
            )
        return self._volumes[0].root

    @property
    def bad_regions(self) -> tuple[_native.BadRegion, ...]:
        """Spans of the image the source could not supply so far."""
        return tuple(self._native.bad_regions())

    @property
    def closed(self) -> bool:
        return self._native.closed

    def read(self, offset: int, size: int) -> bytes:
        """At most ``size`` (up to 64 MiB) logical bytes at ``offset``; fewer
        only past the end."""
        return self._native.read(_unsigned(offset, "offset"), _unsigned(size, "size"))

    def open(self) -> RangeFile:
        """The image's logical bytes as a seekable binary stream."""
        if self.closed:
            raise ValueError("I/O operation on closed image")
        return RangeFile(self._native, 0, self._size, self._path)

    def close(self) -> None:
        """Release the image; calls already running finish first."""
        self._native.close()

    def __enter__(self) -> Image:
        if self.closed:
            raise ValueError("I/O operation on closed image")
        return self

    def __exit__(self, *exception: object) -> None:
        self.close()

    def __repr__(self) -> str:
        state = " closed" if self.closed else ""
        return f"<lovelycarve.Image {self._path!r} {self._format}{state}>"


def _partition_number(node_id: str) -> int | None:
    kind, _, number = node_id.partition(":")
    if kind in ("part", "unsupported") and number.isdigit():
        return int(number)
    return None


class Volume:
    """A volume of an image: a partition, a logical volume found at the image
    root, or the root of an archive or folder. ``volume / "a/b"`` builds a
    :class:`Path` from its root."""

    __slots__ = ("_image", "_entry", "_partition", "_chain", "_root")

    _image: Image
    _entry: _native.Entry
    _partition: dict[str, Any] | None
    _chain: Chain
    _root: Path

    @classmethod
    def _of(
        cls, image: Image, entry: _native.Entry, partitions: dict[int, dict[str, Any]]
    ) -> Volume:
        volume = object.__new__(cls)
        volume._image = image
        volume._entry = entry
        number = _partition_number(entry.id)
        volume._partition = partitions.get(number) if number is not None else None
        volume._chain = ((entry.name, entry.id),)
        volume._root = Path._make(volume, (), keep=(volume._chain, entry))
        return volume

    @property
    def image(self) -> Image:
        return self._image

    @property
    def id(self) -> str:
        """The root entry's ID: ``part:0``, ``lvm:0:1``, ``unsupported:2`` for
        a partition that cannot be browsed, or ``zip:`` for an archive."""
        return self._entry.id

    @property
    def name(self) -> str:
        return self._entry.name

    @property
    def filesystem(self) -> str | None:
        """The filesystem or container, such as ``ntfs``, ``ext4``, ``fat12``,
        ``apfscontainer``, ``bitlocker`` or ``zip``; ``None`` when unknown."""
        if self._partition is not None:
            kind = self._partition["kind"]
            return None if kind == "unknown" else kind
        if self._image._logical:
            return self._image.format
        return self.id.partition(":")[0]

    @property
    def label(self) -> str | None:
        return self._partition["label"] if self._partition is not None else None

    @property
    def offset(self) -> int | None:
        """Byte offset in the image, for a partition the image holds as is."""
        partition = self._partition
        return partition["offset"] if partition is not None and partition["in_image"] else None

    @property
    def size(self) -> int | None:
        """Length in bytes of a partition."""
        return self._partition["length"] if self._partition is not None else None

    @property
    def guid(self) -> uuid.UUID | None:
        """The GPT unique partition GUID."""
        raw = self._partition["guid"] if self._partition is not None else None
        return uuid.UUID(bytes=raw) if raw else None

    @property
    def encryption(self) -> str | None:
        """``bitlocker``, ``luks`` or ``filevault`` for an encrypted partition."""
        kind = self._partition["kind"] if self._partition is not None else None
        return kind if kind in _ENCRYPTION else None

    @property
    def locked(self) -> bool:
        """Whether the volume is encrypted and not unlocked. Unlocking needs
        the desktop app or the CLI."""
        return self.encryption is not None and self.id.startswith("unsupported:")

    @property
    def root(self) -> Path:
        return self._root

    def __truediv__(self, segment: _Segment) -> Path:
        return self._root / segment

    def joinpath(self, *segments: _Segment) -> Path:
        return self._root.joinpath(*segments)

    def node(self, node_id: str) -> Path:
        """The path of the node ``node_id``, found by searching the volume
        breadth-first, deleted entries and virtual files included. Slow on
        large volumes; keep the paths a listing returns instead."""
        if node_id == self.id:
            return self._root
        self._check_readable()
        found = self._image._native.locate(self._chain[0], node_id)
        if found is None:
            raise FileNotFoundError(errno.ENOENT, "No such node", f"{self.id} node {node_id}")
        chain = tuple(found[0])
        parts = tuple(name for name, _ in chain[1:])
        return Path._make(self, parts, base=(chain[:-1], len(parts) - 1), keep=(chain, found[1]))

    def _byte_range(self) -> tuple[int, int]:
        offset = self.offset
        if offset is None or self.size is None:
            raise io.UnsupportedOperation(f"volume {self.id} is not a byte range of the image")
        return offset, self.size

    def read(self, offset: int, size: int) -> bytes:
        """At most ``size`` (up to 64 MiB) raw bytes of the partition at
        ``offset``; fewer only past its end."""
        start, length = self._byte_range()
        offset = _unsigned(offset, "offset")
        size = min(_unsigned(size, "size"), max(0, length - offset))
        return self._image._native.read(start + offset, size)

    def open(self) -> RangeFile:
        """The partition's raw bytes as a seekable binary stream."""
        start, length = self._byte_range()
        if self._image.closed:
            raise ValueError("I/O operation on closed image")
        return RangeFile(self._image._native, start, length, f"{self._image.path}:{self.id}")

    def _check_readable(self) -> None:
        if self.locked:
            raise _native.LockedVolumeError(
                f"volume {self.id} is locked ({self.encryption}); "
                "unlock it in the desktop app or the CLI"
            )
        if self.id.startswith("unsupported:"):
            raise _native.UnsupportedFormatError(
                f"volume {self.id} ({self.filesystem or 'unknown'}) holds no filesystem "
                "the readers can browse"
            )

    def __repr__(self) -> str:
        return f"<lovelycarve.Volume {self.id} {self.name!r} {self.filesystem}>"
