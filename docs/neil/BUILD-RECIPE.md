# Build recipe for the v0.32.0 bastion binary

The release binary is built from commit `47984763`, not from the branch head. This copy of the script pins `4798476322a8c4840f9ce826a962123767bf8559`. Save it, check out that commit, and run the saved copy. Do not set `WARPGATE_ALLOW_OTHER_COMMIT`.

```sh
cp docs/neil/reproducible-build.sh /tmp/reproducible-build.sh
git checkout 4798476322a8c4840f9ce826a962123767bf8559
bash /tmp/reproducible-build.sh
```

`warpgate version` is compiled into the file. The lockfile bump was committed first, and the binary was built from that commit, so the version string is `v0.32.0-20-g47984763`. Later docs commits update this recipe and the pin. Building a docs commit changes the version string and the hash. Do not install that build.

The copy of `docs/neil/reproducible-build.sh` stored inside `47984763` still pins `3edc1a7865295399b9da869f32fdd0dff5ad39e1`. `git checkout` of that commit puts that older copy back. Anyone who runs that older copy needs `WARPGATE_ALLOW_OTHER_COMMIT=1`. Two checkouts of `47984763`, in different directories, must produce the same sha256.

Do not install `6fc5acc95177ef9a85627aa5def0314c1b0d46db8b7e58b2e40d787eafefeffd` (`3edc1a78`, 122535816 bytes). That binary links `p521` 0.14.0. Do not install `e2a5a035dd9fae21ae64c09c09441eecbfbe15e0b8fdea36c0d68615f5ba02ea` (163958744 bytes). Building `b2dc9d52` produced sha256 `e190e641`… and `warpgate version` `v0.32.0-17-gb2dc9d52`. None of those is the binary to install.

## Result

Two checkouts, `/tmp/wg-p521-a` and `/tmp/wg-p521-b`, each bind-mounted at `/build/warpgate` and built with `WARPGATE_ALLOW_OTHER_COMMIT=1`. `cmp` reported the binaries identical. Both sha256s are `e4a5bf1430589e18832331321110ad58464ac9e698524fcccceb6fe4c77c0213`.

- Commit: `4798476322a8c4840f9ce826a962123767bf8559`
- `warpgate version`: `v0.32.0-20-g47984763`
- sha256: `e4a5bf1430589e18832331321110ad58464ac9e698524fcccceb6fe4c77c0213`
- size: 122651528 bytes
- gzip sha256: `6ea33e45804f846630550f70ca01ee3b91bc5faeb7e6ee226fc7fcafc51204fe` (42766232 bytes)
- Parts, 9 MiB each, on the shared box at `/workspace/dex/warpgate-v0.32.0/47984763/`: `warpgate.gz.part-aa` through `warpgate.gz.part-ae`, plus `SHA256SUMS`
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
  bash -c 'cd /build/warpgate && exec bash /tmp/reproducible-build.sh'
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

From a clean checkout of `4798476322a8c4840f9ce826a962123767bf8559`, not the branch head, run the saved copy of this script. That copy pins `47984763`, so do not set `WARPGATE_ALLOW_OTHER_COMMIT`. The script `git checkout` leaves in the tree still names `3edc1a78`; running that copy needs the override.

```sh
bash /tmp/reproducible-build.sh
```

That runs `npm ci`, checks the jar, generates both API clients from the committed OpenAPI schemas, runs `npx vite build`, then:

```sh
cargo build --release --locked -p warpgate --features mysql,postgres,rdp-openssl-tls
```

The UI is embedded from `warpgate-web/dist`, which is not in git. Regenerating it inside the script is part of the hash.
