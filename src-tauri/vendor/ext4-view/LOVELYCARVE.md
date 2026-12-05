# LovelyCarve integration

ext4-view 1.0.0 from crates.io, source 8facbf4c2986b7e2dbdef92514d696f1559a2b90 (MIT OR Apache-2.0).

Preserved local inode-index APIs (block_size, with_raw_inode, inode_location, inode_size, open_inode_by_index, read_dir_inode, DirEntry::inode_index) and 128-byte inode metadata-checksum handling. `inode_location` and `inode_size` let the host find an inode's record inside the journal's copies of inode-table blocks. The block cache starts its empty entries at an index no block has, so a read of block 0 (whose second kilobyte is the superblock on volumes with blocks above 1 KiB) is not answered with an empty entry's zeroes. Unit-test fixture decompression uses Rust zstd rather than a system command; paths are relative to CARGO_MANIFEST_DIR. See test_data/README.md for fixture hashes.

The journal module is our own. Upstream replays only journals with 64-bit block
numbers and checksum v3, stops at the end of the log instead of continuing at its
start, applies a revocation to its own transaction only and does not open filesystems
whose log has an escaped block:

- `journal/layout.rs` reads every jbd2 format. `JournalLayout` and
  `JournalControlBlock` are public, because the host goes through the log as well, for
  the earlier versions in it.
- `journal/replay.rs` finds the newest committed version of each block by the kernel's
  recovery rules. The superblock and the group descriptors are read again through it.
  A journal that is damaged or cut off leaves the filesystem as its blocks are;
  `Layout::journal_problem` tells why.
- `Layout::replayed_blocks` and `Ext4::read_block` give the host the same view.
- `VolumeInfo` counts what is free in the block groups while the filesystem was not
  unmounted: the superblock is out of date then.

Read paths rewritten for walks over large volumes, with the same results:

- `Layout` holds what `Ext4::load` reads (superblock, group descriptors, replayed
  journal blocks) without a reader, so it can be shared between threads and
  `Ext4::with_layout` opens the filesystem again without reading anything.
- The block cache is set-associative, allocates its slots on first use and reads
  ahead in doubling steps while misses come in order. `Ext4Read::min_read_len` lets a
  source ask for larger reads. A failed read of several blocks is repeated for the
  one block needed.
- Group descriptors that lie back to back are read together.
- CRC32C comes from the `crc32c` crate, which uses the CPU's instructions; `crc`
  remains for the CRC16 of old group descriptors.
- `dir_blocks_inode` hands out a directory block by block (`DirBlocks`,
  `RawDirEntry`), so that one read serves its entries and the search for removed
  ones. `ReadDir` is built on it. `with_raw_inode` lends the inode bytes from the
  cache instead of copying them.
- `inode_tables` and `inodes_per_group` tell which inodes a block of the journal
  holds.

Upstream audit and verification commands: [../UPSTREAM.md](../UPSTREAM.md).

The 2026-10-12 libfsext capability audit adds checked inode/external/EA-inode
attributes, complete inline file and directory reads, legacy directories without
FILETYPE, revision-0 inode geometry, meta_bg descriptor placement, signed extended
timestamps, volume/special-inode metadata APIs, unwritten extent handling, legacy
GDT CRC16 and 64 KiB directory record lengths. Missing indirect subtrees are holes.
The application layer also maps all indirect levels and rejects allocated reads
outside the evidence volume or short reads. No libfsext code or dependency is used.

See [the capability matrix](../../../docs/formats/EXT.md) for API/desktop distinctions and
remaining limitations. `just test-vendor ext4-view` runs the local regressions;
the generated fixture's provenance and hash are in test_data/README.md.
