# LovelyCarve integration

Vendored reader crate `bitlocker-core` 0.3.5 from
<https://github.com/SecurityRonin/bitlocker-forensic>, commit
`e6674dcda2413b1a02a915f2255af8fda787a154`. Apache-2.0; see LICENSE.
Workspace manifest fields are expanded for a standalone crate. The separate
forensic analyzer and hosted CI are not included.

Local changes (2026-10-13):

- Authenticated unwrap tries every protector of the requested kind; raw 256-bit
  VMKs authenticate the FVEK without requiring a recovery-password protector.
- All six AES methods, including AES-256-CBC + Elephant Diffuser; data-unit
  length follows the logical sector size, including XTS tweak calculation.
- Vista v1 metadata and plaintext boot restoration (NTFS signature/MFT mirror).
- Used-space-only EOW descriptor/map/dual-record bitmaps, bounded allocations,
  newer-sequence selection and metadata blanking.
- Complete/truncated entry bounds; metadata-copy fallback, including Vista
  offsets from the block header. Full reserved metadata regions (16/64 KiB)
  and the original relocated-header storage read back as zeros.
- Direct FVEK/TWEAK, clear-key and BEK reach application IPC/CLI/UI. BEK GUIDs
  must match protector GUIDs. Raw sector keys have no authentication tag.
- Metadata inspection exposes identity, FILETIME, UTF-16 description and
  protector identifiers/types without sending key payloads through IPC.
- The weak, bounded application source rejects audited synthetic ciphertext;
  no FFI, evidence-handle ownership cycle or whole-volume temporary extraction.

Local changes (2026-11-30):

- `DecryptedVolume` splits into the reader and a `Layout` (cipher, metadata,
  EOW map) that reads through `&self`. A read classifies each logical sector
  (zeroed metadata / EOW / relocated-header region, plaintext, encrypted) and
  fetches every run of sectors stored back to back with the same treatment in
  one call, straight into the caller's buffer, then decrypts the run in place;
  only a partial first or last sector goes through a one-sector scratch. The
  per-sector rules are the ones the old one-sector loop applied, including the
  Vista boot-sector restoration.
- `ReadAt` (implemented for `Cursor` and `File`) adds
  `DecryptedVolume::read_at_shared` through `&self`, which the application uses
  for concurrent reads. `read_at` keeps its `Read + Seek` contract.
- `SectorCipher::decrypt_sectors` decrypts consecutive sectors in place. XTS
  takes the whole run in one `decrypt_area` call of the vendored
  `../xts-mode`, which batches blocks through the AES backend. CBC borrows the
  FVEK's expanded key schedule instead of expanding it again for every sector;
  the raw FVEK copies are gone. The diffuser is the vendored
  `../elephant-diffuser`.

Measured 2026-11-30 against the previous crate on synthetic in-memory volumes
(256 MiB, P-cores, opt-level 3 for both, plaintext identical): XTS-AES-128
16 MiB reads 624 → 3283 MiB/s and 4 KiB reads 626 → 2932 MiB/s; AES-128-CBC
1692 → 2409 MiB/s; AES-128-CBC with the diffuser 164 → 607 MiB/s; XTS-AES-256
with 4096-byte sectors 580 → 3192 MiB/s; eight threads reading 64 KiB windows
of one volume (the old one behind a lock, as the application held it)
668 → 23340 MiB/s. The desktop release profile now builds this crate and the
diffuser at opt-level 3 too (they were size-first before).

Detailed pinned libbde comparison, limitations and reproduction:
[docs/formats/BITLOCKER.md](../../../docs/formats/BITLOCKER.md).

Tests: `just test-vendor bitlocker`, `just clippy-vendor bitlocker -- -D warnings`,
`just test bde_image --lib`, `just test bitlocker_source --lib`, `just test-cli`.
`tests/parity.rs` also reads every projection whole, sector by sector, in
unaligned windows and from eight threads, and compares the results.
`BDE_ORACLE_IMAGE` enables the independent oracle over the complete dfVFS image;
this corpus was exercised on 2026-10-13. Other external oracle tests skip when
absent; a passing harness status does not imply those datasets were exercised.
Independent Python vectors cover six methods × 512/4096 bytes, not Windows
issuance. Vista/EOW have structure regressions, not new real-image oracles.
Fixture provenance and SHA-256 lists: `tests/data/README.md`.
