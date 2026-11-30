"""Read-only access to disk images, filesystems and archives.

Open evidence with :func:`open`, choose a :class:`Volume` from
:attr:`Image.volumes` and walk it with :class:`Path`, which follows
:mod:`pathlib`::

    import lovelycarve as lc

    with lc.open("disk.E01") as image:
        system = image.volume("part:2")
        hive = (system / "Windows/System32/config/SAM").read_bytes()

Files are returned as bytes; their formats are not parsed.
"""

from ._image import Image, Volume, open
from ._native import (
    BadRegion,
    CorruptDataError,
    Error,
    LockedVolumeError,
    ReadFaultError,
    UnsupportedFormatError,
    __version__,
)
from ._path import DataRun, FileDetails, Path, Stat

__all__ = [
    "BadRegion",
    "CorruptDataError",
    "DataRun",
    "Error",
    "FileDetails",
    "Image",
    "LockedVolumeError",
    "Path",
    "ReadFaultError",
    "Stat",
    "UnsupportedFormatError",
    "Volume",
    "__version__",
    "open",
]
