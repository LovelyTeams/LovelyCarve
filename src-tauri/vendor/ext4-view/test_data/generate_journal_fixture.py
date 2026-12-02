"""Generate a synthetic ext4 volume whose journal remembers deleted files (no user data).

Like `audit_ext.bin` the layout is small and not mountable: allocation bitmaps
are not populated. Blocks are 4 KiB, so the superblock is the second kilobyte
of block 0 and every inode used here shares one inode-table block. The live
blocks hold what a Linux 5.14+ kernel leaves after deleting files: wiped
directory entries and freed inodes. The jbd2 journal (no 64-bit or checksum
features) holds the committed transactions that created, renamed and removed
them, written from log block 41 so that one transaction wraps around the end of
the log, and a last transaction that never committed.
"""
from pathlib import Path
import struct

BLOCK = 4096
BLOCKS = 112
INODE_SIZE = 256
INODES = 64
TABLE = 4  # first inode-table block
PER_TABLE_BLOCK = BLOCK // INODE_SIZE
ROOT_BLOCK, DOCS_BLOCK = 10, 11
JOURNAL_FIRST_BLOCK = 40
JOURNAL_BLOCKS = 72
LOG_START = 41
NOW = 1_700_000_000

FILE, DIRECTORY = 0o100644, 0o040755
ROOT, JOURNAL, DOCS, NOTES, SECRET, REUSED, RENAMED, KEPT, FOREIGN, FOREIGN_FILE = (
    2, 8, 12, 13, 14, 15, 16, 17, 18, 19)

image = bytearray(BLOCK * BLOCKS)
journal = bytearray(BLOCK * JOURNAL_BLOCKS)


def put(buffer, offset, fmt, *values):
    struct.pack_into('<' + fmt, buffer, offset, *values)


superblock = 1024
for offset, value in [(0, INODES), (4, BLOCKS), (20, 0), (24, 2), (32, 32768), (40, INODES),
                      (76, 1), (84, 11), (92, 0x4), (96, 0x42), (224, JOURNAL)]:
    put(image, superblock + offset, 'I', value)
put(image, superblock + 56, 'H', 0xef53)
put(image, superblock + 88, 'H', INODE_SIZE)
put(image, BLOCK + 8, 'I', TABLE)  # group 0 inode table


def inode(mode, size, links, generation, block=None, length=1, dtime=0, changed=0):
    raw = bytearray(INODE_SIZE)
    put(raw, 0, 'H', mode)
    put(raw, 4, 'I', size)
    put(raw, 8, 'III', NOW + changed, NOW + changed, NOW + changed)
    put(raw, 20, 'I', dtime)
    put(raw, 26, 'H', links)
    put(raw, 28, 'I', 8 * length if block is not None else 0)
    put(raw, 32, 'I', 0x80000)  # extents
    put(raw, 40, 'HHHHI', 0xf30a, 0 if block is None else 1, 4, 0, 0)
    if block is not None:
        put(raw, 52, 'IHHI', 0, length, 0, block)
    put(raw, 100, 'I', generation)
    put(raw, 128, 'H', 32)
    put(raw, 144, 'I', NOW + generation % 1000)  # creation time
    return bytes(raw)


def freed(mode, generation, when):
    raw = bytearray(inode(mode, 0, 0, generation, changed=when))
    put(raw, 20, 'I', NOW + when)
    return bytes(raw)


def directory(entries):
    block = bytearray(BLOCK)
    cursor = 0
    for index, (number, name, kind) in enumerate(entries):
        length = BLOCK - cursor if index == len(entries) - 1 else (8 + len(name) + 3) & ~3
        put(block, cursor, 'IHBB', number, length, len(name), kind)
        block[cursor + 8:cursor + 8 + len(name)] = name
        cursor += length
    return bytes(block)


inodes = {}


def table_block(number):
    return TABLE + (number - 1) // PER_TABLE_BLOCK


def table_copy(block):
    copy = bytearray(BLOCK)
    for slot in range(PER_TABLE_BLOCK):
        number = (block - TABLE) * PER_TABLE_BLOCK + slot + 1
        if number in inodes:
            copy[slot * INODE_SIZE:(slot + 1) * INODE_SIZE] = inodes[number]
    return bytes(copy)


position = LOG_START


def log(block):
    global position
    journal[position * BLOCK:(position + 1) * BLOCK] = block
    position = 1 if position + 1 == JOURNAL_BLOCKS else position + 1


def control(kind, sequence):
    block = bytearray(BLOCK)
    struct.pack_into('>III', block, 0, 0xc03b3998, kind, sequence)
    return block


def transaction(sequence, directories, inode_numbers, revoked=(), committed=True):
    if revoked:
        revoke = control(5, sequence)
        struct.pack_into('>I', revoke, 12, 16 + 4 * len(revoked))
        for index, block in enumerate(revoked):
            struct.pack_into('>I', revoke, 16 + 4 * index, block)
        log(revoke)
    tables = sorted({table_block(number) for number in inode_numbers})
    blocks = list(directories) + [(block, table_copy(block)) for block in tables]
    descriptor = control(1, sequence)
    for index, (block, _) in enumerate(blocks):
        flags = 0x2 | (0x8 if index == len(blocks) - 1 else 0)  # same UUID, last tag
        struct.pack_into('>IHH', descriptor, 12 + 8 * index, block, 0, flags)
    log(descriptor)
    for _, data in blocks:
        log(data)
    if committed:
        log(control(2, sequence))


for block, data in [(20, b'journal-recovered secret\n'), (21, b'old log line\n'),
                    (22, b'fresh file\n'), (23, b'notes\n'), (24, b'final draft\n'),
                    (25, b'kept\n'), (26, b'foreign\n')]:
    image[block * BLOCK:block * BLOCK + len(data)] = data

inodes[ROOT] = inode(DIRECTORY, BLOCK, 3, 0, ROOT_BLOCK)
inodes[JOURNAL] = inode(0o100600, JOURNAL_BLOCKS * BLOCK, 1, 0, JOURNAL_FIRST_BLOCK, JOURNAL_BLOCKS)
inodes[KEPT] = inode(FILE, 5, 1, 0x1717, 25)
root = [(ROOT, b'.', 2), (ROOT, b'..', 2), (KEPT, b'kept.txt', 1)]

# 100: mkdir /foreign; foreign/foreign.txt
inodes[FOREIGN] = inode(DIRECTORY, BLOCK, 2, 0x1818, DOCS_BLOCK)
inodes[FOREIGN_FILE] = inode(FILE, 8, 1, 0x1919, 26)
inodes[ROOT] = inode(DIRECTORY, BLOCK, 4, 0, ROOT_BLOCK, changed=100)
foreign = [(FOREIGN, b'.', 2), (ROOT, b'..', 2), (FOREIGN_FILE, b'foreign.txt', 1)]
transaction(100, [(ROOT_BLOCK, directory(root + [(FOREIGN, b'foreign', 2)])),
                  (DOCS_BLOCK, directory(foreign))], [ROOT, FOREIGN])
# 101: rm -r /foreign; its directory block is freed and revoked
inodes[FOREIGN_FILE] = freed(FILE, 0x1919, 101)
inodes[FOREIGN] = freed(DIRECTORY, 0x1818, 101)
inodes[ROOT] = inode(DIRECTORY, BLOCK, 3, 0, ROOT_BLOCK, changed=101)
transaction(101, [(ROOT_BLOCK, directory(root))], [ROOT, FOREIGN], revoked=[DOCS_BLOCK])
# 102: mkdir /docs, which gets the same block; docs/draft.txt
inodes[DOCS] = inode(DIRECTORY, BLOCK, 2, 0x1212, DOCS_BLOCK)
inodes[NOTES] = inode(FILE, 6, 1, 0x1313, 23)
inodes[ROOT] = inode(DIRECTORY, BLOCK, 4, 0, ROOT_BLOCK, changed=102)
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
inodes[ROOT] = inode(DIRECTORY, BLOCK, 4, 0, ROOT_BLOCK, changed=109)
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

struct.pack_into('>III', journal, 0, 0xc03b3998, 4, 0)
struct.pack_into('>IIIII', journal, 12, BLOCK, JOURNAL_BLOCKS, 1, 112, 0)
struct.pack_into('>I', journal, 0x28, 0x1)  # revoke records
image[JOURNAL_FIRST_BLOCK * BLOCK:(JOURNAL_FIRST_BLOCK + JOURNAL_BLOCKS) * BLOCK] = journal

image[ROOT_BLOCK * BLOCK:(ROOT_BLOCK + 1) * BLOCK] = directory(root)
image[DOCS_BLOCK * BLOCK:(DOCS_BLOCK + 1) * BLOCK] = directory(docs)
for block in range(TABLE, TABLE + INODES // PER_TABLE_BLOCK):
    image[block * BLOCK:(block + 1) * BLOCK] = table_copy(block)

Path(__file__).with_name('journal_ext.bin').write_bytes(image)
