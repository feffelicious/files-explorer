#!/bin/bash
# Compares what the scanner finds on a real Mac with `du`, and with what macOS says is in use.
# sizes.sh FXBENCH, then either folders to compare, `whole` for the whole disk as
# an administrator, which must work without a password, or `speed`.
bench=$1
shift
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

# Everything. A user could not see enough of it to compare. What is on the disk is
# in two volumes that macOS shows as one.
whole() {
  a=$(found sudo "$bench" walk /)
  used=0
  for volume in / /System/Volumes/Data; do
    part=$(diskutil info -plist "$volume" | plutil -extract CapacityInUse raw -)
    used=$((used + part))
  done
  compare 'the whole disk' "$a" "$(awk -v n=$used 'BEGIN { printf "%.2f", n / 1e9 }')" 3
}

# How fast it is, with everything in a folder asked for at once and one by one.
speed() {
  "$bench" walk /Applications > /dev/null
  for threads in 1 2 3 4 6 8 12; do
    echo "at once: $("$bench" walk /Applications --threads $threads | head -1)"
    echo "one by one: $(FX_PLAIN=1 "$bench" walk /Applications --threads $threads | head -1)"
  done
}

for what in "$@"; do
  case "$what" in
    whole | speed) "$what" ;;
    *)
      a=$(found "$bench" walk "$what")
      b=$(du -skx "$what" 2> /dev/null | du_gb)
      compare "$what" "$a" "$b" 0.5
      ;;
  esac
done
exit $failed
