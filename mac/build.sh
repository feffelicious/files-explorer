#!/bin/bash
# Makes target/mac/Files Explorer.app, for Apple and Intel processors, and packs it.
# Needs a Mac with Rust and the command line tools of Xcode.
#
# build.sh program TARGET makes only the program for one kind of processor, and
# build.sh app puts together what is there. That way two machines can share the work.
set -euo pipefail
cd "$(dirname "$0")/.."
export MACOSX_DEPLOYMENT_TARGET=11.0
# Those for a release of the Windows version take far longer to build.
export CARGO_PROFILE_RELEASE_LTO=thin CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
what="${1:-all}"
programs=target/mac-programs
out=target/mac
app="$out/Files Explorer.app"

program() {
  mkdir -p "$programs"
  cargo build --release --locked -p files-explorer --target "$1"
  cp "target/$1/release/files-explorer" "$programs/$1"
}

case "$what" in
  program) program "$2"; exit ;;
  icon) cargo run --release --locked -p files-explorer --example mac_icon -- "$programs/icon.iconset"; exit ;;
  all)
    program aarch64-apple-darwin
    program x86_64-apple-darwin
    "$0" icon
    ;;
  app) ;;
esac

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
rm -rf "$out"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
lipo -create -output "$app/Contents/MacOS/files-explorer" "$programs"/*-apple-darwin
chmod +x "$app/Contents/MacOS/files-explorer"

sed "s/VERSION/$version/" mac/Info.plist > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
iconutil --convert icns --output "$app/Contents/Resources/icon.icns" "$programs/icon.iconset"
python3 installer/licences.py --mac "$app/Contents/Resources/Licences.txt"
cp LICENSE "$app/Contents/Resources/Licence of Files Explorer.txt"

# Without an account at Apple. Programs with no signature at all do not start on Apple processors.
codesign --force --sign - "$app"
codesign --verify --strict --verbose "$app"
# Unlike other ways to pack it, this keeps everything as it is.
ditto -c -k --keepParent "$app" "$out/Files-Explorer-mac.zip"
ls -l "$out"
