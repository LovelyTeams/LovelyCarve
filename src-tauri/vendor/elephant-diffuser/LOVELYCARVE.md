# LovelyCarve integration

Vendored `elephant-diffuser` 0.1.2 from
<https://github.com/SecurityRonin/elephant-diffuser>, commit
`de038b9fa8f641589667d279299c4fbff24fb003` (the crates.io package). Apache-2.0;
see LICENSE. Used by `../bitlocker` for methods 0x8000 / 0x8001.

Local changes (2026-11-30):

- `decrypt` of a sector that is a whole number of 16-byte groups and at least
  64 bytes long (every real BitLocker sector) converts it to words once, into a
  stack buffer up to 4096 bytes, runs Diffuser B then Diffuser A over the words
  and folds the sector-key XOR into the write-back. Only the five words at each
  end use wrapped indices; the rest index directly, four words per step with
  constant rotations. The upstream form spent two modular divisions per word
  index and two vectors per sector. The updates and their order are unchanged.
  Any other length keeps the upstream code path; `encrypt` is unchanged.
- The standalone manifest drops the upstream release profile, which a path
  dependency would ignore with a warning.

Measured 2026-11-30 (decrypt only, opt-level 3, P-cores, 64 MiB): 512-byte
sectors 181 → 846 MiB/s, 4096-byte sectors 183 → 939 MiB/s, output identical.

Tests: `cargo test` here; `word_path_matches_the_modular_form_for_every_length`
compares both paths byte for byte for every length up to 8256 bytes and round
trips through the upstream `encrypt`. The upstream captured vector and the
BitLocker crate's independent 0x8000 / 0x8001 vectors and pybde-checked
`bdetogo` sectors cover the word path through real use.
