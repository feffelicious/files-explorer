#!/bin/bash
# Checks the MFT scanner against a real NTFS file system.
#
# Creates an NTFS image, fills it through ntfs-3g with the awkward cases, and
# compares every file's size and space with what ntfs-3g reports. Needs root,
# mkntfs, ntfs-3g and setfattr (Debian: ntfs-3g attr).
#
#   tests/ntfs-image.sh [path to fxbench] [cluster size]
set -euo pipefail
bench=$(realpath "${1:-target/release/fxbench}")
cluster=${2:-4096}
work=$(mktemp -d)
mnt=$work/mnt
trap 'mountpoint -q "$mnt" && umount "$mnt"; rm -rf "$work"' EXIT
mkdir "$mnt"
truncate -s 600M "$work/disk.img"
mkntfs -q -F -Q -c "$cluster" "$work/disk.img" 2> "$work/mkntfs.log" || { cat "$work/mkntfs.log"; exit 1; }
mount() { ntfs-3g -o compression,streams_interface=xattr "$work/disk.img" "$mnt"; }
mount

python3 - "$mnt" <<'PY'
import os, sys, random
root = sys.argv[1]; random.seed(1)
j = lambda *p: os.path.join(root, *p)
# Many small files, some resident in the MFT, spread over nested folders.
folders = [root]
for i in range(400):
    d = os.path.join(random.choice(folders), f"dir{i}"); os.mkdir(d); folders.append(d)
for i in range(12000):
    with open(os.path.join(random.choice(folders), f"file{i}.txt"), "wb") as f:
        f.write(b"x" * random.choice([0, 1, 100, 600, 700, 5000, 9000, 40000]))
# Deleting some leaves free records, and holes for later files to land in.
for i, (d, _, fs) in enumerate(list(os.walk(root))):
    for f in fs[::3]: os.remove(os.path.join(d, f))
# Names: long paths, non-ASCII, astral characters.
deep = root
for i in range(12): deep = os.path.join(deep, "a long folder name " * 2 + str(i)); os.mkdir(deep)
for n in ["Räksmörgås.txt", "日本語.txt", "🎬 film.mkv", "x" * 255]: open(os.path.join(deep, n), "wb").write(b"n" * 5000)
# Hard links: enough to need extension records.
open(j("linked"), "wb").write(b"L" * 50000); os.mkdir(j("links"))
for i in range(60): os.link(j("linked"), j("links", f"another name for the same file {i}"))
# Sparse, and fragmented by writing two files in turns.
with open(j("sparse"), "wb") as f: f.seek(50_000_000); f.write(b"end")
with open(j("frag-a"), "wb", 0) as a, open(j("frag-b"), "wb", 0) as b:
    for i in range(1500):
        a.write(b"a" * 4096); os.fsync(a.fileno()); b.write(b"b" * 8192); os.fsync(b.fileno())
with open(j("holes"), "wb", 0) as f:
    for i in range(3000): f.seek(i * 200_000); f.write(b"h" * 5000)
# Alternate data stream.
open(j("with-stream"), "wb").write(b"s" * 10); os.setxattr(j("with-stream"), "user.extra", b"e" * 60000)
PY
# Files created in a compressed folder are compressed. Not possible with large clusters.
if [ "$cluster" -le 4096 ]; then
  mkdir "$mnt/compressed"
  setfattr -h -v 0x00080000 -n system.ntfs_attrib "$mnt/compressed"
  for i in 1 2 3; do python3 -c "print('compress me $i\n' * 65000)" > "$mnt/compressed/c$i"; done
fi
sync; umount "$mnt"; mount
find "$mnt" -mindepth 1 -printf '%y\t%s\t%b\t%n\t%P\0' > "$work/expected"
umount "$mnt"

"$bench" list "$work/disk.img" > "$work/actual" 2> "$work/summary"
cat "$work/summary"
python3 - "$work" <<'PY'
import sys, re
work = sys.argv[1]
expected, links = {}, {}
for row in open(f"{work}/expected", "rb").read().split(b"\0")[:-1]:
    kind, size, blocks, n, path = row.split(b"\t", 4)
    expected[b"/" + path] = (kind, int(size), int(blocks) * 512, int(n))
actual = {}
for row in open(f"{work}/actual", "rb").read().split(b"\n")[:-1]:
    kind, size, alloc, path = row.split(b"\t", 3)
    actual[path] = (kind, int(size), int(alloc))
system = {p for p in actual if p == b"/" or p.startswith(b"/$")}
missing, extra = expected.keys() - actual.keys(), actual.keys() - expected.keys() - system
bad = []
shared = {}
for p, (kind, size, blocks, n) in expected.items():
    if p not in actual: continue
    k, s, a = actual[p]
    if k != kind: bad.append((p, "kind", kind, k))
    if kind != b"f": continue
    if n > 1:
        shared.setdefault(size, []).append((s, a)); continue
    if s != size: bad.append((p, "size", size, s))
    # ntfs-3g leaves other streams out of its block count; we include them.
    # For files stored inside the MFT it reports their rounded length; they occupy no clusters.
    resident = a == 0 and size < 1024 and blocks == -(-size // 512) * 512
    # Nor does it count the clusters listing the many parts of a fragmented file.
    listed = p in (b"/frag-a", b"/frag-b", b"/holes") and 0 < a - blocks <= 65536
    if a != blocks and p != b"/with-stream" and not resident and not listed: bad.append((p, "allocated", blocks, a))
charged = [x for x in shared[50000] if x != (0, 0)]
m = dict(re.findall(r"(\w+) (\d+)", open(f"{work}/summary").read()))
print(f"compared {len(expected)} entries; missing {len(missing)}, extra {len(extra)}, wrong {len(bad)}")
print("hard links:", len(shared[50000]), "names, charged:", charged)
print("stream file:", actual[b"/with-stream"])
print("compressed:", [actual.get(b"/compressed/c%d" % i) for i in (1, 2, 3)])
gap = int(m["used"]) - int(m["allocated"])
print(f"used {m['used']}, found {m['allocated']}, gap {gap}")
for b in bad[:10] + sorted(missing)[:5] + sorted(extra)[:5]: print("  ", b)
ok = not missing and not extra and not bad and len(charged) == 1 and actual[b"/with-stream"][2] >= 60000 and gap == 0
if b"/compressed" in actual: ok = ok and all(0 < actual[b"/compressed/c%d" % i][2] < 500000 for i in (1, 2, 3))
sys.exit(0 if ok else 1)
PY
echo PASS
