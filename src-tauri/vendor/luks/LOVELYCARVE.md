# LovelyCarve integration

Vendored core from https://github.com/SecurityRonin/luks-forensic at `284f06487d7a66f13ed27c61be5e26f0863c0e4f`. Apache-2.0; original license and tests retained.

Local changes: standalone manifest; reject out-of-range/truncated encrypted data instead of synthesizing ciphertext. Application integration adds bounded evidence access and metadata validation.

The libluksde comparison adds AES CBC/ECB, Blowfish CBC/ECB, Serpent CBC/ECB,
ARC4 ECB, null/plain/plain64/benbi/ESSIV IVs, SHA224/SHA384 PBKDF2 and AF,
verified LUKS1/2 master-key unlock, UTF16 password conversion and unlocked UUID.
LUKS2 area keys may have a different size/cipher from the payload master key.
Independent Python-produced fixtures run unconditionally; external cryptsetup
oracle tests remain environment-gated. Details, API mappings and deliberate
differences from libluksde are in `docs/formats/LUKS.md` at the repository root.

2026-11-30: the payload read path (`volume/payload.rs`) fetches the whole
sectors of a read in one call straight into the caller's buffer and decrypts
them there in one `decrypt_area`; only a partial first or last sector goes
through a one-sector scratch. `ReadAt` (implemented for `Cursor` and `File`)
adds `DecryptedPayload::read_at_shared` through `&self`, which the application
uses for concurrent reads; `read_at` keeps its `Read + Seek` contract. CBC
borrows the expanded key schedule instead of cloning it per sector, ECB hands
a sector's blocks to the backend together, and `xts-mode` is the vendored
`../xts-mode`, which batches blocks through the AES backend. Measured in memory
(aes-xts-plain64, P-cores, 256 MiB, opt-level 3 for both, plaintext identical):
16 MiB reads 611 → 2783 MiB/s, 4 KiB reads 628 → 2572 MiB/s; eight threads on
one payload (the old one behind a lock) 649 → 17809 MiB/s. The desktop release
profile now builds this crate at opt-level 3 (it was size-first before).

Header allocation is limited to 8 KiB–4 MiB and the available source length. The application additionally verifies the LUKS2 primary checksum and rejects unsupported segment/keyslot layouts before derivation. Fixed-size/multi-segment data and backup-header recovery are not supported.
