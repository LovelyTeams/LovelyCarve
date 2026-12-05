# LovelyCarve integration

Vendored `xts-mode` 0.5.1 from <https://github.com/pheki/xts-mode>, commit
`0f8aca7a340af8a33ea3bc149303812370e84f6e` (the crates.io package). MIT; see
LICENSE.md. The BitLocker, LUKS, FileVault and APFS readers depend on it by
path, so the application builds one copy.

Local changes (2026-11-30):

- `encrypt_sector` / `decrypt_sector` (and with them `*_area`) whiten the whole
  blocks of a sector with their tweaks, hand them to the cipher 32 at a time
  through `encrypt_blocks_inout` / `decrypt_blocks_inout`, and whiten them
  again. The cipher's backend processes such a batch several blocks at a time
  (eight for AES-NI and ARMv8 AES); upstream made one call per block. The
  tweak sequence, ciphertext stealing and the public API are unchanged.
- The standalone manifest drops the optional OpenSSL comparison feature and
  the criterion benchmark; `hex-literal` is replaced by a test helper.

The upstream OpenSSL file fixtures are not in the published package. In their
place `tests/data/vectors.txt` holds 22 independent XTS-AES-128 / -256 vectors
from Python `cryptography` (OpenSSL), including lengths that need ciphertext
stealing, written by `tests/data/generate_vectors.py`. The tests also compare
the batched path with the upstream one-block-at-a-time loop for every unit
length from 16 to 1600 bytes and around batch edges, both directions.

Measured 2026-11-30 (`decrypt_area`, 256 MiB in memory, P-cores, opt-level 3):
512-byte units XTS-AES-128 875 → 3128 MiB/s, XTS-AES-256 772 → 2520 MiB/s;
4096-byte units 892 → 3199 and 783 → 2517 MiB/s; output identical.

Tests: `just test-vendor xts-mode`, `just clippy-vendor xts-mode`.
