#!/bin/sh
# usage: tests/smoke.sh /path/to/ventoy-wimiso
set -eu
BIN=$1
TMP=$(mktemp -d)
mkdir -p "$TMP/t/boot" "$TMP/t/efi/microsoft/boot"
python3 - "$TMP/t" "$TMP/real.wim" <<'PY'
import sys
base = sys.argv[1]
for rel, n in [('BOOTMGR',367472),('boot/bcd',8192),('boot/boot.sdi',983040),('boot/etfsboot.com',4096),('efi.img',1179648),('efi/microsoft/boot/bcd',32768)]:
    open(base+'/'+rel,'wb').write(b'A'*n)
open(base+'/boot/boot.wim','wb').write(b'\x00')
open(sys.argv[2],'wb').write(b'MSWIM\x00\x00\x00' + b'\x00'*100000)
PY
"$BIN" verify-template "$TMP/t"
"$BIN" build "$TMP/t" --wim "$TMP/real.wim" -o "$TMP/ventoy_wimboot.img"
"$BIN" inspect "$TMP/ventoy_wimboot.img" | grep -q 'BOOT.WIM'
echo SMOKE-OK
