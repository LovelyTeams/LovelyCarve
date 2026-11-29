# Windows event log fixtures

Two exports from the evtx project's `samples/mta/` at commit
`7653a95c81d23fb3f2bf111ccd7d8df377ddd693` (<https://github.com/omerbenamram/EVTX>,
MIT OR Apache-2.0), made by its `mta-samples.yml` workflow (run 40586836404) on
Windows Server 2025 build 26100:

- `custom.evtx`: 137 events of `MtaTest-Provider/Operational`, a test publisher with a
  custom level, tasks, opcodes, keywords and non-ASCII text.
- `classic.evtx`: 4 `Application` events from two classic event sources, with
  `EventID` qualifiers.

`<name>.windows.jsonl` is upstream's `windows/<name>_1033.jsonl`: one line per event in
file order with the `System` fields of Windows' own XML for it (provider, record ID,
event ID, qualifiers, level, task, opcode, keywords) and what `EvtFormatMessage`
returned. The host tests compare their index of each log against it.

| File | SHA-256 |
| --- | --- |
| custom.evtx | `0dc52f6ae03f04c7e1141e41d80f2b3275bcd1339ff0a2088e0ea80d1d185756` |
| custom.windows.jsonl | `a043bf2a2fdbde47ffc00d1b8540b073b80c64322d8381ac4948b70c4a5e2169` |
| classic.evtx | `de242394d0d334ddacf8cfaeeee21d328cfd15089c4fad85f26cd162f2ed01d3` |
| classic.windows.jsonl | `637900308fe5bbb5432b5b6908c13353c9ec7d1af891edbf14e58b293e6775b8` |
