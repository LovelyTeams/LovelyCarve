"""Seekable, read-only binary streams over files and byte ranges."""

from __future__ import annotations

import io
import operator
import os
from collections.abc import Callable
from typing import Any

from . import _native

#: Bytes a stream reads ahead for small reads. Reads at least this large go
#: to the readers directly and come back without another copy.
READ_AHEAD = 128 * 1024


class _ReadOnlyStream(io.BufferedIOBase):
    """``size`` bytes read through ``reader(position, length)``.

    Reads return exactly the bytes asked for before the end, and what is
    left past it. Reads smaller than ``read_ahead`` are served from a
    read-ahead window; larger ones, and every read when ``read_ahead`` is 0,
    go to the readers directly.
    """

    def __init__(self, size: int, reader: Callable[[int, int], bytes], read_ahead: int) -> None:
        super().__init__()
        self._size = size
        self._reader = reader
        self._read_ahead = read_ahead
        self._position = 0
        self._window = b""
        self._window_start = 0

    @property
    def mode(self) -> str:
        return "rb"

    @property
    def size(self) -> int:
        """Length of the stream in bytes."""
        return self._size

    def _check_open(self) -> None:
        if self.closed:
            raise ValueError("I/O operation on closed file")

    def readable(self) -> bool:
        self._check_open()
        return True

    def seekable(self) -> bool:
        self._check_open()
        return True

    def writable(self) -> bool:
        self._check_open()
        return False

    def write(self, buffer: Any) -> int:
        self._check_open()
        raise io.UnsupportedOperation("evidence is read-only")

    def truncate(self, size: int | None = None) -> int:
        self._check_open()
        raise io.UnsupportedOperation("evidence is read-only")

    def fileno(self) -> int:
        raise io.UnsupportedOperation("evidence streams have no host file descriptor")

    def detach(self) -> Any:
        raise io.UnsupportedOperation("evidence streams have no raw stream to detach")

    def tell(self) -> int:
        self._check_open()
        return self._position

    def seek(self, offset: int, whence: int = os.SEEK_SET) -> int:
        self._check_open()
        offset = operator.index(offset)
        whence = operator.index(whence)
        if whence == os.SEEK_SET:
            position = offset
        elif whence == os.SEEK_CUR:
            position = self._position + offset
        elif whence == os.SEEK_END:
            position = self._size + offset
        else:
            raise ValueError(f"invalid whence ({whence}, should be 0, 1 or 2)")
        if position < 0:
            raise ValueError(f"negative seek position {position}")
        self._position = position
        return position

    def _remaining(self, size: int | None) -> int:
        remaining = max(0, self._size - self._position)
        size = -1 if size is None else operator.index(size)
        return remaining if size < 0 else min(size, remaining)

    def _fill(self, length: int) -> None:
        """Read the window at the current position, at least ``length`` bytes."""
        wanted = min(max(self._read_ahead, length), self._size - self._position)
        self._window = self._reader(self._position, wanted)
        self._window_start = self._position

    def _take(self, length: int) -> bytes:
        """The next ``length`` bytes (at most one native read's worth)."""
        offset = self._position - self._window_start
        window = self._window
        if 0 <= offset and offset + length <= len(window):
            data = window if offset == 0 and length == len(window) else window[offset : offset + length]
        elif length >= self._read_ahead:
            data = self._reader(self._position, length)
        else:
            self._fill(length)
            data = self._window[:length]
        self._position += len(data)
        return data

    def read(self, size: int | None = -1) -> bytes:
        self._check_open()
        remaining = self._remaining(size)
        if remaining <= _native.MAX_READ:
            return self._take(remaining) if remaining else b""
        chunks = []
        while remaining:
            chunk = self._take(min(remaining, _native.MAX_READ))
            if not chunk:
                break
            chunks.append(chunk)
            remaining -= len(chunk)
        return b"".join(chunks)

    def read1(self, size: int | None = -1) -> bytes:
        return self.read(size)

    def readall(self) -> bytes:
        return self.read()

    def readinto(self, buffer: Any) -> int:
        self._check_open()
        with memoryview(buffer) as view, view.cast("B") as target:
            if target.readonly:
                raise TypeError("readinto() requires a writable buffer")
            length = min(len(target), _native.MAX_READ, self._remaining(-1))
            if length == 0:
                return 0
            data = self._take(length)
            target[: len(data)] = data
            return len(data)

    def readinto1(self, buffer: Any) -> int:
        return self.readinto(buffer)

    def peek(self, size: int = 0) -> bytes:
        """Bytes at the current position without moving it; at least one
        before the end."""
        self._check_open()
        if self._position >= self._size:
            return b""
        offset = self._position - self._window_start
        if not 0 <= offset < len(self._window):
            self._fill(max(size, 1))
            offset = 0
        return self._window[offset:]

    def readline(self, size: int | None = -1) -> bytes:
        self._check_open()
        limit = self._remaining(size)
        parts = []
        while limit > 0:
            offset = self._position - self._window_start
            if not 0 <= offset < len(self._window):
                self._fill(1)
                offset = 0
                if not self._window:
                    break
            end = min(len(self._window), offset + limit)
            newline = self._window.find(b"\n", offset, end)
            stop = end if newline < 0 else newline + 1
            parts.append(self._window[offset:stop])
            limit -= stop - offset
            self._position += stop - offset
            if newline >= 0:
                break
        return b"".join(parts)


class NodeFile(_ReadOnlyStream):
    """A file of a volume, opened by :meth:`lovelycarve.Path.open`.

    Files whose filesystem cannot seek (members of compressed archives, for
    example) are streamed: reading forward stays one pass, while a seek back
    starts the stream again from the file's beginning.
    """

    def __init__(self, native: _native.File, label: str, read_ahead: int = READ_AHEAD) -> None:
        super().__init__(native.size, native.read, read_ahead)
        self._native = native
        self._label = label

    def close(self) -> None:
        if not self.closed:
            self._window = b""
            self._native.close()
        super().close()

    def __repr__(self) -> str:
        return f"<lovelycarve.NodeFile {self._label!r}>"


class RangeFile(_ReadOnlyStream):
    """The raw bytes of an image or of a volume within it."""

    def __init__(
        self, image: _native.Image, start: int, size: int, label: str, read_ahead: int = READ_AHEAD
    ) -> None:
        super().__init__(
            size, lambda position, length: image.read(start + position, length), read_ahead
        )
        self._label = label

    def close(self) -> None:
        self._window = b""
        super().close()

    def __repr__(self) -> str:
        return f"<lovelycarve.RangeFile {self._label!r}>"
