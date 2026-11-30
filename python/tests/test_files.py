"""File streams: seeking, buffering, text, archive members and threads."""

from __future__ import annotations

import concurrent.futures
import io
import os
import struct
import tempfile
import unittest
import zipfile
from pathlib import Path as HostPath

import lovelycarve as lc

import fixtures


class FileTestCase(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = HostPath(temporary.name)

    def open(self, path: HostPath) -> lc.Image:
        image = lc.open(path)
        self.addCleanup(image.close)
        return image

    def floppy(self) -> lc.Image:
        path = self.directory / "floppy.img"
        path.write_bytes(fixtures.fat12_volume())
        return self.open(path)


class StreamTests(FileTestCase):
    def test_raw_streams_seek_and_read_exactly(self) -> None:
        hello = self.floppy().root / "hello.txt"
        content = fixtures.HELLO
        with hello.open(buffering=0) as stream:
            self.assertEqual((stream.mode, stream.size), ("rb", len(content)))
            self.assertTrue(stream.readable() and stream.seekable())
            self.assertFalse(stream.writable())
            self.assertEqual(stream.read(13), content[:13])
            self.assertEqual(stream.tell(), 13)
            self.assertEqual(stream.seek(-5, os.SEEK_CUR), 8)
            buffer = bytearray(7)
            self.assertEqual(stream.readinto(buffer), 7)
            self.assertEqual(buffer, content[8:15])
            stream.seek(-9, os.SEEK_END)
            self.assertEqual(stream.read(), content[-9:])
            stream.seek(len(content) + 99)
            self.assertEqual((stream.read(), stream.readinto(bytearray(4))), (b"", 0))
            with self.assertRaises(io.UnsupportedOperation):
                stream.write(b"no")
            with self.assertRaises(io.UnsupportedOperation):
                stream.fileno()
            with self.assertRaises(TypeError):
                stream.readinto(b"readonly")
            for operation in (lambda: stream.seek(-1), lambda: stream.seek(0, 19)):
                with self.assertRaises(ValueError):
                    operation()
        with self.assertRaises(ValueError):
            stream.read()

    def test_modes(self) -> None:
        hello = self.floppy().root / "hello.txt"
        with hello.open() as stream:
            self.assertIsInstance(stream, io.BufferedIOBase)
            self.assertEqual(stream.peek()[:5], fixtures.HELLO[:5])
            self.assertEqual(stream.readline(), fixtures.HELLO.splitlines(True)[0])
            self.assertEqual(len(list(stream)), len(fixtures.HELLO.splitlines()) - 1)
            stream.seek(0)
            self.assertEqual(stream.read(), fixtures.HELLO)
            stream.seek(3)
            self.assertEqual(stream.readline(5), fixtures.HELLO[3:8])
        with hello.open(buffering=0) as stream:
            self.assertEqual(stream.readline(), fixtures.HELLO.splitlines(True)[0])
        with hello.open("r") as text:
            self.assertEqual(text.readline(), fixtures.HELLO.decode().splitlines(True)[0])
        for mode in ("w", "rb+", "a", "x"):
            with self.assertRaises(ValueError):
                hello.open(mode)
        with self.assertRaises(ValueError):
            hello.open("r", buffering=0)
        with self.assertRaises(ValueError):
            hello.open("rb", encoding="utf-8")

    def test_text_follows_universal_newlines(self) -> None:
        path = self.directory / "archive.zip"
        fixtures.nested_zip(path)
        notes = self.open(path).root / "a/notes.txt"
        self.assertEqual(notes.read_text(), "one\ntwo\n")
        self.assertEqual(notes.read_text(newline=""), "one\r\ntwo\r\n")
        self.assertEqual(notes.read_bytes(), b"one\r\ntwo\r\n")

    def test_short_allocation_is_corrupt_data(self) -> None:
        # The entry claims two clusters; the FAT chain holds one.
        volume = fixtures.fat12_volume()
        struct.pack_into("<I", volume, 19 * 512 + 28, 1024)
        path = self.directory / "short.img"
        path.write_bytes(volume)
        with self.assertRaises(lc.CorruptDataError):
            (self.open(path).root / "hello.txt").read_bytes()


class ArchiveTests(FileTestCase):
    def test_compressed_members_stream_forward_and_restart_backward(self) -> None:
        path = self.directory / "deflated.zip"
        member = os.urandom(256 * 1024) * 24
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("dir/member.bin", member)
        image = self.open(path)
        with (image.root / "dir/member.bin").open(buffering=0) as stream:
            chunks = []
            while chunk := stream.read(100_003):
                chunks.append(chunk)
            self.assertEqual(b"".join(chunks), member)
            # Forward seeks skip within the stream; backward ones restart it.
            for offset in (5_000_000, 1_000, 6_000_000, 0, len(member) - 10):
                stream.seek(offset)
                self.assertEqual(stream.read(4096), member[offset : offset + 4096], offset)

    def test_members_beyond_one_native_read(self) -> None:
        # A STORED member larger than 64 MiB crosses the native read limit.
        path = self.directory / "large.zip"
        block = b"abcdef01" * (1024 * 1024)
        with zipfile.ZipFile(path, "w") as archive:
            with archive.open("large.bin", "w") as stream:
                for _ in range(9):
                    stream.write(block)
        large = self.open(path).root / "large.bin"
        self.assertEqual(large.stat().size, len(block) * 9)
        data = large.read_bytes()
        self.assertEqual((len(data), data), (len(block) * 9, block * 9))
        with large.open(buffering=0) as stream:
            buffer = bytearray(80 * 1024 * 1024)
            self.assertEqual(stream.readinto(buffer), 64 * 1024 * 1024)

    def test_tar_members(self) -> None:
        path = self.directory / "tree.tar"
        fixtures.tree_tar(path)
        bash = self.open(path).root / "usr/bin/bash"
        with io.BufferedReader(bash.open(buffering=0), buffer_size=4) as stream:
            self.assertEqual(stream.read(3), b"\x7fEL")
            stream.seek(5)
            self.assertEqual(stream.read(), b"invented")


class ThreadTests(FileTestCase):
    def test_threads_read_one_image_together(self) -> None:
        path = self.directory / "archive.zip"
        members = {f"file-{index}.bin": os.urandom(300_000 + index) for index in range(8)}
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
            for name, data in members.items():
                archive.writestr(name, data)
        root = self.open(path).root

        def read(name: str) -> bytes:
            with (root / name).open() as stream:
                return b"".join(iter(lambda: stream.read(65_536), b""))

        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as executor:
            for _ in range(3):
                results = dict(zip(members, executor.map(read, members)))
                self.assertEqual(results, members)

    def test_threads_share_a_floppy(self) -> None:
        root = self.floppy().root
        paths = [root / "hello.txt", root / "SUBDIR/NESTED.BIN"] * 12
        with concurrent.futures.ThreadPoolExecutor(max_workers=6) as executor:
            results = list(executor.map(lambda path: path.read_bytes(), paths))
        self.assertEqual(results, [fixtures.HELLO, fixtures.NESTED] * 12)


if __name__ == "__main__":
    unittest.main()
