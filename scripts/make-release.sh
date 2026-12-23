#!/bin/bash
# Builds the release bundle dist/fslabsallocator-<version>.zip containing:
#   source/        the committed source tree (git archive of HEAD)
#   crates/        the four .crate packages, verified by `cargo package`
#   api-docs/      rendered rustdoc for the workspace
#   docs/          architecture, limits, regression report, testing, migration
#   CHECKSUMS.sha256
# Run from a clean checkout: release artifacts are built from HEAD.
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(grep -m1 '^version' fslabsallocator/Cargo.toml | cut -d'"' -f2)
name="fslabsallocator-$version"
out="dist/$name"
rm -rf "$out" "dist/$name.zip"
mkdir -p "$out"/{source,crates}

echo "== checks"
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D clippy::all
cargo test --workspace --release

echo "== packages"
cargo package --workspace --target-dir target/package-build
cp target/package-build/package/*.crate "$out/crates/"

echo "== api docs"
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cp -r target/doc "$out/api-docs"
cat > "$out/api-docs/index.html" <<HTML
<!DOCTYPE html><meta charset="utf-8"><title>$name API docs</title>
<meta http-equiv="refresh" content="0; url=fslabsallocator/index.html">
<a href="fslabsallocator/index.html">fslabsallocator API documentation</a>
HTML

echo "== source"
git archive --format=tar --prefix=source/ HEAD | tar -x -C "$out"
cp -r docs "$out/docs"
sed "s#(\.\./docs/#(docs/#g" fslabsallocator/README.md > "$out/README.md"
cp LICENSE-APACHE LICENSE-FINSENTRY NOTICE PATENTS tldr-license.md "$out/"

(cd "$out" && find . -type f ! -name CHECKSUMS.sha256 -print0 | sort -z | xargs -0 sha256sum > CHECKSUMS.sha256)
(cd dist && zip -qr "$name.zip" "$name")
echo "== wrote dist/$name.zip"
