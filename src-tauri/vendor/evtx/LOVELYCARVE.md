# LovelyCarve integration

evtx 0.15.1 from the crates.io package (archive SHA-256
`1f43baa96df69a1b45b7738edb91168028915e0f33aca91f194c39357f432a52`), published from
omerbenamram/EVTX at `7653a95c81d23fb3f2bf111ccd7d8df377ddd693` (tag `v0.15.1`).
MIT OR Apache-2.0; both license texts are kept.

The host's native view reads Windows event logs with it (`core::preview::evtx`).

## Kept and left out

- Kept unchanged: the library source (`src/`), `README.md` (the library includes it in
  debug builds) and the upstream manifest as `Cargo.toml.orig`.
- Left out: the `evtx_dump` and benchmark binaries (`src/bin`), the benchmarks
  (`src/benches`), the integration tests, the documentation, the Windows DLLs the package
  ships for its WEVT template tests and the repository's `.evtx` samples.

## Local changes

Only `Cargo.toml` differs from upstream; it is a standalone manifest for the library:

- serde_json without `preserve_order`. Cargo unifies features, so the upstream request
  would switch every JSON object of the host to insertion order and change the CLI's JSON
  output. In evtx it only orders the keys of `EvtxRecord::into_json_value` /
  `EvtxParser::records_json_value` objects; the XML and JSON text renderers are unaffected.
- log without `release_max_level_debug`, a static maximum level for every crate that
  links `log`.
- No default features. The `evtx_dump` and `fast-alloc` features and their command-line
  and allocator dependencies are removed; `wevt_templates` keeps goblin (glob served the
  binary); `multithreading` and `bench` stay declared because the library's `cfg`s name
  them.
- utf16-simd 0.2.0 from crates.io; upstream builds the same version from its in-repository
  copy.

## Verification

The library's unit tests read upstream samples. Copy `security.evtx`, `system.evtx`,
`new-user-security.evtx`, `Application.evtx`, `Application_no_crc32.evtx`,
`post-Security.evtx` and `mta/LocaleMetaData/classic_1033.MTA` from the repository's
`samples/` at the commit above into `samples/` here, run `just test-vendor evtx --lib`, and
remove them again; they are not part of this repository.

The host tests use two upstream exports, `custom.evtx` and `classic.evtx`, with the System
fields Windows reports for each event; see `src-tauri/test_data/evtx/README.md`.

Upstream audit and verification commands: [../UPSTREAM.md](../UPSTREAM.md).
