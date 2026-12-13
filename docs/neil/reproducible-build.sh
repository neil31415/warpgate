#!/bin/bash
# Bit-for-bit release build for the bastion binary.
# Run from any checkout of the recorded commit. Two checkouts in different
# directories must produce the same sha256. See docs/neil/BUILD-RECIPE.md.
set -euo pipefail

ROOT=$(git rev-parse --show-toplevel)
cd "$ROOT"
# OpenSSL bakes its modules directory into the binary, and the C compiler
# records the -ffile-prefix-map argument itself. Both contain the checkout
# path. Bind-mounting every checkout at this path makes those strings match.
if [[ "$ROOT" != "/build/warpgate" ]]; then
  echo "This build must run with the checkout at /build/warpgate." >&2
  echo "From the checkout: sudo mount --bind \"\$PWD\" /build/warpgate && sudo /build/warpgate/docs/neil/reproducible-build.sh" >&2
  exit 1
fi

# The version string is compiled into the binary. Building any other commit,
# including a later docs commit on this branch, changes the hash.
# This copy pins 47984763. A checkout of that commit does not need
# WARPGATE_ALLOW_OTHER_COMMIT when this copy is the script that runs.
# The copy stored inside 47984763 still names 3edc1a78. Running that copy
# needs the override. Building b2dc9d52 produced e190e641... and
# v0.32.0-17-gb2dc9d52.
EXPECTED_COMMIT=4798476322a8c4840f9ce826a962123767bf8559
HEAD_COMMIT=$(git rev-parse HEAD)
if [[ "$HEAD_COMMIT" != "$EXPECTED_COMMIT" && "${WARPGATE_ALLOW_OTHER_COMMIT:-}" != 1 ]]; then
  echo "HEAD is $HEAD_COMMIT." >&2
  echo "The release binary is built from $EXPECTED_COMMIT." >&2
  echo "git checkout $EXPECTED_COMMIT" >&2
  echo "Set WARPGATE_ALLOW_OTHER_COMMIT=1 to build this HEAD anyway." >&2
  exit 1
fi

# These three are part of the hash. Do not substitute the caller's home
# or a default cargo directory. See BUILD-RECIPE.md for the remap-order note.
export HOME=/home/ubuntu
export CARGO_HOME=/usr/local/cargo
export RUSTUP_HOME=/usr/local/rustup

SOURCE_DATE_EPOCH=1797082550
NODE_VERSION=v22.24.0
NPM_VERSION=10.9.9
JAVA_NEEDLE='openjdk version "21.0.13.0.3"'
JAR_SHA256=3a757276c31d249a4f06a14651b1ff1f1a5cf46e110a70adcc4a6a2834f85561
RUSTC_NEEDLE='rustc 1.102.0-nightly (5b7b37aef 2026-11-08)'
CC_LINE='Ubuntu clang version 18.1.3 (1ubuntu1)'
GCC14_LINE='gcc-14 (Ubuntu 14.2.0-4ubuntu2~24.04.1) 14.2.0'

cc_line=$(cc --version | head -1)
if [[ "$cc_line" != "$CC_LINE" ]]; then
  echo "cc --version is '$cc_line'" >&2
  echo "need '$CC_LINE' (clang-18 18.1.3-1ubuntu1). The release binary was compiled with that cc." >&2
  exit 1
fi
gcc14_line=$(gcc-14 --version | head -1)
if [[ "$gcc14_line" != "$GCC14_LINE" ]]; then
  echo "gcc-14 --version is '$gcc14_line'" >&2
  echo "need '$GCC14_LINE'." >&2
  exit 1
fi

if [[ "$(node -v)" != "$NODE_VERSION" ]]; then
  echo "node is $(node -v), need $NODE_VERSION" >&2
  exit 1
fi
if [[ "$(npm -v)" != "$NPM_VERSION" ]]; then
  echo "npm is $(npm -v), need $NPM_VERSION" >&2
  exit 1
fi
if ! java -version 2>&1 | head -1 | grep -F "$JAVA_NEEDLE" >/dev/null; then
  java -version >&2 || true
  echo "Java must be OpenJDK $JAVA_NEEDLE" >&2
  exit 1
fi
if [[ "$(rustc -V)" != "$RUSTC_NEEDLE" ]]; then
  echo "rustc is $(rustc -V), need $RUSTC_NEEDLE" >&2
  exit 1
fi

SYSROOT=$(rustc --print sysroot)

export SOURCE_DATE_EPOCH
export CARGO_INCREMENTAL=0
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
export TZ=UTC
# Keep the flags from .cargo/config.toml. RUSTFLAGS replaces that list.
# -Zthreads=1: parallel rustc codegen is not bit-stable. .cargo/config.toml
# asks for 8 threads; this recipe overrides that.
export RUSTFLAGS="--cfg tokio_unstable -Zthreads=1 --remap-path-prefix=${ROOT}=/src --remap-path-prefix=${CARGO_HOME}=/cargo --remap-path-prefix=${SYSROOT}=/toolchain --remap-path-prefix=${HOME}=/home"
PREFIX_MAP="-ffile-prefix-map=${ROOT}=/src -ffile-prefix-map=${CARGO_HOME}=/cargo -ffile-prefix-map=${SYSROOT}=/toolchain -ffile-prefix-map=${HOME}=/home -frandom-seed=warpgate"
export CFLAGS="${PREFIX_MAP}"
export CXXFLAGS="${PREFIX_MAP}"

cd "$ROOT/warpgate-web"
npm ci
echo "${JAR_SHA256}  node_modules/@openapitools/openapi-generator-cli/versions/7.7.0.jar" | sha256sum -c
npm run openapi:client:admin
npm run openapi:client:gateway
npx vite build
cd "$ROOT"

cargo build --release --locked -p warpgate --features mysql,postgres,rdp-openssl-tls
sha256sum "$ROOT/target/release/warpgate"
"$ROOT/target/release/warpgate" version
