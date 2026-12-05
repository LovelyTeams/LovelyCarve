"""Generate two synthetic ext volumes with a journal (no user data).

Like `audit_ext.bin` they are small and not mountable: allocation bitmaps are not
populated.

`journal_ext.bin` was unmounted, and its journal remembers deleted files and
directories. Blocks
are 4 KiB, so the superblock is the second kilobyte of block 0 and every inode
used here shares one inode-table block. The live blocks hold what a Linux 5.14+
kernel leaves after deleting files: wiped directory entries and freed inodes. The
jbd2 journal (no 64-bit or checksum features) holds the committed transactions
that created, renamed and removed them, written from log block 41 so that one
transaction wraps around the end of the log, and a last transaction that never
committed.

`unclean_ext.bin` lost power. Its blocks are 1 KiB, and its journal has 64-bit
block numbers and checksums. The blocks in their place are those of transaction
500. Everything since is in the log only, which starts again at its beginning in
the middle of a transaction: files that were written, created and removed, a tree
of directories removed right before the power failed, blocks that were freed and
used again, and a block group that was added.
"""
from pathlib import Path
import struct

INODE_SIZE = 256
NOW = 1_700_000_000
FILE, DIRECTORY, SYMLINK = 0o100644, 0o040755, 0o120777
ROOT, JOURNAL = 2, 8

REVOCATIONS, WIDE_BLOCK_NUMBERS, CHECKSUMS = 0x1, 0x2, 0x10
MAGIC = struct.pack('>I', 0xc03b3998)


def put(buffer, offset, fmt, *values):
    struct.pack_into('<' + fmt, buffer, offset, *values)


CRC32C = []
for value in range(256):
    for _ in range(8):
        value = value >> 1 ^ (0x82f63b78 if value & 1 else 0)
    CRC32C.append(value)


def crc32c(seed, data):
    for byte in data:
        seed = seed >> 8 ^ CRC32C[(seed ^ byte) & 0xff]
    return seed


def extents(entries, capacity=4, depth=0):
    """A node of an extent tree: (logical block, length, block) or (logical block, child)."""
    node = struct.pack('<HHHHI', 0xf30a, len(entries), capacity, depth, 0)
    for entry in entries:
        if depth:
            node += struct.pack('<IIHH', *entry, 0, 0)
        else:
            logical, length, block = entry
            node += struct.pack('<IHHI', logical, length, 0, block)
    return node


def inode(mode, size, links, generation, block=None, length=1, dtime=0, changed=0, sectors=8,
          mapping=None, is_extents=True):
    raw = bytearray(INODE_SIZE)
    put(raw, 0, 'H', mode)
    put(raw, 4, 'I', size)
    put(raw, 8, 'III', NOW + changed, NOW + changed, NOW + changed)
    put(raw, 20, 'I', dtime)
    put(raw, 26, 'H', links)
    has_blocks = block is not None or mapping is not None
    put(raw, 28, 'I', sectors * length if has_blocks else 0)
    put(raw, 32, 'I', 0x80000 if is_extents else 0)
    if mapping is None:
        mapping = extents([] if block is None else [(0, length, block)])
    raw[40:40 + len(mapping)] = mapping
    put(raw, 100, 'I', generation)
    put(raw, 128, 'H', 32)
    put(raw, 144, 'I', NOW + generation % 1000)  # creation time
    return bytes(raw)


def freed(mode, generation, when):
    raw = bytearray(inode(mode, 0, 0, generation, changed=when))
    put(raw, 20, 'I', NOW + when)
    return bytes(raw)


class Volume:
    """A volume whose changes go through a journal."""

    def __init__(self, block_size, blocks, table, journal_block, journal_blocks, log_start, features):
        self.block_size = block_size
        self.image = bytearray(block_size * blocks)
        self.table = table  # first inode-table block
        self.inodes = {}
        self.journal_block = journal_block
        self.journal = bytearray(block_size * journal_blocks)
        self.journal_blocks = journal_blocks
        self.position = log_start
        self.features = features
        self.uuid = bytes(range(16)) if features & CHECKSUMS else bytes(16)
        self.seed = crc32c(0xffffffff, self.uuid)

    def write(self, block, data):
        """Write to the place of a block."""
        start = block * self.block_size
        self.image[start:start + len(data)] = data

    def directory(self, entries):
        block = bytearray(self.block_size)
        cursor = 0
        for index, (number, name, kind) in enumerate(entries):
            last = index == len(entries) - 1
            length = self.block_size - cursor if last else (8 + len(name) + 3) & ~3
            put(block, cursor, 'IHBB', number, length, len(name), kind)
            block[cursor + 8:cursor + 8 + len(name)] = name
            cursor += length
        return bytes(block)

    def table_block(self, number):
        return self.table + (number - 1) // (self.block_size // INODE_SIZE)

    def table_copy(self, block):
        copy = bytearray(self.block_size)
        slots = self.block_size // INODE_SIZE
        for slot in range(slots):
            number = (block - self.table) * slots + slot + 1
            if number in self.inodes:
                copy[slot * INODE_SIZE:(slot + 1) * INODE_SIZE] = self.inodes[number]
        return bytes(copy)

    def log(self, block):
        start = self.position * self.block_size
        self.journal[start:start + self.block_size] = block
        self.position = 1 if self.position + 1 == self.journal_blocks else self.position + 1

    def control(self, kind, sequence):
        block = bytearray(self.block_size)
        block[:12] = MAGIC + struct.pack('>II', kind, sequence)
        return block

    def add_checksum(self, block, offset):
        if self.features & CHECKSUMS:
            struct.pack_into('>I', block, offset, crc32c(self.seed, block))

    def transaction(self, sequence, changes, inode_numbers, revoked=(), committed=True):
        """Log `changes`, pairs of a block and its data, and the records of some inodes."""
        if revoked:
            revoke = self.control(5, sequence)
            record = '>Q' if self.features & WIDE_BLOCK_NUMBERS else '>I'
            size = struct.calcsize(record)
            struct.pack_into('>I', revoke, 12, 16 + size * len(revoked))
            for index, block in enumerate(revoked):
                struct.pack_into(record, revoke, 16 + size * index, block)
            self.add_checksum(revoke, self.block_size - 4)
            self.log(revoke)
        tables = sorted({self.table_block(number) for number in inode_numbers})
        blocks = list(changes) + [(block, self.table_copy(block)) for block in tables]
        descriptor = self.control(1, sequence)
        logged = []
        offset = 12
        for index, (block, data) in enumerate(blocks):
            flags = 0x2 | (0x8 if index == len(blocks) - 1 else 0)  # same UUID, last tag
            if data.startswith(MAGIC):
                flags |= 0x1
                data = bytes(4) + data[4:]
            logged.append(data)
            if self.features & CHECKSUMS:
                if index == 0:
                    flags &= ~0x2
                checksum = crc32c(crc32c(self.seed, struct.pack('>I', sequence)), data)
                struct.pack_into('>IIII', descriptor, offset, block, flags, 0, checksum)
                offset += 16
                if index == 0:
                    descriptor[offset:offset + 16] = self.uuid
                    offset += 16
            else:
                struct.pack_into('>IHH', descriptor, offset, block, 0, flags)
                offset += 8
        self.add_checksum(descriptor, self.block_size - 4)
        self.log(descriptor)
        for data in logged:
            self.log(data)
        if committed:
            commit = self.control(2, sequence)
            self.add_checksum(commit, 16)
            self.log(commit)

    def finish(self, name, sequence, start):
        """Write the image of a volume whose log starts at block `start`, zero for an unmounted one."""
        superblock = self.control(4, 0)
        struct.pack_into('>IIIII', superblock, 12, self.block_size, self.journal_blocks, 1, sequence, start)
        struct.pack_into('>I', superblock, 0x28, self.features)
        if self.features & CHECKSUMS:
            superblock[0x30:0x40] = self.uuid
            superblock[0x50] = 4
            struct.pack_into('>I', superblock, 0xfc, crc32c(0xffffffff, superblock[:1024]))
        self.journal[:self.block_size] = superblock
        self.write(self.journal_block, self.journal)
        Path(__file__).with_name(name).write_bytes(self.image)


def unmounted():
    DOCS, NOTES, SECRET, REUSED, RENAMED, KEPT, FOREIGN, FOREIGN_FILE = range(12, 20)
    INNER, DEEP = 21, 22
    ROOT_BLOCK, DOCS_BLOCK, INNER_BLOCK = 10, 11, 12
    INODES, BLOCKS = 64, 112
    volume = Volume(4096, BLOCKS, table=4, journal_block=40, journal_blocks=72, log_start=41, features=0)
    inodes, transaction, directory = volume.inodes, volume.transaction, volume.directory

    superblock = 1024
    for offset, value in [(0, INODES), (4, BLOCKS), (20, 0), (24, 2), (32, 32768), (40, INODES),
                          (76, 1), (84, 11), (92, 0x4), (96, 0x42), (224, JOURNAL)]:
        put(volume.image, superblock + offset, 'I', value)
    put(volume.image, superblock + 56, 'H', 0xef53)
    put(volume.image, superblock + 88, 'H', INODE_SIZE)
    put(volume.image, 4096 + 8, 'I', volume.table)  # group 0 inode table

    for block, data in [(20, b'journal-recovered secret\n'), (21, b'old log line\n'),
                        (22, b'fresh file\n'), (23, b'notes\n'), (24, b'final draft\n'),
                        (25, b'kept\n'), (26, b'foreign\n'), (27, b'deep in a removed tree\n')]:
        volume.write(block, data)

    inodes[ROOT] = inode(DIRECTORY, 4096, 3, 0, ROOT_BLOCK)
    inodes[JOURNAL] = inode(0o100600, 72 * 4096, 1, 0, 40, 72)
    inodes[KEPT] = inode(FILE, 5, 1, 0x1717, 25)
    root = [(ROOT, b'.', 2), (ROOT, b'..', 2), (KEPT, b'kept.txt', 1)]

    # 100: mkdir /foreign /foreign/inner; foreign/foreign.txt, foreign/inner/deep.txt
    inodes[FOREIGN] = inode(DIRECTORY, 4096, 3, 0x1818, DOCS_BLOCK)
    inodes[FOREIGN_FILE] = inode(FILE, 8, 1, 0x1919, 26)
    inodes[INNER] = inode(DIRECTORY, 4096, 2, 0x2121, INNER_BLOCK)
    inodes[DEEP] = inode(FILE, 23, 1, 0x2222, 27)
    inodes[ROOT] = inode(DIRECTORY, 4096, 4, 0, ROOT_BLOCK, changed=100)
    foreign = [(FOREIGN, b'.', 2), (ROOT, b'..', 2), (FOREIGN_FILE, b'foreign.txt', 1),
               (INNER, b'inner', 2)]
    transaction(100, [(ROOT_BLOCK, directory(root + [(FOREIGN, b'foreign', 2)])),
                      (DOCS_BLOCK, directory(foreign)),
                      (INNER_BLOCK, directory([(INNER, b'.', 2), (FOREIGN, b'..', 2),
                                               (DEEP, b'deep.txt', 1)]))], [ROOT, FOREIGN])
    # 101: rm -r /foreign; its directory blocks are freed and revoked
    for number, mode, generation in [(FOREIGN_FILE, FILE, 0x1919), (FOREIGN, DIRECTORY, 0x1818),
                                     (INNER, DIRECTORY, 0x2121), (DEEP, FILE, 0x2222)]:
        inodes[number] = freed(mode, generation, 101)
    inodes[ROOT] = inode(DIRECTORY, 4096, 3, 0, ROOT_BLOCK, changed=101)
    transaction(101, [(ROOT_BLOCK, directory(root))], [ROOT, FOREIGN],
                revoked=[DOCS_BLOCK, INNER_BLOCK])
    # 102: mkdir /docs, which gets the same block; docs/draft.txt
    inodes[DOCS] = inode(DIRECTORY, 4096, 2, 0x1212, DOCS_BLOCK)
    inodes[NOTES] = inode(FILE, 6, 1, 0x1313, 23)
    inodes[ROOT] = inode(DIRECTORY, 4096, 4, 0, ROOT_BLOCK, changed=102)
    root.append((DOCS, b'docs', 2))
    docs = [(DOCS, b'.', 2), (ROOT, b'..', 2), (NOTES, b'draft.txt', 1)]
    transaction(102, [(ROOT_BLOCK, directory(root)), (DOCS_BLOCK, directory(docs))],
                [ROOT, DOCS, NOTES])
    # 103: docs/old.log
    inodes[REUSED] = inode(FILE, 13, 1, 0x1501, 21)
    transaction(103, [(DOCS_BLOCK, directory(docs + [(REUSED, b'old.log', 1)]))], [DOCS, REUSED])
    # 104: rm docs/old.log
    inodes[REUSED] = freed(FILE, 0x1501, 104)
    transaction(104, [(DOCS_BLOCK, directory(docs))], [DOCS, REUSED])
    # 105: docs/secret.key
    inodes[SECRET] = inode(FILE, 25, 1, 0x1414, 20)
    docs.append((SECRET, b'secret.key', 1))
    transaction(105, [(DOCS_BLOCK, directory(docs))], [DOCS, SECRET])
    # 106: mv draft.txt notes.txt (this transaction wraps around the end of the log)
    inodes[NOTES] = inode(FILE, 6, 1, 0x1313, 23, changed=106)
    docs[2] = (NOTES, b'notes.txt', 1)
    transaction(106, [(DOCS_BLOCK, directory(docs))], [DOCS, NOTES])
    # 107: docs/tmp.txt, empty
    inodes[RENAMED] = inode(FILE, 0, 1, 0x1616)
    transaction(107, [(DOCS_BLOCK, directory(docs + [(RENAMED, b'tmp.txt', 1)]))], [DOCS, RENAMED])
    # 108: mv tmp.txt final.txt, then write it
    inodes[RENAMED] = inode(FILE, 12, 1, 0x1616, 24, changed=108)
    transaction(108, [(DOCS_BLOCK, directory(docs + [(RENAMED, b'final.txt', 1)]))],
                [DOCS, RENAMED])
    # 109: /fresh.txt takes inode 15 again
    inodes[REUSED] = inode(FILE, 11, 1, 0x1502, 22)
    inodes[ROOT] = inode(DIRECTORY, 4096, 4, 0, ROOT_BLOCK, changed=109)
    root.append((REUSED, b'fresh.txt', 1))
    transaction(109, [(ROOT_BLOCK, directory(root))], [ROOT, REUSED])
    # 110: rm secret.key final.txt; secret.key is still open, final.txt goes at once
    inodes[SECRET] = inode(FILE, 25, 0, 0x1414, 20, changed=110)
    inodes[RENAMED] = freed(FILE, 0x1616, 110)
    docs.pop()
    transaction(110, [(DOCS_BLOCK, directory(docs))], [DOCS, SECRET, RENAMED])
    # 111: the last reference to secret.key goes
    inodes[SECRET] = freed(FILE, 0x1414, 111)
    transaction(111, [], [SECRET])
    # 112: never committed
    transaction(112, [(DOCS_BLOCK, directory(docs + [(20, b'ghost.txt', 1)]))], [], committed=False)

    volume.features = REVOCATIONS
    volume.write(ROOT_BLOCK, directory(root))
    volume.write(DOCS_BLOCK, directory(docs))
    for block in range(volume.table, volume.table + INODES * INODE_SIZE // 4096):
        volume.write(block, volume.table_copy(block))
    volume.finish('journal_ext.bin', 112, 0)


def unclean():
    NOTES, FRAGMENTS, POINTERS, REUSED, AGAIN, GONE, ONCE = range(12, 19)
    JOURNALED, LINK, QUIET, OLD, INNER, DEEPER, REMOVED, GHOST, DEEPEST = range(19, 28)
    EARLY = 29  # not in the table block of REMOVED, which the log has only without it
    NEW = 33  # the first inode of the second group
    INODES, TABLE = 32, 5
    ROOT_BLOCK, QUIET_BLOCK, LEAF, INDIRECT, OLD_BLOCK, DEEPER_BLOCK = range(13, 19)
    volume = Volume(1024, 145, table=TABLE, journal_block=64, journal_blocks=64, log_start=1,
                    features=REVOCATIONS | WIDE_BLOCK_NUMBERS | CHECKSUMS)
    inodes, transaction, directory = volume.inodes, volume.transaction, volume.directory

    def entry(*arguments, **options):
        return inode(*arguments, sectors=2, **options)

    def superblock(groups, blocks, label):
        block = bytearray(1024)
        # The free blocks and inodes (12, 16) date from when the volume was mounted.
        for offset, value in [(0, INODES * groups), (4, blocks), (12, 99), (16, 9), (20, 1), (24, 0), (32, 128),
                              (40, INODES), (76, 1), (84, 11), (92, 0x4), (96, 0x46), (224, JOURNAL)]:
            put(block, offset, 'I', value)
        put(block, 56, 'H', 0xef53)
        put(block, 88, 'H', INODE_SIZE)
        block[120:120 + len(label)] = label
        return bytes(block)

    def descriptors(*groups):
        """Inode table, free blocks and free inodes of each group."""
        block = bytearray(1024)
        for group, fields in enumerate(groups):
            put(block, group * 32 + 8, 'IHH', *fields)
        return bytes(block)

    # What the log no longer holds.
    root = [(ROOT, b'.', 2), (ROOT, b'..', 2), (NOTES, b'notes.txt', 1),
            (FRAGMENTS, b'fragments.bin', 1), (POINTERS, b'pointers.bin', 1), (QUIET, b'quiet', 2)]
    quiet = [(QUIET, b'.', 2), (ROOT, b'..', 2), (REMOVED, b'removed.txt', 1), (OLD, b'old', 2)]
    inodes[ROOT] = entry(DIRECTORY, 1024, 3, 0, ROOT_BLOCK)
    inodes[JOURNAL] = entry(0o100600, 64 * 1024, 1, 0, 64, 64)
    inodes[QUIET] = entry(DIRECTORY, 1024, 3, 0x2121, QUIET_BLOCK)
    inodes[REMOVED] = entry(FILE, 37, 1, 0x2525, 20)
    volume.write(20, b'removed right before the power failed')
    # A tree that goes with it.
    old = [(OLD, b'.', 2), (QUIET, b'..', 2), (INNER, b'inner.txt', 1), (EARLY, b'early.txt', 1),
           (DEEPER, b'deeper', 2)]
    deeper = [(DEEPER, b'.', 2), (OLD, b'..', 2), (DEEPEST, b'deepest.txt', 1)]
    inodes[OLD] = entry(DIRECTORY, 1024, 3, 0x2222, OLD_BLOCK)
    inodes[INNER] = entry(FILE, 9, 1, 0x2323, 26)
    inodes[EARLY] = entry(FILE, 15, 1, 0x2828, 27)
    inodes[DEEPER] = entry(DIRECTORY, 1024, 2, 0x2424, DEEPER_BLOCK)
    inodes[DEEPEST] = entry(FILE, 11, 1, 0x2727, 28)
    for block, data in [(26, b'inner.txt'), (27, b'removed earlier'), (28, b'deepest.txt')]:
        volume.write(block, data)
    # Five pieces need a node outside of the inode. The file is written again later.
    inodes[FRAGMENTS] = entry(FILE, 5 * 1024, 1, 0x1313, length=6, mapping=extents([(0, LEAF)], 4, 1))
    for logical in range(5):
        volume.write(40 + 2 * logical, b'old fragment %d' % logical)
        volume.write(41 + 2 * logical, b'new fragment %d' % logical)
    # Only the blocks behind the twelve direct pointers exist.
    inodes[POINTERS] = entry(FILE, 14 * 1024, 1, 0x1414, length=3, is_extents=False,
                             mapping=struct.pack('<15I', *[0] * 12, INDIRECT, 0, 0))
    for block, data in [(21, b'old thirteenth'), (22, b'old fourteenth'),
                        (23, b'new thirteenth'), (24, b'new fourteenth')]:
        volume.write(block, data)
    volume.write(INDIRECT, struct.pack('<II', 21, 22))
    volume.write(LEAF, extents([(logical, 1, 40 + 2 * logical) for logical in range(5)], 84))

    # 487 to 500: echo >> notes.txt. All that has reached its place.
    for sequence in range(487, 501):
        inodes[NOTES] = entry(FILE, sequence - 486, 1, 0x1212, 25, changed=sequence - 1000)
        transaction(sequence, [], [NOTES])
    volume.write(25, b'0123456789abcdefghijklmnopqrstuvwxyz')
    volume.write(1, superblock(1, 129, b'before'))
    volume.write(2, descriptors((TABLE, 50, 20)))
    volume.write(ROOT_BLOCK, directory(root))
    volume.write(QUIET_BLOCK, directory(quiet))
    volume.write(OLD_BLOCK, directory(old))
    volume.write(DEEPER_BLOCK, directory(deeper))
    for block in range(TABLE, TABLE + INODES * INODE_SIZE // 1024):
        volume.write(block, volume.table_copy(block))
    start = volume.position

    # 501: mkdir /gone /once
    inodes[GONE] = entry(DIRECTORY, 1024, 2, 0x1717, 30)
    inodes[ONCE] = entry(DIRECTORY, 1024, 2, 0x1818, 31)
    inodes[ROOT] = entry(DIRECTORY, 1024, 5, 0, ROOT_BLOCK, changed=501)
    transaction(501, [(ROOT_BLOCK, directory(root + [(GONE, b'gone', 2), (ONCE, b'once', 2)])),
                      (30, directory([(GONE, b'.', 2), (ROOT, b'..', 2)])),
                      (31, directory([(ONCE, b'.', 2), (ROOT, b'..', 2)]))], [ROOT, GONE, ONCE])
    # 502: rmdir /gone /once
    inodes[GONE] = freed(DIRECTORY, 0x1717, 502)
    inodes[ONCE] = freed(DIRECTORY, 0x1818, 502)
    inodes[ROOT] = entry(DIRECTORY, 1024, 3, 0, ROOT_BLOCK, changed=502)
    transaction(502, [(ROOT_BLOCK, directory(root))], [ROOT, GONE, ONCE], revoked=[30, 31])
    # 503: a file gets the first of their blocks, whose data is not logged, and a
    # directory the second one
    volume.write(30, b'data in the block of a removed directory')
    inodes[REUSED] = entry(FILE, 40, 1, 0x1515, 30, changed=503)
    inodes[AGAIN] = entry(DIRECTORY, 1024, 2, 0x1616, 31, changed=503)
    inodes[ROOT] = entry(DIRECTORY, 1024, 4, 0, ROOT_BLOCK, changed=503)
    root += [(REUSED, b'reused.bin', 1), (AGAIN, b'again', 2)]
    transaction(503, [(ROOT_BLOCK, directory(root)),
                      (31, directory([(AGAIN, b'.', 2), (ROOT, b'..', 2)]))], [ROOT, REUSED, AGAIN])
    # 504: the two files in pieces are written again, to other blocks (this
    # transaction wraps around the end of the log)
    inodes[FRAGMENTS] = entry(FILE, 5 * 1024, 1, 0x1313, length=6, mapping=extents([(0, LEAF)], 4, 1),
                              changed=504)
    transaction(504, [(LEAF, extents([(logical, 1, 41 + 2 * logical) for logical in range(5)], 84)
                       .ljust(1024, b'\0')),
                      (INDIRECT, struct.pack('<II', 23, 24).ljust(1024, b'\0'))], [FRAGMENTS])
    # 505: a file whose data is logged and looks like a block of the journal, and
    # a symbolic link that does not fit in its inode; rm quiet/old/early.txt
    journaled = MAGIC + struct.pack('>II', 2, 506) + b' is how a commit block starts'
    inodes[JOURNALED] = entry(FILE, 1024 + 20, 1, 0x1919, 32, 2, changed=505)
    inodes[LINK] = entry(SYMLINK, 80, 1, 0x2020, 34, changed=505)
    inodes[ROOT] = entry(DIRECTORY, 1024, 4, 0, ROOT_BLOCK, changed=505)
    inodes[EARLY] = freed(FILE, 0x2828, 505)
    inodes[OLD] = entry(DIRECTORY, 1024, 3, 0x2222, OLD_BLOCK, changed=505)
    root += [(JOURNALED, b'journaled.bin', 1), (LINK, b'link', 7)]
    old.remove((EARLY, b'early.txt', 1))
    transaction(505, [(ROOT_BLOCK, directory(root)), (32, journaled.ljust(1024, b'.')),
                      (33, b'and ends in the next'.ljust(1024, b'\0')),
                      (34, b'/quiet/'.ljust(80, b'x').ljust(1024, b'\0')),
                      (OLD_BLOCK, directory(old))], [ROOT, JOURNALED, LINK, OLD, EARLY])
    # 506: rm -r quiet/removed.txt quiet/old; the blocks of the directories are
    # freed and revoked
    for number, mode, generation in [(REMOVED, FILE, 0x2525), (INNER, FILE, 0x2323),
                                     (DEEPEST, FILE, 0x2727), (DEEPER, DIRECTORY, 0x2424),
                                     (OLD, DIRECTORY, 0x2222)]:
        inodes[number] = freed(mode, generation, 506)
    inodes[QUIET] = entry(DIRECTORY, 1024, 2, 0x2121, QUIET_BLOCK, changed=506)
    transaction(506, [(QUIET_BLOCK, directory(quiet[:2])), (OLD_BLOCK, directory(old[:2])),
                      (DEEPER_BLOCK, directory(deeper[:2]))],
                [QUIET, REMOVED, OLD, INNER, DEEPER, DEEPEST], revoked=[OLD_BLOCK, DEEPER_BLOCK])
    # 507: the volume gets a second block group
    transaction(507, [(1, superblock(2, 145, b'after')),
                      (2, descriptors((TABLE, 40, 13), (130, 7, 31)))], [])
    # 508: /new.txt, all of it in there; notes.txt grows
    volume.write(140, b'in the added group')
    new = entry(FILE, 18, 1, 0x3333, 140, changed=508)
    inodes[NOTES] = entry(FILE, 36, 1, 0x1212, 25, changed=508)
    inodes[ROOT] = entry(DIRECTORY, 1024, 4, 0, ROOT_BLOCK, changed=508)
    root.append((NEW, b'new.txt', 1))
    transaction(508, [(ROOT_BLOCK, directory(root)), (130, new.ljust(1024, b'\0'))], [ROOT, NOTES])
    # 509: never committed
    inodes[GHOST] = entry(FILE, 0, 1, 0x2626)
    transaction(509, [(ROOT_BLOCK, directory(root + [(GHOST, b'ghost.txt', 1)]))], [GHOST], committed=False)

    volume.finish('unclean_ext.bin', 501, start)


unmounted()
unclean()
