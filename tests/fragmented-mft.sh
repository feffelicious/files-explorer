#!/bin/bash
# Forces the MFT itself into hundreds of pieces, so that $MFT needs an attribute
# list and extension records to describe where it is, and checks that every file
# is still found. Same requirements as ntfs-image.sh.
set -euo pipefail
bench=$(realpath "${1:-target/release/fxbench}")
work=$(mktemp -d)
mnt=$work/mnt
trap 'mountpoint -q "$mnt" && umount "$mnt"; rm -rf "$work"' EXIT
mkdir "$mnt"
truncate -s 40M "$work/disk.img"
mkntfs -q -F -Q -c 512 "$work/disk.img" 2> "$work/log" || { cat "$work/log"; exit 1; }
ntfs-3g "$work/disk.img" "$mnt"
python3 - "$mnt" <<'PY'
import os, sys, errno
root = sys.argv[1]
# Fill the volume, then free every other piece, so only scattered space is left.
os.mkdir(root + "/fill"); names = []
try:
    for i in range(100000):
        p = f"{root}/fill/{i}"; names.append(p)
        with open(p, "wb") as f: f.write(b"f" * 3000)
except OSError as e:
    assert e.errno == errno.ENOSPC
for p in names[::2]:
    if os.path.exists(p): os.remove(p)
# New files need new records once the freed ones are used up.
os.mkdir(root + "/more")
try:
    for i in range(100000): open(f"{root}/more/{i}", "wb").close()
except OSError as e:
    assert e.errno == errno.ENOSPC
PY
find "$mnt" -mindepth 1 -printf '/%P\n' | sort > "$work/expected"
umount "$mnt"
"$bench" list "$work/disk.img" 2> "$work/summary" | cut -f4 | grep -v -e '^/$' -e '^/\$' | sort > "$work/actual"
cat "$work/summary"
diff "$work/expected" "$work/actual" > "$work/diff" || { head "$work/diff"; exit 1; }
read -r _ pieces _ < "$work/summary"
used=$(sed 's/.* used //' "$work/summary"); found=$(sed 's/.* allocated \([0-9]*\).*/\1/' "$work/summary")
echo "$(wc -l < "$work/expected") entries match; MFT in $pieces pieces; used $used, found $found"
[ "$pieces" -gt 100 ] && [ "$used" = "$found" ]
echo PASS
