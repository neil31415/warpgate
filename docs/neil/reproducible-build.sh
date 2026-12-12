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

SOURCE_DATE_EPOCH=1797082550
NODE_VERSION=v22.24.0
NPM_VERSION=10.9.9
JAVA_NEEDLE='openjdk version "21.0.13.0.3"'
JAR_SHA256=3a757276c31d249a4f06a14651b1ff1f1a5cf46e110a70adcc4a6a2834f85561
RUSTC_NEEDLE='rustc 1.102.0-nightly (5b7b37aef 2026-11-08)'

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

CARGO_HOME=${CARGO_HOME:-$HOME/.cargo}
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
