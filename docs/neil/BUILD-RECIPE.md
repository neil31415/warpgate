# Build recipe for the v0.32.0 bastion binary

`/opt/cursor/artifacts/warpgate.gz` is gzip -9 of the release binary. It was built from a clean tree. A later documentation commit records this hash and does not change the binary. After `gunzip`, `warpgate version` is `v0.32.0-11-g272d6455`.

## Result

- Path: `/opt/cursor/artifacts/warpgate.gz` (gzip -9 of the binary; the artifact store rejects a single file around 120MB, and this binary is 163958744 bytes). `gunzip -c warpgate.gz > warpgate` restores it. The sha256 below is of the uncompressed file. The gzip itself is sha256 `8ee8a6da631e7254f8e9ebb3d37ff69b4b6b760243581591072b855ce5ad6bf1`, 51613638 bytes.
- Commit: `272d6455ede780d8f5ddd7d380967f7ff7829fa2` on branch `base-v0.32.0`
- `warpgate version`: `v0.32.0-11-g272d6455`
- sha256: `e2a5a035dd9fae21ae64c09c09441eecbfbe15e0b8fdea36c0d68615f5ba02ea`
- size: 163958744 bytes
- Linked SQLite: 3.54.1 (`SELECT sqlite_version()` in the library tests; `libsqlite3-sys` 0.40.0 bundles the same `SQLITE_VERSION`). `unixepoch` requires 3.38 or newer. It truncates to whole seconds.

`warpgate --version` is not a flag. It exits with "unexpected argument found". Use `warpgate version`.

## Toolchain

`rust-toolchain.toml` pins the channel. The compiler that produced this binary:

```
rustc 1.102.0-nightly (5b7b37aef 2026-11-08)
```

Channel: `nightly-2026-11-09`.

## Features

Default feature `sqlite`, plus the live set:

```
mysql,postgres,rdp-openssl-tls
```

`--features` adds to the defaults, so SQLite stays on. Do not pass `--no-default-features`.

## Commands

From the repository root, on commit `272d6455ede780d8f5ddd7d380967f7ff7829fa2`, with a clean work tree.

The UI is compiled into the binary from `warpgate-web/dist`, which is not in git. Regenerate the clients from the committed OpenAPI schemas, then build the UI, then the binary:

```sh
cd warpgate-web
npm run openapi:client:admin
npm run openapi:client:gateway
npx vite build
cd ..

export SOURCE_DATE_EPOCH=1797082550
cargo build --release --locked -p warpgate --features mysql,postgres,rdp-openssl-tls
```

`SOURCE_DATE_EPOCH=1797082550` is the commit timestamp of `272d6455ede780d8f5ddd7d380967f7ff7829fa2` (`git log -1 --format=%ct`).

Check the result:

```sh
./target/release/warpgate version
sha256sum target/release/warpgate
```

The UI step uses the npm lockfile and the OpenAPI generator already downloaded for this tree. A different generator or a dirty `dist` will not reproduce the hash. The Rust step is `--locked` against `Cargo.lock` at that commit.
