#!/bin/bash
# Makes target/mac/Files Explorer.app, for Apple and Intel processors, and packs it.
# Needs a Mac with Rust and the command line tools of Xcode.
set -euo pipefail
cd "$(dirname "$0")/.."
export MACOSX_DEPLOYMENT_TARGET=11.0
targets="${TARGETS:-aarch64-apple-darwin x86_64-apple-darwin}"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out=target/mac
app="$out/Files Explorer.app"
rm -rf "$out"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

# At the same time, each into a folder of its own, or one would wait for the other.
programs=() jobs=()
for target in $targets; do
  cargo build --release --locked -p files-explorer --target "$target" --target-dir "target/for-$target" & jobs+=($!)
  programs+=("target/for-$target/$target/release/files-explorer")
done
for job in "${jobs[@]}"; do wait "$job"; done
lipo -create -output "$app/Contents/MacOS/files-explorer" "${programs[@]}"

sed "s/VERSION/$version/" mac/Info.plist > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
cargo run --quiet --locked -p files-explorer --example mac_icon -- "$out/icon.iconset"
iconutil --convert icns --output "$app/Contents/Resources/icon.icns" "$out/icon.iconset"
python3 installer/licences.py --mac "$app/Contents/Resources/Licences.txt"
cp LICENSE "$app/Contents/Resources/Licence of Files Explorer.txt"

# Without an account at Apple. Programs with no signature at all do not start on Apple processors.
codesign --force --sign - "$app"
codesign --verify --strict --verbose "$app"
# Unlike other ways to pack it, this keeps everything as it is.
ditto -c -k --keepParent "$app" "$out/Files-Explorer-mac.zip"
ls -l "$out"
