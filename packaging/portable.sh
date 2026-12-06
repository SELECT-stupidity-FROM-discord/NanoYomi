#!/usr/bin/env bash
# Packs an assembled build as a portable download. Run it after dist/nano is made, and dist/Nano.app on macOS.
set -euo pipefail
cd "$(dirname "$0")/.."
name="nano-$1-portable"
rm -rf dist/portable "$name".*
mkdir -p dist/portable/Nano
case "$(uname)" in
  Darwin)
    cp -R dist/Nano.app dist/portable/Nano/
    cp packaging/portable.txt dist/portable/Nano/Nano.app/Contents/Resources/
    cp packaging/portable-macos.txt dist/portable/Nano/README.txt
    # Adding a file breaks the signature, so the copy is signed again
    codesign --force --deep -s - dist/portable/Nano/Nano.app
    ditto -c -k --keepParent dist/portable/Nano "$name.zip" ;;
  MINGW* | MSYS*)
    cp -R dist/nano/. dist/portable/Nano/
    cp packaging/portable.txt dist/portable/Nano/
    # Notepad is happiest with Windows line endings
    sed 's/\r*$/\r/' packaging/portable-windows.txt > dist/portable/Nano/README.txt
    (cd dist/portable && 7z a -bso0 "../../$name.zip" Nano) ;;
  *)
    cp -a dist/nano/. dist/portable/Nano/
    cp packaging/portable.txt dist/portable/Nano/
    cp packaging/portable-linux.txt dist/portable/Nano/README.txt
    tar -C dist/portable -czf "$name.tar.gz" Nano ;;
esac
ls -lh "$name".*
