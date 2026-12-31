#!/bin/bash
# Compares what the scanner finds on a real Mac with `du`, and with what macOS says is in use.
# sizes.sh FXBENCH, where the user may use sudo without a password.
bench=$1
failed=0

# Bytes in a folder according to the scanner. Text about it goes to the screen.
found() { "$@" | tee /dev/stderr | sed -n 's/.*about \([0-9.]*\) GB on disk.*/\1/p' | head -1; }

# compare NAME FOUND EXPECTED PERCENT, in GB
compare() {
  awk -v name="$1" -v a="$2" -v b="$3" -v most="$4" 'BEGIN {
    off = b > 0 ? (a - b) / b * 100 : 0
    printf "== %s: found %.2f GB, should be %.2f GB, off by %.2f%%\n", name, a, b, off
    exit (off > most || off < -most || a == 0)
  }' || { echo "::error::$1 is off"; failed=1; }
}

du_gb() { awk '{ printf "%.2f", $1 * 1024 / 1e9 }'; }

# Folder by folder, with the rights that a user has.
for folder in /Applications /Library /usr /opt "$HOME"; do
  a=$(found "$bench" walk "$folder")
  b=$(du -skx "$folder" 2> /dev/null | du_gb)
  compare "$folder" "$a" "$b" 0.5
done

# Everything, as an administrator, or it would leave out too much to compare. What
# is on the disk is in two volumes that macOS shows as one.
a=$(found sudo "$bench" walk /)
used=0
for volume in / /System/Volumes/Data; do
  part=$(diskutil info -plist "$volume" | plutil -extract CapacityInUse raw - )
  used=$((used + part))
done
compare 'the whole disk' "$a" "$(awk -v n=$used 'BEGIN { printf "%.2f", n / 1e9 }')" 3

echo '== How fast, and how it compares'
"$bench" walk /Applications > /dev/null
for threads in 1 2 3 4 6 8 12; do
  for way in all plain; do
    [ $way = plain ] && export FX_PLAIN=1 || unset FX_PLAIN
    echo "$way: $("$bench" walk /Applications --threads $threads | head -1)"
  done
done
unset FX_PLAIN
time du -skx /Applications
exit $failed
