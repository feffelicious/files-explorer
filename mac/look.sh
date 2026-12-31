#!/bin/bash
# Opens the app in a few ways, uses it, and writes a picture of each to the
# output, to look at from anywhere: paste it after "data:image/jpeg;base64,".
# For GitHub's machines, where scripts may press keys and take pictures.
app="$1/Contents/MacOS/files-explorer"
failed=0

keys() { osascript -e "tell application \"System Events\" to $1" || failed=1; }

picture() {
  screencapture -x -t png look.png
  sips -s format jpeg -s formatOptions 70 -Z 1600 look.png --out look.jpg > /dev/null
  echo "::group::$1"
  echo "picture $1 $(base64 < look.jpg | tr -d '\n')"
  echo '::endgroup::'
}

# Name, seconds to wait, and what to open it with.
start() {
  name=$1; shift; wait=$1; shift
  open -n -a "$(dirname "$(dirname "$(dirname "$app")")")" --args "$@"
  sleep "$wait"
  pgrep -x files-explorer > /dev/null || { echo "::error::$name ended by itself"; failed=1; }
}

stop() {
  osascript -e 'tell application "System Events" to keystroke "q" using command down'
  for _ in 1 2 3 4 5; do pgrep -x files-explorer > /dev/null || return; sleep 1; done
  echo "::error::it did not close"; failed=1; pkill -x files-explorer
}

start start 6 --made-up 300000 --light
picture start
stop
start map 6 --files 300000 --dark
picture map
stop
exit $failed
