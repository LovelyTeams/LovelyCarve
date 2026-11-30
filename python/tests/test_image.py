"""Images, volumes, raw bytes, read faults and closing."""

from __future__ import annotations

import importlib.metadata
import tempfile
import unittest
import zipfile
from pathlib import Path as HostPath

import lovelycarve as lc

import fixtures


class ImageTestCase(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = HostPath(temporary.name)

    def write(self, name: str, data: bytes) -> HostPath:
        path = self.directory / name
        path.write_bytes(data)
        return path


class ImageTests(ImageTestCase):
    def test_public_scope(self) -> None:
        self.assertEqual(lc.__version__, importlib.metadata.version("lovelycarve"))
        for name in lc.__all__:
            self.assertTrue(hasattr(lc, name), name)
        for name in ("carve", "search", "Case", "Task", "export", "parse", "Plugin", "unlock"):
            self.assertFalse(hasattr(lc, name), name)
        for error in (lc.UnsupportedFormatError, lc.CorruptDataError, lc.ReadFaultError,
                      lc.LockedVolumeError):
            self.assertTrue(issubclass(error, lc.Error))
        self.assertTrue(issubclass(lc.Error, OSError))

    def test_a_bare_volume_is_one_partition(self) -> None:
        volume_bytes = fixtures.fat12_volume()
        path = self.write("卷镜像.img", volume_bytes)
        with lc.open(path) as image:
            self.assertEqual(
                (image.format, image.size, image.sector_size, image.partition_table),
                ("raw", len(volume_bytes), 512, "volume"),
            )
            self.assertEqual(image.path, str(path))
            (volume,) = image.volumes
            self.assertEqual(
                (volume.id, volume.filesystem, volume.offset, volume.size, volume.encryption,
                 volume.locked),
                ("part:0", "fat12", 0, len(volume_bytes), None, False),
            )
            self.assertIs(image.volume("part:0"), volume)
            self.assertIs(image.volume(volume.name), volume)
            self.assertIs(image.root, volume.root)
            with self.assertRaises(KeyError):
                image.volume("part:9")
        self.assertEqual(path.read_bytes(), volume_bytes)

    def test_image_bytes_clip_at_the_end(self) -> None:
        volume_bytes = fixtures.fat12_volume()
        path = self.write("floppy.img", volume_bytes)
        with lc.open(path) as image:
            self.assertEqual(image.read(0, 512), volume_bytes[:512])
            self.assertEqual(image.read(image.size - 3, 30), volume_bytes[-3:])
            self.assertEqual(image.read(image.size + 1, 30), b"")
            self.assertEqual(image.read(0, 0), b"")
            with image.open() as stream:
                stream.seek(fixtures.cluster_offset(2))
                self.assertEqual(stream.read(len(fixtures.HELLO)), fixtures.HELLO)
                self.assertEqual(stream.seek(0, 2), len(volume_bytes))
            for read in (lambda: image.read(-1, 4), lambda: image.read(0, -1),
                         lambda: image.read(0, 64 * 1024 * 1024 + 1)):
                with self.assertRaises(ValueError):
                    read()

    def test_partitions_read_as_byte_ranges(self) -> None:
        volume_bytes = fixtures.fat12_volume()
        locked = fixtures.bitlocker_volume()
        disk = fixtures.mbr_disk((1, 2048, volume_bytes), (7, 6000, locked))
        with lc.open(self.write("disk.img", disk)) as image:
            self.assertEqual(image.partition_table, "mbr")
            fat, bitlocker = image.volumes
            self.assertEqual((fat.offset, fat.size), (2048 * 512, len(volume_bytes)))
            with fat.open() as stream:
                self.assertEqual(stream.read(), bytes(volume_bytes))
            self.assertEqual(fat.read(len(volume_bytes) - 4, 100), volume_bytes[-4:])
            self.assertEqual((fat.root / "hello.txt").read_bytes(), fixtures.HELLO)
            self.assertEqual(
                (bitlocker.id, bitlocker.filesystem, bitlocker.encryption, bitlocker.locked),
                ("unsupported:1", "bitlocker", "bitlocker", True),
            )
            self.assertIs(image.volume("part:1"), bitlocker)
            with bitlocker.open() as stream:
                self.assertEqual(stream.read(11)[3:], b"-FVE-FS-")
            for operation in (lambda: list(bitlocker.root.iterdir()),
                              lambda: (bitlocker / "x").exists()):
                with self.assertRaises(lc.LockedVolumeError):
                    operation()
            with self.assertRaises(ValueError):
                image.root

    def test_split_raw_and_first_segment_identity(self) -> None:
        volume_bytes = fixtures.fat12_volume()
        first = self.write("split.001", volume_bytes[: 1024 * 1024])
        second = self.write("split.002", volume_bytes[1024 * 1024 :])
        with lc.open(first) as image:
            self.assertEqual(image.size, len(volume_bytes))
            middle = 1024 * 1024
            self.assertEqual(image.read(middle - 8, 16), volume_bytes[middle - 8 : middle + 8])
            self.assertEqual((image.root / "hello.txt").read_bytes(), fixtures.HELLO)
        with self.assertRaises(OSError):
            lc.open(second)

    def test_missing_and_invalid_images(self) -> None:
        with self.assertRaises(FileNotFoundError):
            lc.open(self.directory / "missing.img")
        with self.assertRaises(ValueError):
            lc.open(self.write("floppy.img", fixtures.fat12_volume()), faults="ignore")


class ReadFaultTests(ImageTestCase):
    def holed(self) -> HostPath:
        return fixtures.holed_vmdk(
            self.directory, fixtures.far_nested_volume(), start=fixtures.FAR_SECTOR, sectors=8
        )

    def test_strict_reads_refuse_synthesized_bytes(self) -> None:
        hole = fixtures.FAR_SECTOR * 512
        with lc.open(self.holed()) as image:
            self.assertEqual(image.faults, "raise")
            self.assertEqual(image.bad_regions, ())
            self.assertEqual((image.root / "hello.txt").read_bytes(), fixtures.HELLO)
            with self.assertRaises(lc.ReadFaultError) as raised:
                (image.root / "SUBDIR/NESTED.BIN").read_bytes()
            self.assertEqual(raised.exception.bad_regions, (lc.BadRegion(hole, 512),))
            with self.assertRaises(lc.ReadFaultError):
                image.read(hole - 16, 32)
            # Bytes before the hole stay readable, though their block holds it.
            self.assertEqual(len(image.read(hole - 16, 16)), 16)

    def test_zero_fill_records_what_it_synthesized(self) -> None:
        hole = fixtures.FAR_SECTOR * 512
        with lc.open(self.holed(), faults="zero") as image:
            self.assertEqual((image.root / "SUBDIR/NESTED.BIN").read_bytes(), bytes(512))
            self.assertEqual(image.bad_regions, (lc.BadRegion(hole, 8 * 512),))
        self.assertEqual(image.bad_regions, (lc.BadRegion(hole, 8 * 512),))

    def test_strict_open_refuses_probes_into_missing_bytes(self) -> None:
        path = fixtures.truncated_vmdk(self.directory, fixtures.fat12_volume(), keep=36 * 512)
        with self.assertRaises(lc.ReadFaultError) as raised:
            lc.open(path)
        self.assertTrue(raised.exception.bad_regions)
        with lc.open(path, faults="zero") as image:
            self.assertTrue(image.bad_regions)
            self.assertEqual((image.root / "hello.txt").read_bytes(), fixtures.HELLO)


class CloseTests(ImageTestCase):
    def test_closing_keeps_metadata_and_stops_reads(self) -> None:
        image = lc.open(self.write("floppy.img", fixtures.fat12_volume()))
        hello = image.root / "hello.txt"
        stream = hello.open(buffering=0)
        self.assertEqual(stream.read(4), fixtures.HELLO[:4])
        image.close()
        image.close()
        self.assertTrue(image.closed)
        self.assertEqual((image.format, len(image.volumes)), ("raw", 1))
        for operation in (lambda: image.read(0, 1), stream.read, lambda: hello.read_bytes(),
                          lambda: list(image.root.iterdir()), image.open,
                          lambda: image.__enter__()):
            with self.assertRaises(ValueError):
                operation()
        stream.close()
        with self.assertRaises(ValueError):
            stream.read()

    def test_closing_releases_the_evidence_files(self) -> None:
        path = self.directory / "archive.zip"
        member = bytes(range(256)) * 65536
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("member.bin", member)
        image = lc.open(path)
        # A compressed member streams ahead of its reader on a thread.
        stream = (image.root / "member.bin").open(buffering=0)
        self.assertEqual(stream.read(10), member[:10])
        image.close()
        # The stream is still open, but the archive is not.
        path.unlink()
        self.assertFalse(path.exists())
        with self.assertRaises(ValueError):
            stream.read()


if __name__ == "__main__":
    unittest.main()
