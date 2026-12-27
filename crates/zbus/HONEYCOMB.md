# Why this copy exists

This is [zbus](https://github.com/z-galaxy/zbus) 5.19.0 (MIT, see `LICENSE`), the
library Honeycomb uses on Linux for media keys and saved logins, with one fix added.

zbus stops reading when a message has a header field or a flag it doesn't know, so
another program could cut Honeycomb off from both
([RUSTSEC-2026-0724](https://rustsec.org/advisories/RUSTSEC-2026-0724)). zbus 6.9.0
fixes that, but `souvlaki` and `tauri-plugin-opener` still need zbus 5.

What's changed: `src/message/` (`field_code.rs`, `fields.rs`, `header.rs`, `mod.rs`)
and `src/connection/socket/mod.rs`. Tests, examples and benchmarks were left out, and
`tests/unknown_fields.rs` is new:

```bash
cd crates/zbus && cargo test --features p2p --test unknown_fields
```

Delete this folder, and the `[patch.crates-io]` lines in `src-tauri/Cargo.toml`, once
both crates use zbus 6.9.0 or newer.
