# Build recipe for the v0.32.0 bastion binary

The release binary is built from commit `3edc1a78`, not from the branch head.

```sh
git checkout 3edc1a7865295399b9da869f32fdd0dff5ad39e1
```

`warpgate version` is compiled into the file. A later commit on `base-v0.32.0` changes that string, so the hash changes even when the Rust sources do not. Building `b2dc9d52` produced sha256 `e190e641`… and `warpgate version` `v0.32.0-17-gb2dc9d52`. That is not the binary to install.

The script stops when `HEAD` is not `3edc1a7865295399b9da869f32fdd0dff5ad39e1`. Set `WARPGATE_ALLOW_OTHER_COMMIT=1` to build some other commit on purpose. Two checkouts of `3edc1a78`, in different directories, must produce the same sha256. The script is `docs/neil/reproducible-build.sh`. The earlier file `e2a5a035dd9fae21ae64c09c09441eecbfbe15e0b8fdea36c0d68615f5ba02ea` (163958744 bytes) does not match an independent rebuild and is not the binary to install.

## Result

Two checkouts, `/tmp/wg-repro-a` and `/tmp/wg-repro-b`, each bind-mounted at `/build/warpgate` and built with this script. `cmp` reported the binaries identical.

- Commit: `3edc1a7865295399b9da869f32fdd0dff5ad39e1`
- `warpgate version`: `v0.32.0-14-g3edc1a78`
- sha256: `6fc5acc95177ef9a85627aa5def0314c1b0d46db8b7e58b2e40d787eafefeffd`
- size: 122535816 bytes
- gzip sha256: `a191e6667ed53b7cc17d85d4d17fc24acc6868a17726c1c7ed5b2cd0dfac75ae` (42423587 bytes)
- Parts, 9 MiB each, under `/opt/cursor/artifacts/`: `warpgate.gz.part-aa` through `warpgate.gz.part-ae`, plus `SHA256SUMS`
- Linked SQLite: 3.54.1 (`libsqlite3-sys` 0.40.0). `unixepoch` needs 3.38 or newer and truncates to whole seconds.

`warpgate --version` is not a flag. It exits with "unexpected argument found". Use `warpgate version`.

## Why the previous builds differed

`trim-paths = "object"` does not cover every absolute path. Rustc still embeds the checkout, the cargo registry, and the toolchain unless `--remap-path-prefix` is set. C libraries (`aws-lc`, SQLite, `ring`) embed the compiler's working directory unless `-ffile-prefix-map` is set. The OpenAPI client was compiled with `npm i typescript@5`, which does not pin the compiler, and the generator jar was not checked. Those are why one machine produced `e2a5a035…` (163958744 bytes) and another `71a7fd19…` (164411544 bytes) from the same commit and the same `warpgate version` string.

## Pinned tools

- `cc --version` first line: `Ubuntu clang version 18.1.3 (1ubuntu1)` (package clang-18 `1:18.1.3-1ubuntu1`). That is the compiler the release binary was built with.
- `gcc-14 --version` first line: `gcc-14 (Ubuntu 14.2.0-4ubuntu2~24.04.1) 14.2.0`
- `HOME=/home/ubuntu`, `CARGO_HOME=/usr/local/cargo`, `RUSTUP_HOME=/usr/local/rustup`. The script sets these. Do not pass the caller's home instead.
- Node `v22.24.0`, npm `10.9.9`, from `npm ci` against `warpgate-web/package-lock.json`
- Java: OpenJDK `21.0.13.0.3` (Ubuntu package `21.0.13.0.3+1-1-24.04.1-Ubuntu`). `java -version` must start with `openjdk version "21.0.13.0.3"`
- openapi-generator `7.7.0`, from `warpgate-web/openapitools.json`. Jar sha256 `3a757276c31d249a4f06a14651b1ff1f1a5cf46e110a70adcc4a6a2834f85561` at `warpgate-web/node_modules/@openapitools/openapi-generator-cli/versions/7.7.0.jar`
- TypeScript `5.9.3` from the lockfile. The client scripts call that `tsc`. They do not run `npm i typescript@5`
- rustc `1.102.0-nightly (5b7b37aef 2026-11-08)`, channel `nightly-2026-11-09` from `rust-toolchain.toml`

## Rust and C flags

`SOURCE_DATE_EPOCH=1797082550`

`CARGO_INCREMENTAL=0`

`CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1`

`TZ=UTC`

Profile in `Cargo.toml`, unchanged: `lto = "thin"`, `strip = "debuginfo"`, `trim-paths = "object"`.

The checkout has to be built at the path `/build/warpgate`. OpenSSL stores its modules directory as that path, and the C compiler stores the `-ffile-prefix-map` text. A bind mount gives every checkout the same path:

```sh
sudo mkdir -p /build/warpgate
sudo mount --bind /path/to/checkout /build/warpgate
sudo --preserve-env=PATH \
  bash -c 'cd /build/warpgate && exec ./docs/neil/reproducible-build.sh'
sudo umount /build/warpgate
```

The script sets `HOME`, `CARGO_HOME`, and `RUSTUP_HOME` itself. `$ROOT` is `/build/warpgate`. `$SYSROOT` is `rustc --print sysroot`.

`RUSTFLAGS` replaces `.cargo/config.toml`, so the script repeats the tokio cfg and uses one rustc thread. `-Zthreads=8` from the repo config is not bit-stable. The remap list is in this order, and that order is part of the hash:

```
--cfg tokio_unstable -Zthreads=1
--remap-path-prefix=$ROOT=/src
--remap-path-prefix=$CARGO_HOME=/cargo
--remap-path-prefix=$SYSROOT=/toolchain
--remap-path-prefix=$HOME=/home
```

`CFLAGS` and `CXXFLAGS`:

```
-ffile-prefix-map=$ROOT=/src
-ffile-prefix-map=$CARGO_HOME=/cargo
-ffile-prefix-map=$SYSROOT=/toolchain
-ffile-prefix-map=$HOME=/home
-frandom-seed=warpgate
```

`HOME` is the last remap. Clang applies these maps so the last matching prefix wins. A cargo registry under `$HOME/.cargo` is therefore rewritten to `/home/.cargo`, not to `/cargo`, even though the `CARGO_HOME` map is earlier and more specific. This build avoids that by setting `CARGO_HOME=/usr/local/cargo`, which is not under `HOME`. Do not reorder the maps and do not point `CARGO_HOME` at `$HOME/.cargo`. Either change produces a different binary. Putting the longer prefix last is a follow-up for a later release, not for this hash.

## Features and command

Default feature `sqlite`, plus `mysql,postgres,rdp-openssl-tls`. Do not pass `--no-default-features`.

From a clean checkout of `3edc1a7865295399b9da869f32fdd0dff5ad39e1`, not the branch head:

```sh
docs/neil/reproducible-build.sh
```

That runs `npm ci`, checks the jar, generates both API clients from the committed OpenAPI schemas, runs `npx vite build`, then:

```sh
cargo build --release --locked -p warpgate --features mysql,postgres,rdp-openssl-tls
```

The UI is embedded from `warpgate-web/dist`, which is not in git. Regenerating it inside the script is part of the hash.
