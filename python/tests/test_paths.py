"""Path resolution, listings, globbing and walking."""

from __future__ import annotations

import errno
import os
import sys
import tempfile
import unittest
from datetime import datetime, timedelta, timezone
from unittest import mock
from pathlib import Path as HostPath
from pathlib import PurePosixPath

import lovelycarve as lc

import fixtures


class PathTestCase(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        directory = HostPath(temporary.name)
        floppy = directory / "floppy.img"
        floppy.write_bytes(fixtures.fat12_volume())
        tree = directory / "tree.tar"
        fixtures.tree_tar(tree)
        self.fat = lc.open(floppy)
        self.addCleanup(self.fat.close)
        self.tar = lc.open(tree)
        self.addCleanup(self.tar.close)


class ResolutionTests(PathTestCase):
    def test_fat_names_ignore_case_like_the_cli(self) -> None:
        root = self.fat.root
        hello = root / "hello.txt"
        for path in (root / "HELLO.TXT", root / "SUBDIR/../Hello.Txt", root / "/hello.txt",
                     root.joinpath("subdir", "..", "hello.txt")):
            self.assertEqual(path.id, hello.id, path)
        self.assertEqual((root / "subdir/nested.bin").read_bytes(), fixtures.NESTED)
        # `..` stops at the volume root.
        self.assertEqual((root / "../../hello.txt").read_bytes(), fixtures.HELLO)

    def test_tar_names_are_exact(self) -> None:
        docs = self.tar.root / "Docs"
        self.assertEqual((docs / "Guide.txt").read_bytes(), b"upper\n")
        self.assertEqual((docs / "guide.txt").read_bytes(), b"lower\n")
        with self.assertRaises(FileNotFoundError) as raised:
            (self.tar.root / "docs/guide.txt").read_bytes()
        self.assertEqual(raised.exception.errno, errno.ENOENT)
        self.assertEqual(raised.exception.filename, "tar:/docs/guide.txt")

    def test_symbolic_links_resolve_within_the_volume(self) -> None:
        root = self.tar.root
        for path in ("etc/os-release", "lib/os-release", "bin/../lib/os-release"):
            self.assertEqual((root / path).read_text(), "NAME=Invented\n", path)
        link = root / "etc/os-release"
        self.assertEqual(link.readlink(), "../usr/lib/os-release")
        self.assertEqual((link.lstat().kind, link.stat().kind), ("symlink", "file"))
        self.assertTrue(link.is_symlink() and link.is_file())
        self.assertEqual(str(link.resolve()), "/usr/lib/os-release")
        self.assertEqual(str((root / "bin").resolve()), "/usr/bin")
        self.assertEqual([path.name for path in (root / "bin").iterdir()], ["bash"])
        with self.assertRaises(OSError) as raised:
            (root / "README.md").readlink()
        self.assertEqual(raised.exception.errno, errno.EINVAL)

    def test_broken_and_looping_links(self) -> None:
        root = self.tar.root
        dangling = root / "etc/localtime"
        self.assertTrue(dangling.is_symlink())
        self.assertFalse(dangling.exists())
        self.assertTrue(dangling.exists(follow_symlinks=False))
        with self.assertRaises(FileNotFoundError):
            dangling.stat()
        loop = root / "loop-a"
        self.assertFalse(loop.exists())
        self.assertFalse(loop.is_file())
        with self.assertRaises(lc.Error) as raised:
            loop.read_bytes()
        self.assertEqual(raised.exception.errno, errno.ELOOP)

    def test_wrong_kinds(self) -> None:
        root = self.fat.root
        with self.assertRaises(NotADirectoryError):
            (root / "hello.txt/inner").stat()
        self.assertFalse((root / "hello.txt/inner").exists())
        with self.assertRaises(NotADirectoryError):
            list((root / "hello.txt").iterdir())
        with self.assertRaises(IsADirectoryError):
            (root / "SUBDIR").open()
        with self.assertRaises(FileNotFoundError):
            list((root / "missing").iterdir())

    def test_nodes_are_found_by_id(self) -> None:
        volume = self.fat.volumes[0]
        nested = volume / "SUBDIR/NESTED.BIN"
        found = volume.node(nested.id)
        self.assertEqual(str(found), "/SUBDIR/NESTED.BIN")
        self.assertEqual(found.read_bytes(), fixtures.NESTED)
        deleted = next(path for path in volume.root.iterdir(deleted=True) if path.stat().deleted)
        self.assertEqual(volume.node(deleted.id).read_bytes(), fixtures.REMOVED)
        self.assertIs(volume.node(volume.id), volume.root)
        with self.assertRaises(FileNotFoundError):
            volume.node("fat:part:0:missing")


class ListingTests(PathTestCase):
    def test_listings_add_deleted_entries_and_virtual_files_on_request(self) -> None:
        root = self.fat.root
        self.assertEqual(sorted(path.name for path in root.iterdir()), ["SUBDIR", "hello.txt"])
        deleted = [path for path in root.iterdir(deleted=True) if path.stat().deleted]
        self.assertEqual(len(deleted), 1)
        self.assertEqual(deleted[0].read_bytes(), fixtures.REMOVED)
        virtual = {path.name for path in root.iterdir(unallocated=True)} - {"SUBDIR", "hello.txt"}
        self.assertTrue({"$DBR", "$FAT1", "$FAT2"} <= virtual, virtual)
        self.assertEqual((root / "$FAT1").exists(), False)
        dbr = next(path for path in root.iterdir(unallocated=True) if path.name == "$DBR")
        self.assertEqual(dbr.read_bytes()[3:11], b"LC-PY   ")

    def test_stat_keeps_the_readers_times(self) -> None:
        stat = (self.fat.root / "hello.txt").stat()
        self.assertEqual((stat.kind, stat.size, stat.deleted), ("file", len(fixtures.HELLO), False))
        # FAT stores local time without an offset: the datetime stays naive.
        self.assertEqual(stat.modified, datetime(2024, 1, 2, 3, 4, 6))
        self.assertEqual(stat.raw_times["modified"], "2024-01-02T03:04:06.000")
        tar = (self.tar.root / "README.md").stat()
        self.assertEqual(tar.modified, datetime.fromtimestamp(1_700_000_000, timezone.utc))
        self.assertEqual(tar.modified.tzinfo, timezone.utc)

    def test_timestamps_parse_alike_on_every_python(self) -> None:
        from lovelycarve import _path

        utc = timezone.utc
        cases = {
            "2024-01-02T03:04:05Z": datetime(2024, 1, 2, 3, 4, 5, tzinfo=utc),
            "2024-01-02T03:04:05.1234567Z": datetime(2024, 1, 2, 3, 4, 5, 123456, tzinfo=utc),
            "2024-01-02T03:04:05.5+05:45": datetime(
                2024, 1, 2, 3, 4, 5, 500000, tzinfo=timezone(timedelta(hours=5, minutes=45))
            ),
            "2024-01-02T03:04:05.000": datetime(2024, 1, 2, 3, 4, 5),
            "2024-01-02T03:04:05-00:00": datetime(2024, 1, 2, 3, 4, 5),
            "+30828-09-14T02:48:05Z": None,
            "2024-01-02T03:04:60Z": None,
            "not a time": None,
        }
        for fast in (False, True) if sys.version_info >= (3, 11) else (False,):
            with mock.patch.object(_path, "_ISO_8601_FRACTIONS", fast):
                for text, expected in cases.items():
                    self.assertEqual(_path._timestamp(text), expected, (fast, text))

    def test_details_read_the_start_of_the_file(self) -> None:
        details = (self.fat.root / "hello.txt").details()
        self.assertEqual(
            (details.size, details.mime, details.magic),
            (len(fixtures.HELLO), "text/plain", fixtures.HELLO[:16]),
        )
        self.assertEqual(
            details.data_runs,
            (lc.DataRun(0, fixtures.cluster_offset(2), len(fixtures.HELLO)),),
        )
        self.assertEqual((self.tar.root / "usr/bin/bash").details().mode & 0o777, 0o640)

    def test_glob(self) -> None:
        root = self.tar.root
        names = lambda paths: sorted(str(path) for path in paths)  # noqa: E731
        self.assertEqual(names(root.glob("*.md")), ["/README.md"])
        self.assertEqual(names(root.glob("usr/*/*")), ["/usr/bin/bash", "/usr/lib/os-release"])
        self.assertEqual(names(root.glob("Docs/guide.txt")), ["/Docs/guide.txt"])
        self.assertEqual(
            names(root.glob("Docs/GUIDE.TXT", case_sensitive=False)),
            ["/Docs/Guide.txt", "/Docs/guide.txt"],
        )
        self.assertEqual(names(root.rglob("os-release")),
                         ["/etc/os-release", "/usr/lib/os-release"])
        self.assertEqual(names(root.glob("**/")), ["/", "/Docs", "/etc", "/usr", "/usr/bin",
                                                   "/usr/lib"])
        # Other components follow links; `**` does not.
        self.assertEqual(names(root.glob("bin/*")), ["/bin/bash"])
        self.assertEqual(names(root.glob("lib/../bin/bash")), ["/lib/../bin/bash"])
        fat = self.fat.root
        self.assertEqual(names(fat.glob("HELLO.*")), ["/hello.txt"])
        self.assertEqual(names(fat.glob("HELLO.*", case_sensitive=True)), [])
        self.assertEqual(names(fat.rglob("*.bin")), ["/SUBDIR/NESTED.BIN"])
        self.assertEqual(len(list(fat.rglob("*", deleted=True))), 4)
        for pattern, error in (("", ValueError), ("/etc", NotImplementedError)):
            with self.assertRaises(error):
                list(root.glob(pattern))
        self.assertEqual(list((root / "README.md").glob("*")), [])

    def test_walk(self) -> None:
        root = self.tar.root
        walked = [(str(top), sorted(dirs), sorted(files)) for top, dirs, files in root.walk()]
        self.assertEqual(walked[0], ("/", ["Docs", "etc", "usr"],
                                     ["README.md", "bin", "lib", "loop-a", "loop-b"]))
        self.assertEqual(len(walked), 6)
        pruned = []
        for top, dirs, _ in root.walk():
            pruned.append(str(top))
            dirs[:] = [name for name in dirs if name != "usr"]
        self.assertEqual(sorted(pruned), ["/", "/Docs", "/etc"])
        bottom_up = [str(top) for top, _, _ in root.walk(top_down=False)]
        self.assertLess(bottom_up.index("/usr/lib"), bottom_up.index("/usr"))
        self.assertEqual(bottom_up[-1], "/")
        followed = {str(top) for top, _, _ in root.walk(follow_symlinks=True)}
        self.assertIn("/bin", followed)
        errors: list[OSError] = []
        self.assertEqual(list((root / "README.md").walk(on_error=errors.append)), [])
        self.assertIsInstance(errors[0], NotADirectoryError)
        # A walk's listing serves joins below each directory it yields.
        for top, _, files in root.walk():
            for name in files:
                self.assertTrue((top / name).exists(follow_symlinks=False), top / name)


class PurePathTests(PathTestCase):
    def test_lexical_operations_follow_pathlib(self) -> None:
        volume = self.tar.volumes[0]
        path = volume / "usr/lib/os-release.tar.gz"
        self.assertEqual((path.name, path.stem, path.suffix, path.suffixes),
                         ("os-release.tar.gz", "os-release.tar", ".gz", [".tar", ".gz"]))
        self.assertEqual(path.parts, ("usr", "lib", "os-release.tar.gz"))
        self.assertEqual(str(path.parent), "/usr/lib")
        self.assertEqual([str(parent) for parent in path.parents], ["/usr/lib", "/usr", "/"])
        self.assertEqual(str(path.with_name("x")), "/usr/lib/x")
        self.assertEqual(str(path.with_suffix(".zip")), "/usr/lib/os-release.tar.zip")
        self.assertEqual(str(path.with_stem("y")), "/usr/lib/y.gz")
        self.assertEqual(path.relative_to(volume / "usr"), PurePosixPath("lib/os-release.tar.gz"))
        self.assertTrue(path.is_relative_to(volume.root))
        self.assertFalse(path.is_relative_to(self.fat.root))
        self.assertEqual(str(volume / "a" / "/b" / "c"), "/b/c")
        self.assertEqual(volume / "usr" / "lib", lc.Path(volume, "usr/lib"))
        self.assertEqual(hash(volume / "usr"), hash(volume.root / "usr/"))
        self.assertNotEqual(volume / "usr", self.fat.root / "usr")
        self.assertLess(volume / "a", volume / "b")
        self.assertEqual(repr(volume / "usr"), "Path('tar:', '/usr')")
        self.assertEqual(volume.root.parent, volume.root)
        with self.assertRaises(TypeError):
            os.fspath(volume / "usr")
        with self.assertRaises(TypeError):
            volume.root / volume.root


if __name__ == "__main__":
    unittest.main()
