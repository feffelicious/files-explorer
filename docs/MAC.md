# The Mac version: an experiment

The [spec](SPEC.md) plans for Windows only. This is a trial of how far the same app gets on a Mac. It lives on the branch `claude/mac-experiment`, and is not part of any release.

## What works

- Start page with the volumes that Finder shows, with their names, sizes and free space
- Scanning a volume or a folder, with all sizes as `du` has them
- Map, tree, largest files, file types, search and filters, as on Windows
- Open, show in Finder, copy path, get info, and move to the Trash
- Keys, words and font as on a Mac. Sizes are decimal, as in Finder, and that can be changed
- Changes on the disk show up by themselves, and what is deleted stays visible, crossed out
- Saving as CSV
- One app for Apple and Intel processors. It was used on macOS 26 on Apple processors and on macOS 15 on Intel. It is built for macOS 11 and later, but nobody has tried the older ones

## What does not work

| | Why | What it would take |
| --- | --- | --- |
| Opening at once the next time | Not built | The stored index works on any system. Live changes come from FSEvents, which can also tell what has changed since an earlier time, if the app keeps the last event number of the volume |
| Changes over time | The view is hidden. It compares what was kept once a day | Comes nearly for free with the one above |
| Clean up | The view is hidden. Its rules only know places on Windows | A second list of rules: `~/Library/Caches`, `DerivedData` and simulators of Xcode, Homebrew, old installers, backups of phones. Those for projects (`node_modules`, `target`) work on any system |
| Updates | The app never goes online | Replacing an app is simple, but macOS asks about an app without a signature after each update. So this only makes sense after signing |
| Signing and notarising | Left out on purpose | An account at Apple, 99 US dollars a year. Until then the user has to allow each version in System Settings, and to give Full Disk Access again |

## Decisions

- **The disk is two volumes that macOS shows as one.** The system is on one that cannot be written to, everything else on `/System/Volumes/Data`, and folders such as `/Users` lead from the first to the second. The scan starts at `/`, enters the second volume as well, and leaves out what `/usr/share/firmlinks` says is shown elsewhere. No other volume is entered, nor is any link followed.
- **Files with several names count once.** macOS gives both volumes the same device number and never uses a file number twice in the two.
- **Folders are asked for as a whole** with `getattrlistbulk`, which gives names, sizes and dates in one call. Measured below.
- **Copies made in Finder count in full.** They share their space with the original until one of the two changes (APFS clones), as in `du` and Finder. So the sum can be larger than what is in use, and deleting one of them may free less than the app says.
- **Files that are only in iCloud** take up nothing. The scan never makes macOS fetch them, nor looks into folders that are only there.
- **What is missing is said.** Without Full Disk Access, macOS keeps folders such as `~/Library/Mail` closed, and asks the user about others such as Documents. The app says how many folders stayed closed, how much is missing, and how to change that. macOS has no way to ask whether it has that access, so the app tries to open a file that takes it.
- **Changes come from FSEvents**, and the folders they are in are listed again, as in the Windows version without administrator rights (`crates/volume/src/watch.rs`). macOS may tell of a folder that moved before it tells what happened inside it earlier, by the old path. So all of a folder is read again when it has moved. If macOS lost track, everything is.
- **Every file has the number that macOS gives it.** That way it is recognised after a move, and counts once when it gets a second name later.
- **Files that programs keep open**, such as logs and databases, show their new size when they are closed. macOS does not tell earlier. On exFAT it does not tell when only a date changes. While a file is written, macOS seems to set aside more than it needs, and to take the rest back later without telling. So a new file can show a little too much on disk until the next scan: 317 MB for one of 315 MB. Network disks are not followed.
- **Files with several names.** On a Mac, all names tell the same about a file, so what was seen last is true, also if a date is set back. If one name is deleted, the folders with the others are looked at too, as macOS only told of the name that was used.
- **In use is more than all files.** Other volumes in the same space hold memory and what the Mac needs to start. The status bar leaves them out of "not accounted for" and names them in the explanation.
- **Free space is what is really free.** Finder also counts what macOS would delete if it ran out of space, so it can show more.
- **Only the Trash.** The app uses `trashItemAtURL`, which never deletes. If a disk has no Trash, or macOS refuses, the thing stays and the app says why. Tested with real files in `crates/shell/tests/mac.rs`.
- **When the Trash is emptied.** Without Full Disk Access, the app may not look into the Trash, so macOS does not tell it what goes away there. It remembers the number of each thing it has moved, and asks every 2 seconds whether that number still exists. If not, the thing is no longer counted as something in the Trash. On other disks, the Trash is in a folder that cannot be listed, and the same works there if the disk is asked by number. If macOS refuses to answer, the thing stays counted.
- **What must stay** is in `crates/shell/src/protect/mac.rs`: macOS itself, the folders that every user has, and single parts of a photo library or of a program, as one piece less can damage all of it.
- **Get info** is a service that Finder offers to other programs. That way, the app needs no permission to control Finder.
- **No administrator rights.** A few folders can only be read with them. They belong to macOS, and are counted as closed.

What is for the Mac only is in files of its own: `crates/*/src/mac*`, `crates/shell/src/protect/mac.rs`, `mac/` and `.github/workflows/mac.yml`. `crates/app/src/words.rs` has the words that differ. The rest of the app does not know which system it is on, apart from a few places marked with `target_os = "macos"`.

## Measured

On 2026-12-31, on GitHub's Macs: virtual ones with an M1 and macOS 26.7, whose disks are slow and shared. A MacBook Air with an M2 and macOS 26.7 read its whole disk, 2.96 million files and folders, in 24.1 s.

| | Found | `du` |
| --- | --- | --- |
| `/Applications`, 747,200 files | 35.41 GB | 35.41 GB |
| `/Library` | 42.43 GB | 42.43 GB |
| `/usr` | 2.52 GB | 2.52 GB |
| `/opt` | 6.89 GB | 6.89 GB |
| A user's folder | 31.62 GB | 31.62 GB |

The whole disk, read as an administrator, came to 229.94 GB, where macOS says that its two volumes take up 231.02 GB. That is 0.5% less.

Time for `/Applications`, with 934,000 files and folders, on 3 to 5 cores:

| Threads | A folder at once | File by file |
| --- | --- | --- |
| 1 | 16.3 s | 33.6 s |
| 2 | 16.2 s | 18.0 s |
| 4 | 10.8 s | 17.9 s |
| 8 | 7.6 s | 12.7 s |
| 12 | 7.0 s | 11.8 s |

So folders are read at once, and by two threads for each core, but at least 12 and at most 24. The times differ a lot from run to run. In the app, the whole disk with 2.5 million files and folders took 34 s, and 45 s with one thread for each core.

## What to do next

1. **Clean up.** The view is there, so this is a list of rules and tests for them. Each rule has to be right, as people delete what it names.
2. **Opening at once**, and **Changes** with it.
3. **Updates**, only if the app is signed one day.

## Opening it

The app is not signed with an account at Apple, so macOS stops it the first time. On macOS 15, 26 and 27: try to open it, click Done, and then choose Open Anyway in System Settings, under Privacy & Security. The button is there for about an hour. On macOS 14 and older: Control-click the app and choose Open. From [Apple's guide](https://support.apple.com/guide/mac-help/mh40616/mac) and other pages, read on 2026-12-31. `mac/look.sh` marks a copy as a download and takes a picture of the warning, which on macOS 26.7 has the buttons Move to Trash and Done. The steps after that were not tried.

## Trying it on GitHub

Nobody has a Mac at hand here, so everything runs on GitHub's: `mac.yml` builds the app, compares sizes with `du`, moves files to the Trash, and uses the app with keys and mouse. It writes pictures into the log, as text: paste it after `data:image/jpeg;base64,`. `mac/build.sh` makes the app on any Mac with Rust and the command line tools of Xcode.
