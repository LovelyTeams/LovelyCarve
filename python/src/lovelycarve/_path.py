"""Paths inside a volume, modelled on :mod:`pathlib`."""

from __future__ import annotations

import errno
import fnmatch
import io
import os
import re
import sys
from collections import defaultdict
from collections.abc import Callable, Iterator
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from functools import total_ordering
from pathlib import PurePosixPath
from typing import TYPE_CHECKING, Any, Union

from . import _native
from ._io import READ_AHEAD, NodeFile

if TYPE_CHECKING:
    from ._image import Image, Volume

#: ``(name, id)`` pairs from the volume root down to an entry.
Chain = tuple[tuple[str, str], ...]
_Resolved = tuple[Chain, _native.Entry]
_Segment = Union[str, PurePosixPath]

_MODES = frozenset({"r", "rt", "tr", "rb", "br"})
_TIMESTAMP = re.compile(
    r"(\d{4})-(\d\d)-(\d\d)T(\d\d):(\d\d):(\d\d)(?:\.(\d+))?(Z|[+-]\d\d:\d\d)?"
)
_TIME_FIELDS = ("modified", "accessed", "changed", "created", "birth")
_ISO_8601_FRACTIONS = sys.version_info >= (3, 11)


def _timestamp(text: str | None) -> datetime | None:
    """A reader timestamp as a datetime: aware when it states its offset,
    naive for local times whose offset is unknown (``-00:00`` or none)."""
    if text is None:
        return None
    if _ISO_8601_FRACTIONS:
        # Python 3.11 reads RFC 3339 itself, `Z` and nanoseconds included.
        try:
            return datetime.fromisoformat(text.removesuffix("-00:00"))
        except ValueError:
            return None
    match = _TIMESTAMP.fullmatch(text)
    if match is None:
        return None
    year, month, day, hour, minute, second, fraction, zone = match.groups()
    try:
        tzinfo = None
        if zone == "Z":
            tzinfo = timezone.utc
        elif zone is not None and zone != "-00:00":
            sign = -1 if zone[0] == "-" else 1
            tzinfo = timezone(sign * timedelta(hours=int(zone[1:3]), minutes=int(zone[4:6])))
        microsecond = int((fraction or "")[:6].ljust(6, "0"))
        return datetime(
            int(year), int(month), int(day), int(hour), int(minute), int(second),
            microsecond, tzinfo=tzinfo,
        )
    except ValueError:
        return None


_UNPARSED = object()


class Stat:
    """The attributes a directory lists for an entry.

    Timestamps are datetimes, truncated to microseconds: aware when the
    reader states their offset, naive for local times with an unknown
    offset. ``raw_times`` keeps the reader's exact strings, including values
    a datetime cannot hold. A timestamp is parsed when first read.
    """

    __slots__ = ("_entry", "_raw", "_times")

    def __init__(self, entry: _native.Entry) -> None:
        self._entry = entry
        self._raw: tuple[str | None, ...] | None = None
        self._times: list[Any] | None = None

    @property
    def kind(self) -> str:
        """``dir``, ``file``, ``symlink``, or ``unallocated`` for a partition
        without a readable filesystem."""
        return self._entry.kind

    @property
    def size(self) -> int:
        return self._entry.size

    @property
    def inode(self) -> int | None:
        return self._entry.inode

    @property
    def deleted(self) -> bool:
        return self._entry.deleted

    @property
    def link_target(self) -> str | None:
        return self._entry.link_target

    def _strings(self) -> tuple[str | None, ...]:
        if self._raw is None:
            self._raw = self._entry.timestamps
        return self._raw

    def _time(self, index: int) -> datetime | None:
        if self._times is None:
            self._times = [_UNPARSED] * len(_TIME_FIELDS)
        value = self._times[index]
        if value is _UNPARSED:
            value = self._times[index] = _timestamp(self._strings()[index])
        return value

    @property
    def modified(self) -> datetime | None:
        return self._time(0)

    @property
    def accessed(self) -> datetime | None:
        return self._time(1)

    @property
    def changed(self) -> datetime | None:
        """When the metadata changed: ctime, or the NTFS MFT entry change time."""
        return self._time(2)

    @property
    def created(self) -> datetime | None:
        return self._time(3)

    @property
    def birth(self) -> datetime | None:
        return self._time(4)

    @property
    def raw_times(self) -> dict[str, str]:
        return {
            name: value
            for name, value in zip(_TIME_FIELDS, self._strings())
            if value is not None
        }

    def _key(self) -> tuple[Any, ...]:
        return (self.kind, self.size, self.inode, self.deleted, self.link_target,
                self._strings())

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, Stat):
            return NotImplemented
        return self._key() == other._key()

    def __hash__(self) -> int:
        return hash(self._key())

    def __repr__(self) -> str:
        fields = [f"kind={self.kind!r}", f"size={self.size!r}", f"inode={self.inode!r}",
                  f"deleted={self.deleted!r}"]
        if self.link_target is not None:
            fields.append(f"link_target={self.link_target!r}")
        fields += [f"{name}={self._time(index)!r}" for index, name in enumerate(_TIME_FIELDS)
                   if self._strings()[index] is not None]
        return f"Stat({', '.join(fields)})"


@dataclass(frozen=True)
class DataRun:
    """A span of a file's data. The base of ``physical_offset`` depends on
    the filesystem reader."""

    logical_offset: int
    physical_offset: int
    length: int


@dataclass(frozen=True)
class FileDetails:
    """What reading a file's metadata and first bytes tells about it."""

    size: int
    mode: int | None
    mime: str
    magic: bytes | None
    entropy: float | None
    data_runs: tuple[DataRun, ...]


class _Selection:
    """Options and caches of one glob."""

    def __init__(
        self, image: Image, case_sensitive: bool | None, deleted: bool, unallocated: bool
    ) -> None:
        self.image = image
        self.case_sensitive = case_sensitive
        self.deleted = deleted
        self.unallocated = unallocated
        self._rules: dict[str, bool] = {}
        self._matchers: dict[tuple[str, bool], Callable[[str], Any]] = {}

    def ignores_case(self, directory: str) -> bool:
        if self.case_sensitive is not None:
            return not self.case_sensitive
        if directory not in self._rules:
            self._rules[directory] = self.image._native.ignores_case(directory)
        return self._rules[directory]

    def rule_below(self, entry: _native.Entry, inherited: bool) -> bool:
        """The case rule inside ``entry``: its own when it starts a volume."""
        return self.ignores_case(entry.id) if entry.volume_root else inherited

    def matcher(self, part: str, ignore_case: bool) -> Callable[[str], Any] | None:
        """A name test for ``part``; ``None`` when every name matches."""
        if part == "*":
            return None
        key = (part, ignore_case)
        if key not in self._matchers:
            flags = re.IGNORECASE if ignore_case else 0
            self._matchers[key] = re.compile(fnmatch.translate(part), flags).match
        return self._matchers[key]

    def children(self, directory: Path) -> list[Path] | None:
        """The paths of the entries of ``directory``, or ``None`` when it
        cannot be listed."""
        try:
            return directory._children(self.deleted, self.unallocated)
        except OSError:
            return None


def _pattern_parts(pattern: _Segment) -> list[str]:
    text = str(pattern)
    if not text:
        raise ValueError(f"Unacceptable pattern: {pattern!r}")
    if text.startswith("/"):
        raise NotImplementedError("Non-relative patterns are unsupported")
    parts: list[str] = []
    for part in text.split("/"):
        if part in ("", "."):
            continue
        if part == "**" and parts and parts[-1] == "**":
            continue
        parts.append(part)
    if not parts:
        raise ValueError(f"Unacceptable pattern: {pattern!r}")
    return parts


@total_ordering
class Path:
    """A path inside one volume of an image, after :class:`pathlib.Path`.

    A path is lexical until an operation needs its entry. Its components are
    then looked up by the rules of the LovelyCarve CLI: names match exactly
    first; on volumes that ignore case (NTFS, FAT, exFAT, HFS+, ...) a unique
    case-insensitive match is accepted; symbolic links are followed within
    their volume, an absolute target starting at that volume's root. Paths
    from :meth:`iterdir`, :meth:`glob` and :meth:`walk` are bound to the
    entries their directory listed, so duplicate names, deleted entries and
    virtual files stay addressable. Lookups by name see live entries only.

    A path never names a host file: it has no ``__fspath__``.
    """

    __slots__ = ("_volume", "_parts", "_base", "_keep", "_follow", "_listing")

    def __init__(self, volume: Volume, *segments: _Segment) -> None:
        joined = volume.root.joinpath(*segments)
        self._volume = volume
        self._parts = joined._parts
        self._base = joined._base
        self._keep = joined._keep
        self._follow = joined._follow
        self._listing = None

    @classmethod
    def _make(
        cls,
        volume: Volume,
        parts: tuple[str, ...],
        base: tuple[Chain, int] | None = None,
        keep: _Resolved | None = None,
    ) -> Path:
        path = object.__new__(cls)
        path._volume = volume
        path._parts = parts
        path._base = base
        path._keep = keep
        path._follow = keep if keep is not None and keep[1].kind != "symlink" else None
        path._listing = None
        return path

    def _child(self, entry: _native.Entry, chain: Chain | None = None) -> Path:
        if chain is None:
            chain = self._resolve(True)[0]
        name = entry.name
        return Path._make(
            self._volume,
            (*self._parts, name),
            base=(chain, len(self._parts)),
            keep=((*chain, (name, entry.id)), entry),
        )

    def _children(self, deleted: bool, unallocated: bool) -> list[Path]:
        entries = self._entries(deleted, unallocated)
        chain = self._resolve(True)[0]
        return [self._child(entry, chain) for entry in entries]

    # Pure path operations.

    @property
    def volume(self) -> Volume:
        return self._volume

    @property
    def image(self) -> Image:
        return self._volume.image

    @property
    def parts(self) -> tuple[str, ...]:
        """The components below the volume root."""
        return self._parts

    @property
    def name(self) -> str:
        return self._parts[-1] if self._parts else ""

    @property
    def suffix(self) -> str:
        return PurePosixPath(self.name).suffix if self._parts else ""

    @property
    def suffixes(self) -> list[str]:
        return PurePosixPath(self.name).suffixes if self._parts else []

    @property
    def stem(self) -> str:
        return PurePosixPath(self.name).stem if self._parts else ""

    @property
    def parent(self) -> Path:
        if not self._parts:
            return self
        count = len(self._parts) - 1
        base = self._base if self._base is not None and self._base[1] <= count else None
        return Path._make(self._volume, self._parts[:count], base=base)

    @property
    def parents(self) -> tuple[Path, ...]:
        parents = []
        path = self
        while path._parts:
            path = path.parent
            parents.append(path)
        return tuple(parents)

    def joinpath(self, *segments: _Segment) -> Path:
        parts = list(self._parts)
        base = self._join_base()
        for segment in segments:
            if isinstance(segment, Path):
                raise TypeError("join strings onto a lovelycarve.Path, not another Path")
            text = os.fspath(segment) if isinstance(segment, PurePosixPath) else segment
            if not isinstance(text, str):
                raise TypeError(f"expected str or PurePosixPath, not {type(segment).__name__}")
            if text.startswith("/"):
                parts = []
                base = None
            parts.extend(part for part in text.split("/") if part not in ("", "."))
        return Path._make(self._volume, tuple(parts), base=base)

    def __truediv__(self, segment: _Segment) -> Path:
        # A walk lists each directory once; its names join without a lookup.
        if (
            self._listing is not None
            and isinstance(segment, str)
            and segment not in ("", ".", "..")
            and "/" not in segment
        ):
            matches = self._listing.get(segment, ())
            if len(matches) == 1:
                return self._child(matches[0])
        return self.joinpath(segment)

    def _join_base(self) -> tuple[Chain, int] | None:
        """Where a lookup below this path may start."""
        resolved = self._follow if self._follow is not None else self._keep
        if resolved is not None and resolved[1].kind == "dir":
            return (resolved[0], len(self._parts))
        return self._base

    def with_name(self, name: str) -> Path:
        if not self._parts:
            raise ValueError(f"{self!r} has an empty name")
        if not name or "/" in name or name in (".", ".."):
            raise ValueError(f"Invalid name {name!r}")
        return self.parent / name

    def with_stem(self, stem: str) -> Path:
        return self.with_name(stem + self.suffix)

    def with_suffix(self, suffix: str) -> Path:
        return self.with_name(str(PurePosixPath(self.name).with_suffix(suffix)))

    def relative_to(self, other: Path) -> PurePosixPath:
        """This path relative to ``other``, a path of the same volume."""
        if not self.is_relative_to(other):
            raise ValueError(f"{self!r} is not in the subpath of {other!r}")
        return PurePosixPath(*self._parts[len(other._parts):])

    def is_relative_to(self, other: Path) -> bool:
        return (
            isinstance(other, Path)
            and other._volume is self._volume
            and self._parts[: len(other._parts)] == other._parts
        )

    def as_posix(self) -> str:
        return str(self)

    def __str__(self) -> str:
        return "/" + "/".join(self._parts)

    def __repr__(self) -> str:
        return f"Path({self._volume.id!r}, {str(self)!r})"

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, Path):
            return NotImplemented
        return self._volume is other._volume and self._parts == other._parts

    def __lt__(self, other: Path) -> bool:
        if not isinstance(other, Path) or other._volume.image is not self._volume.image:
            return NotImplemented
        return (self._volume.id, self._parts) < (other._volume.id, other._parts)

    def __hash__(self) -> int:
        return hash((self._volume.id, self._parts))

    # Resolution.

    def _display(self) -> str:
        return f"{self._volume.id}{self}"

    def _resolve(self, follow: bool) -> _Resolved:
        """The chain and entry this path reaches, following a final link when
        ``follow`` is true."""
        resolved = self._follow if follow else self._keep
        if resolved is not None:
            return resolved
        self._volume._check_readable()
        start, count = self._base if self._base is not None else (self._volume._chain, 0)
        chain, entry = self._volume.image._native.resolve(
            list(start), list(self._parts[count:]), follow, self._display()
        )
        if entry is None:
            raise FileNotFoundError(errno.ENOENT, "No such file or directory", self._display())
        resolved = (tuple(chain), entry)
        if follow:
            self._follow = resolved
        else:
            self._keep = resolved
            if entry.kind != "symlink":
                self._follow = resolved
        return resolved

    def _directory(self) -> _Resolved:
        resolved = self._resolve(True)
        if resolved[1].kind != "dir":
            raise NotADirectoryError(errno.ENOTDIR, "Not a directory", self._display())
        return resolved

    def _entries(self, deleted: bool, unallocated: bool) -> list[_native.Entry]:
        self._volume._check_readable()
        entry = self._directory()[1]
        return self._volume.image._native.children(entry.id, deleted, unallocated)

    @property
    def id(self) -> str:
        """The node ID of the entry this path names (a link itself, not its target)."""
        return self._resolve(False)[1].id

    def exists(self, *, follow_symlinks: bool = True) -> bool:
        try:
            self._resolve(follow_symlinks)
        except (FileNotFoundError, NotADirectoryError):
            return False
        except _native.Error as error:
            if error.errno == errno.ELOOP:
                return False
            raise
        return True

    def _kind(self, follow: bool) -> str | None:
        try:
            return self._resolve(follow)[1].kind
        except (FileNotFoundError, NotADirectoryError):
            return None
        except _native.Error as error:
            if error.errno == errno.ELOOP:
                return None
            raise

    def is_dir(self) -> bool:
        return self._kind(True) == "dir"

    def is_file(self) -> bool:
        return self._kind(True) == "file"

    def is_symlink(self) -> bool:
        return self._kind(False) == "symlink"

    def stat(self, *, follow_symlinks: bool = True) -> Stat:
        """The entry's attributes as its directory lists them."""
        return Stat(self._resolve(follow_symlinks)[1])

    def lstat(self) -> Stat:
        return self.stat(follow_symlinks=False)

    def readlink(self) -> str:
        """The target of a symbolic link, as the volume stores it."""
        entry = self._resolve(False)[1]
        if entry.kind != "symlink":
            raise OSError(errno.EINVAL, "Invalid argument", self._display())
        if entry.link_target is None:
            raise _native.Error(f"{self._display()}: the volume holds no target for this link")
        return entry.link_target

    def resolve(self) -> Path:
        """The path every symbolic link on the way leads to."""
        chain, entry = self._resolve(True)
        parts = tuple(name for name, _ in chain[1:])
        base = (chain[:-1], len(parts) - 1) if parts else None
        return Path._make(self._volume, parts, base=base, keep=(chain, entry))

    def details(self) -> FileDetails:
        """Mode, MIME type, leading bytes, sample entropy and data runs of a
        file. Reads the start of the file."""
        self._volume._check_readable()
        entry = self._resolve(True)[1]
        if entry.kind == "dir":
            raise IsADirectoryError(errno.EISDIR, "Is a directory", self._display())
        details = self._volume.image._native.details(entry.id)
        magic = details["magic_hex"]
        return FileDetails(
            size=details["size"],
            mode=details["mode"],
            mime=details["mime"],
            magic=bytes.fromhex(magic) if magic else None,
            entropy=details["entropy"],
            data_runs=tuple(DataRun(*run) for run in details["data_runs"]),
        )

    # Directories.

    def iterdir(self, *, deleted: bool = False, unallocated: bool = False) -> Iterator[Path]:
        """The entries of this directory.

        ``deleted`` adds deleted entries (NTFS records, FAT and exFAT
        entries); ``unallocated`` adds the virtual files over unallocated
        space and filesystem system areas, such as ``$未分配簇`` and ``$FAT1``.
        """
        yield from self._children(deleted, unallocated)

    def glob(
        self,
        pattern: _Segment,
        *,
        case_sensitive: bool | None = None,
        deleted: bool = False,
        unallocated: bool = False,
    ) -> Iterator[Path]:
        """Paths below this directory that match ``pattern``, as
        :meth:`pathlib.Path.glob` matches them.

        ``case_sensitive`` defaults to the rule of each volume. ``**`` does
        not descend into symbolic links; other components follow them.
        Unreadable directories are skipped.
        """
        parts = _pattern_parts(pattern)
        directories_only = str(pattern).endswith("/")
        selection = _Selection(self._volume.image, case_sensitive, deleted, unallocated)
        try:
            entry = self._directory()[1]
        except (FileNotFoundError, NotADirectoryError):
            return
        rule = selection.ignores_case(entry.id)
        for path in self._select(parts, 0, selection, rule, None):
            if not directories_only or path.is_dir():
                yield path

    def rglob(
        self,
        pattern: _Segment,
        *,
        case_sensitive: bool | None = None,
        deleted: bool = False,
        unallocated: bool = False,
    ) -> Iterator[Path]:
        """:meth:`glob` with ``**/`` before ``pattern``."""
        return self.glob(
            f"**/{pattern}",
            case_sensitive=case_sensitive,
            deleted=deleted,
            unallocated=unallocated,
        )

    def _select(
        self,
        parts: list[str],
        index: int,
        selection: _Selection,
        ignore_case: bool,
        children: list[Path] | None,
    ) -> Iterator[Path]:
        part = parts[index]
        last = index + 1 == len(parts)
        if part == "**":
            for directory, below, rule in self._directories(selection, ignore_case, children):
                if last:
                    yield directory
                else:
                    yield from directory._select(parts, index + 1, selection, rule, below)
            return
        if part == "..":
            parent = self.joinpath("..")
            if parent.is_dir():
                if last:
                    yield parent
                else:
                    yield from parent._select(parts, index + 1, selection, ignore_case, None)
            return
        if children is None:
            children = selection.children(self)
            if children is None:
                return
        matches = selection.matcher(part, ignore_case)
        for child in children:
            if matches is not None and not matches(child._parts[-1]):
                continue
            if last:
                yield child
            elif child._kind(True) == "dir":
                rule = selection.rule_below(child._keep[1], ignore_case)
                yield from child._select(parts, index + 1, selection, rule, None)

    def _directories(
        self,
        selection: _Selection,
        ignore_case: bool,
        children: list[Path] | None,
    ) -> Iterator[tuple[Path, list[Path], bool]]:
        """This directory and every directory below it, each with the paths
        of its entries and its case rule; symbolic links are not followed."""
        pending = [(self, children, ignore_case)]
        seen = set()
        while pending:
            directory, below, rule = pending.pop()
            identity = directory._resolve(True)[1].id
            if identity in seen:
                continue
            seen.add(identity)
            if below is None:
                below = selection.children(directory) or []
            yield directory, below, rule
            for child in reversed(below):
                entry = child._keep[1]
                if entry.kind == "dir":
                    pending.append((child, None, selection.rule_below(entry, rule)))

    def walk(
        self,
        top_down: bool = True,
        on_error: Callable[[OSError], object] | None = None,
        follow_symlinks: bool = False,
        *,
        deleted: bool = False,
        unallocated: bool = False,
    ) -> Iterator[tuple[Path, list[str], list[str]]]:
        """Walk the tree below this directory as :meth:`pathlib.Path.walk`
        does: ``(dirpath, dirnames, filenames)`` per directory.

        Listing errors go to ``on_error`` or are ignored. With ``top_down``
        the caller may prune ``dirnames`` in place. ``dirpath / name`` uses
        the listing the walk already read.
        """
        # Each directory still to list, with the IDs above it: a directory is
        # skipped only where it would contain itself.
        pending: list[Any] = [(self, frozenset())]
        while pending:
            item = pending.pop()
            if len(item) == 3:
                yield item
                continue
            top, ancestors = item
            try:
                entries = top._entries(deleted, unallocated)
            except OSError as error:
                if on_error is not None:
                    on_error(error)
                continue
            chain, own = top._resolve(True)
            inside = ancestors | {own.id}
            listing: dict[str, list[_native.Entry]] = defaultdict(list)
            dirnames: list[str] = []
            filenames: list[str] = []
            children: dict[str, list[Path]] = defaultdict(list)
            for entry in entries:
                listing[entry.name].append(entry)
                child = top._child(entry, chain)
                directory = entry.kind == "dir" or (
                    follow_symlinks and entry.kind == "symlink" and child._kind(True) == "dir"
                )
                if directory:
                    dirnames.append(entry.name)
                    children[entry.name].append(child)
                else:
                    filenames.append(entry.name)
            top._listing = dict(listing)
            if top_down:
                yield top, dirnames, filenames
            else:
                pending.append((top, dirnames, filenames))
            below = []
            for name in dirnames:
                if children.get(name):
                    child = children[name].pop(0)
                    if child._resolve(True)[1].id not in inside:
                        below.append((child, inside))
            pending.extend(reversed(below))

    # Reading.

    def open(
        self,
        mode: str = "rb",
        buffering: int = -1,
        encoding: str | None = None,
        errors: str | None = None,
        newline: str | None = None,
    ) -> Any:
        """Open the file read-only.

        ``rb`` (the default) gives a seekable binary stream that reads small
        requests ahead in windows of ``buffering`` bytes (128 KiB by default,
        none with ``buffering=0``) and passes larger ones straight through;
        ``r`` gives a text stream decoded as UTF-8 unless ``encoding`` says
        otherwise.
        """
        if mode not in _MODES:
            raise ValueError(f"invalid mode {mode!r}: evidence opens read-only, as 'rb' or 'r'")
        binary = "b" in mode
        if binary and (encoding is not None or errors is not None or newline is not None):
            raise ValueError("binary mode doesn't take an encoding, errors or newline argument")
        if not binary and buffering == 0:
            raise ValueError("can't have unbuffered text I/O")
        self._volume._check_readable()
        entry = self._resolve(True)[1]
        if entry.kind == "dir":
            raise IsADirectoryError(errno.EISDIR, "Is a directory", self._display())
        read_ahead = READ_AHEAD if buffering in (-1, 1) else buffering
        stream = NodeFile(
            self._volume.image._native.open_file(entry.id), self._display(), read_ahead
        )
        if binary:
            return stream
        return io.TextIOWrapper(
            stream, encoding=encoding or "utf-8", errors=errors, newline=newline
        )

    def read_bytes(self) -> bytes:
        with self.open(buffering=0) as stream:
            return stream.readall()

    def read_text(
        self,
        encoding: str | None = None,
        errors: str | None = None,
        newline: str | None = None,
    ) -> str:
        """The file decoded as text, UTF-8 unless ``encoding`` says otherwise."""
        with self.open("r", encoding=encoding, errors=errors, newline=newline) as stream:
            return stream.read()
