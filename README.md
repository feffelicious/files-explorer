# Files Explorer

A fast disk space overview for Windows. Working name, early days: see the [spec](docs/SPEC.md).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/pictures/dark.png">
  <img src="docs/pictures/light.png" alt="The window of Files Explorer: a folder tree on the left, a treemap coloured by type of file in the middle, and a summary of the drive on the right. The drive is made up.">
</picture>

It shows what takes up space on a drive or in a folder: as a treemap, as a folder tree, as lists of the largest files and of file types, and as a summary. It also shows what has changed since an earlier time, and what is probably safe to remove. NTFS drives stay up to date while they are on the screen, and open at once the next time. Files can be opened, shown in Explorer and moved to the Recycle Bin.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/pictures/changes-dark.png">
  <img width="49%" src="docs/pictures/changes-light.png" alt="The view Changes: how much less the drive takes up than on 22 December, a line with its size since July, and a list of what is deleted, new, moved and larger.">
</picture>
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/pictures/clean-up-dark.png">
  <img width="49%" src="docs/pictures/clean-up-light.png" alt="The view Clean up: how much is probably safe to remove, and groups such as temporary files, caches and build output, each with a sentence on what it is.">
</picture>

## Using it

Get it from the [releases](https://github.com/feffelicious/files-explorer/releases):

- The file ending in `setup.exe` is an installer. It puts the program into Program Files and the Start menu. Removing it also deletes its settings and the lists of files it keeps.
- The one ending in `portable.zip` is the program alone, which needs no installation.

Neither is signed yet, so Windows may warn about them. To start one anyway, choose **More info** and then **Run anyway**. What is new is in the [list of changes](CHANGELOG.md).

To build them yourself, use [Rust](https://rustup.rs) with `cargo build --release`, and then `installer/build.ps1` with [Inno Setup](https://jrsoftware.org/isinfo.php). The newest version that is not released yet is in the newest [CI run](https://github.com/feffelicious/files-explorer/actions/workflows/ci.yml), for whoever is signed in to GitHub.

Choose a drive, choose a folder, or drop a folder on the window.

- **For NTFS drives, Windows asks for administrator rights**, once each time you start the program. With them the whole drive is read in seconds. If you say no, it is read folder by folder: slower, and without protected folders.
- Only a small helper gets those rights. It can do nothing but read which files there are and which of them change, and it ends with the program. It changes nothing on the drive.
- **What changes shows up by itself**, usually within a second. The status bar says "Live". Only network drives need F5 for that.
- **What is deleted meanwhile stays in its place, crossed out**, until you scan again. It no longer counts towards any total.
- **The next time, the drive opens as it was**, and catches up with what has changed. For that the program keeps a list of all files in `%LOCALAPPDATA%\Files Explorer`, about 20 bytes for each. **Remember drives** in the settings turns that off and deletes it.
- **Changes shows what has grown or shrunk since an earlier time**, for example since last week, and which files and folders made the difference. For that the program keeps once a day how large everything was, without what is smaller than 1 MB. That takes a few MB each, and there are never more than 30. It works for whole NTFS drives that are read with administrator rights.
- **Clean up lists what is probably safe to remove**, and says what each kind is and what happens without it: temporary files, caches, crash reports, `node_modules` and build output of projects, old installers and more. Nothing goes until you select it and move it to the Recycle Bin. What only Windows can remove, such as the version before an upgrade, is listed too, with a button that opens its storage settings.
- Double-click a folder or turn the mouse wheel to zoom in. Backspace, the mouse back button or the wheel go out again.
- Click a file type or age on the right to pick it out in the treemap.
- Click a column's name in the folder tree to sort by it. More columns appear when you make that part wider.
- F5 scans again and keeps your place.
- Ctrl+comma opens the settings: light or dark colours, sizes as in Explorer or decimal, and what the program keeps and asks for.
- **When there is a newer version, a button at the top says so.** If you used the installer, one click fetches it, installs it and opens the program again. The portable one leads you to its page instead. For that the program asks GitHub for the list of releases when it starts, and once a day while it stays open. GitHub sees the address of your internet connection and which version you have. The program goes online for nothing else, and you can turn it off in the settings.
- **More** has a smoothness test that moves things around for 16 seconds and times every frame.

`files-explorer.exe --made-up` shows drives that do not exist, for trying it out. `files-explorer.exe --busy` shows one where files come and go all the time.

### Opening and deleting

Right-click a file or folder anywhere, or use the keys. Ctrl+click selects several, and Shift+click everything in between in the tree and the lists.

| Key | What it does |
| --- | --- |
| Enter | Opens a file, or looks inside a folder |
| Ctrl+E | Shows it in Explorer |
| Ctrl+C | Copies the path |
| Alt+Enter | Shows the properties, as in Explorer |
| Delete | Moves it to the Recycle Bin |

Before anything is moved to the Recycle Bin, you see what it is and how much space that frees. **Nothing is ever deleted for good.** If something cannot go to the Recycle Bin, it stays where it is and you are told why: it is too large, it is on a network drive, it is open in another program, it needs administrator rights, or Windows needs it. The space is free once you empty the Recycle Bin.

### With the keyboard

Everything works without a mouse, and with screen readers such as Narrator. The app also follows the contrast themes of Windows.

| Key | What it does |
| --- | --- |
| Tab | Goes to the next button or list |
| F6 | Goes straight to the next list, Shift+F6 to the one before |
| Arrow keys, Home, End, Page up, Page down | Go from row to row. Left and right close and open folders |
| Shift and those | Select everything in between |
| Ctrl and those, then Ctrl+Space | Select separate files |
| Menu key or Shift+F10 | Opens the menu for what is selected |
| Backspace | Goes out to the folder above |
| Left and right, on the edge between two parts of the window | Move that edge |

### Searching

Ctrl+F goes to the search box, Escape clears it. Everything on screen then shows only what matches, with sizes to go with it. **Filter** has the most common ones to click.

| Type | To find |
| --- | --- |
| `holiday` | Files with this in their name, or in the name of a folder they are in |
| `"my holiday"` | The same with a space in it |
| `*.tmp`, `img_??.jpg` | Names that look like this. `*` is anything, `?` one character |
| `ext:mp4,mkv` | File extensions |
| `type:video` | Also `picture`, `document`, `archive`, `program`, `game` and `other` |
| `size:>1GB`, `size:10MB..50MB` | Size on disk |
| `modified:<2024`, `modified:2025-03` | When it was last changed: a year, month or day |
| `path:users\anna` | A part of the whole path |
| `-ext:dll` | Everything but this. Works with all of the above |

Several of them together find what matches all.

## Saving a table

**Save as CSV** in the menu **More**, or Ctrl+S, saves the open folder with everything in it for Excel or a script. After a search, that is only what it found. The columns are those of WizTree. Between them is what Windows has set as the list separator, as Excel expects.

It also works without opening a window, for example every night. This looks for everything above 100 MB:

```
$app = "C:\Program Files\Files Explorer\files-explorer.exe"
Start-Process $app 'C: --find size:>100MB --csv D:\large.csv' -Wait
```

`--find` takes the same as the search box, and can be left out. The exit code is 0 if the file was saved and 1 if not. Here there are always commas between the columns. For a whole NTFS drive Windows asks for administrator rights, unless you start it with them, or turn that off in the settings.

## Running the benchmark

`fxbench` is a command-line tool that measures how fast an NTFS drive can be scanned. Get `fxbench.exe` from the same place (artifact `fxbench-windows-x64`).

Close programs that use the disk heavily, then open Terminal **as administrator** and run:

```
.\fxbench.exe C: --wiztree "C:\Program Files\WizTree\WizTree64.exe"
```

Leave out `--wiztree` if it is not installed. It takes one to three minutes, prints a report and writes `fxbench-C.json`.

To compare scans without administrator rights, which list every folder instead, open a normal Terminal and run:

```
.\fxbench.exe walk C:\ --wiztree "C:\Program Files\WizTree\WizTree64.exe"
```

- The drive is opened for reading only. The only files written are the report and WizTree's empty export, which is deleted afterwards.
- The report contains timings, counts, and the names of the Windows version, processor and disk model. It contains no file names.

### Reading the report

| Line | Meaning |
| --- | --- |
| Disk floor | Time to read the MFT from disk without parsing it. The raw scan cannot be faster |
| raw MFT | Our own reading and parsing, up to a finished folder tree with sizes |
| Windows call | The same result through `FSCTL_QUERY_FILE_LAYOUT`, where Windows does the parsing. It can beat the disk floor when Windows already has the MFT in memory |
| first | The first run of each method, before repeated runs have warmed up any caches |
| Whole programs | Launch to exit for our scan and for WizTree, measured the same way |
| Passing the results | From the helper with administrator rights to the app, which adds this in part, as it happens while reading |
| Not accounted for | Space Windows reports as used that the scan did not find |

## Tests

`cargo test` covers the parsers. `tests/ntfs-image.sh` and `tests/fragmented-mft.sh` compare the scanner with ntfs-3g on real NTFS images; they need Linux and root.

## Licence

[MIT](LICENSE)
