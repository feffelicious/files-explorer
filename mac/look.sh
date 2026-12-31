#!/bin/bash
# look.sh APP opens the app in a few ways, uses it like a user does, and writes a
# picture of each to the output, to look at from anywhere: paste it after
# "data:image/jpeg;base64,". For GitHub's machines, where scripts may press keys
# and take pictures.
failed=0

complain() { echo "::error::$1"; failed=1; }

picture() {
  screencapture -x -t png look.png
  sips -s format jpeg -s formatOptions 70 -Z 1600 look.png --out look.jpg > /dev/null
  echo "::group::$1"
  echo "picture $1 $(base64 < look.jpg | tr -d '\n')"
  echo '::endgroup::'
}

# press KEY [MODIFIER], where a key is its number or a letter.
press() {
  local what="keystroke \"$1\""
  [[ $1 =~ ^[0-9]+$ ]] && what="key code $1"
  osascript -e "tell application \"System Events\" to $what${2:+ using $2}" || failed=1
  sleep 1
}
down=125 up=126 right=124 enter=36 backspace=51 escape=53 f10=109 tab=48 space=49

# click X Y [control], in points from the top left.
click() {
  osascript -l JavaScript -e "
    ObjC.import('CoreGraphics');
    for (const kind of [5, 1, 2]) {
      const e = \$.CGEventCreateMouseEvent(null, kind, {x: $1, y: $2}, 0);
      if ('$3' && kind != 5) \$.CGEventSetFlags(e, 0x40000);
      \$.CGEventPost(0, e);
      delay(0.1);
    }"
  sleep 1
}

# start SECONDS ARGUMENTS
start() {
  local wait=$1; shift
  open -n -a "$app" --args "$@"
  sleep "$wait"
  pgrep -x files-explorer > /dev/null || complain 'it ended by itself'
}

stop() {
  press q 'command down'
  for _ in 1 2 3 4 5; do pgrep -x files-explorer > /dev/null || return; sleep 1; done
  complain 'it did not close'; pkill -x files-explorer
}

windows() { osascript -e 'tell application "System Events" to get {name, position, size} of every window of process "files-explorer"'; }

main() {
  # With its whole path, or macOS looks for it among those it knows.
  app=$(cd "$1" && pwd)
  start 6 --made-up 300000 --light
  windows
  picture start-made-up
  stop
  start 6 --files 300000 --dark
  picture map-made-up
  press , 'command down'
  picture settings
  stop

  start 5
  picture start
  # With the keyboard to the button that opens the dialog of macOS, and there to a folder.
  for _ in 1 2 3; do press $tab; done
  press $space
  sleep 2
  picture dialog
  press g '{command down, shift down}'
  press /Library/Fonts
  press $enter
  sleep 1
  press $enter
  sleep 3
  picture chosen
  windows | grep /Library/Fonts || complain 'the folder was not chosen'
  stop
  # As on a Mac that keeps folders closed.
  launchctl setenv FX_NO_ACCESS 1
  start 45 / --light
  picture disk
  stop
  launchctl unsetenv FX_NO_ACCESS

  # Files that nobody else needs.
  place="$HOME/fx pictures"
  mkdir -p "$place/more"
  mkfile 300m "$place/film.mp4"; mkfile 200m "$place/other film.mov"; mkfile 20m "$place/more/song.mp3"
  sync
  stat -f '%N: %z bytes, %b blocks' "$place"/*
  start 5 "$place" --dark
  # What another program does shows up by itself.
  mkfile 150m "$place/new film.mp4"
  rm "$place/more/song.mp3"
  sleep 3
  picture live
  rm "$place/new film.mp4"
  sleep 2
  press $down; press $down
  press $f10 'shift down'
  picture menu
  press $escape
  press c 'command down'
  echo "Copied: $(pbpaste)"
  [ "$(pbpaste)" = "$place/film.mp4" ] || complain 'the path was not copied'
  press $backspace 'command down'
  picture question
  [ -e "$place/film.mp4" ] || complain 'something is gone without a yes'
  press $enter
  sleep 2
  picture in-trash
  [ -e "$place/film.mp4" ] && complain 'the film is still there'
  [ -e "$HOME/.Trash/film.mp4" ] || complain 'the film is not in the Trash'
  click 700 500 control
  picture control-click
  press $escape
  press s 'command down'
  sleep 2
  picture save
  press $enter
  sleep 3
  picture saved
  # The dialog offers the folder that was chosen before.
  table=$(find /Library/Fonts "$HOME" -maxdepth 2 -name 'fx pictures *.csv' 2> /dev/null | head -1)
  head -4 "$table" || complain 'there is no table'
  rm -f "$table"
  press e 'command down'
  sleep 2
  picture finder
  rm -f "$HOME/.Trash/film.mp4"
  open -a "$app"
  sleep 1
  press i 'command down'
  sleep 2
  picture info
  open -a "$app"
  sleep 1
  stop
  rm -r "$place"

  # Two files, one after the other. What emptying the Trash frees is about both.
  bin="$HOME/fx bin"
  mkdir "$bin"
  mkfile 300m "$bin/first.mp4"; mkfile 200m "$bin/second.mp4"
  start 25 "$HOME" --light
  press f 'command down'
  press 'fx bin'
  press $enter
  press $down; press $down; press $right; press $down
  for _ in 1 2; do
    press $backspace 'command down'
    press $enter
    sleep 3
    press $down
  done
  picture two-in-trash
  [ -z "$(ls "$bin")" ] || complain 'not both are in the Trash'
  rm -f "$HOME/.Trash/first.mp4" "$HOME/.Trash/second.mp4"
  sleep 4
  picture emptied
  stop
  rmdir "$bin"

  # What macOS says the first time, if it takes the app for a download.
  spctl --status
  mkdir -p "$HOME/Applications"
  cp -R "$app" "$HOME/Applications/"
  copy="$HOME/Applications/$(basename "$app")"
  xattr -w com.apple.quarantine "0083;$(printf %x "$(date +%s)");Safari;$(uuidgen)" "$copy"
  spctl --assess --verbose "$copy" 2>&1
  # This waits for an answer, which nobody gives.
  open "$copy" & asks=$!
  sleep 8
  picture first-time
  kill $asks
  pkill -x files-explorer
  exit $failed
}

# Other scripts only borrow what is above.
if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
