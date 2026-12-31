# Files Explorer: product and technical spec

Status: draft 2, 2026-12-29. "Files Explorer" is a working name.

## 1. Goal

A Windows app that shows where the space on a disk (or in one folder) has gone. It should scan at least as fast as WizTree, then stay correct without rescanning, and present the result more clearly.

Three things define success:

1. **Scan speed.** Never slower than the current WizTree release on the same machine and volume.
2. **No second scan.** Once a drive is indexed, the picture follows changes live. Reopening the app catches up from the change journal instead of starting over.
3. **Overview.** Someone who opens the app on a full drive can name the main causes within about 10 seconds, without expanding a tree.

### Decisions made

| Topic | Decision |
| --- | --- |
| Platform | Windows only |
| Stack | Rust, with a GPU-drawn UI (egui on wgpu) |
| v1 focus | Fast scan, modern overview, live updates |
| File actions in v1 | Open, reveal, copy path, move to Recycle Bin. No permanent delete |
| Moved to v2 | Changes over time (snapshots, compare; built, see 5.7) and cleanup guidance (built, see 5.8) |
| Licence | Open source, MIT |
| Reference machine | The owner's Windows 11 PC with NVMe SSDs |
| Admin prompt | One per app session is acceptable. No background service in v1 |
| Updates | The app looks for new releases by itself and can install them. No other network access |

## 2. Where this sits among existing tools

| Tool | Relevant facts | What it means for us |
| --- | --- | --- |
| WizTree 4.34 (Nov 2026) | Reads the NTFS Master File Table (MFT) directly when run as administrator. Slower path without admin, and for network and non-NTFS drives. Free for personal use, paid for commercial use. | The speed baseline. |
| WinDirStat 2.x | Has had an MFT scan since 2.5, plus dark mode, treemap, sunburst, flame graph and a file watcher. GPLv3. | MFT scanning alone is no longer a differentiator. Its code cannot be copied into an MIT project. |
| eDirStat 2.2 (Sep 2026) | Rust, egui, MFT scan, treemap, snapshots, MIT. Its author claims up to 2.5x WizTree 4.31, measured with primed caches. Its README mentions no live updating or journal use. | The closest match to this project. Use it as a second benchmark baseline. |

The gap is an index that is **always current**, combined with a clearer overview. If that stops being important, contributing to eDirStat would be less work than building this.

## 3. Scope

### v1

- Scan whole NTFS drives through the MFT.
- Scan folders, non-NTFS drives (ReFS/Dev Drive, exFAT, FAT32) and network shares through a parallel directory walk.
- Overview screen, folder tree, treemap, largest files, file types, search and filters.
- Live updates while open, and catch-up on reopen.
- Open, reveal in Explorer, copy path, move to Recycle Bin.

### v2

- **Changes over time:** how a drive looked is kept once a day, and compared with how it is now: "what grew since last week" (5.7). Built.
- **Tables:** what is shown can be saved as CSV, also from the command line without a window (U32). Built.
- **Cleanup guidance:** recognise caches, temp files, old installers, `node_modules`, build output, and say what is probably safe to remove (5.8). Built.
- Candidates, not committed: background service (no admin prompt per launch, index stays current while the app is closed).

### Not planned

macOS and Linux, duplicate finding, move/rename/copy, permanent delete, file recovery, cloud storage APIs, telemetry.

## 4. How fast can it be?

An MFT scan reads one record per file, usually 1 KB (4 KB on some disks). Reading that from disk sets a floor:

| Files | MFT size | NVMe, 3 GB/s | SATA SSD, 0.5 GB/s | Hard disk, 0.15 GB/s |
| --- | --- | --- | --- | --- |
| 1 million | 0.95 GiB | 0.34 s | 2.0 s | 6.8 s |
| 3 million | 2.9 GiB | 1.0 s | 6.1 s | 20 s |
| 10 million | 9.5 GiB | 3.4 s | 20 s | 68 s |

Windows may already hold part of the MFT in memory. A scan that goes through Windows (`FSCTL_QUERY_FILE_LAYOUT`) can then beat this floor, which a raw read cannot. The first test on a live drive showed exactly that: on a slow virtual disk (0.25 GB/s, 1.4M files) the raw scan took 5.9 s and the Windows call 2.6 s, with caches warm. Measurements on the reference machine decide which method v1 uses, or when to use which.

Consequences:

- On SATA and hard disks every scanner that reads the raw MFT ends up close to the floor. A large win over WizTree is only possible on fast NVMe drives, where parsing becomes the bottleneck.
- The reference machine has NVMe drives, so parsing speed is where the engineering effort goes. SATA and hard disks must work well but are not tuned for in v1.
- The way to be dramatically faster is **not to read the MFT again**. That is why the saved index and journal catch-up (section 6.4) belong in v1.

### Performance targets

Provisional until milestone M0 has measured them on real hardware. Scan times run from "scan" being pressed, with the helper already running, to a complete overview.

| ID | Measure | Target |
| --- | --- | --- |
| P1 | Any MFT scan, compared with current WizTree on the same volume | Not slower. Aim for 1.5x on NVMe |
| P2 | 1M files, NVMe | ≤ 1.0 s |
| P3 | 3M files, NVMe | ≤ 2.5 s |
| P4 | 1M files, SATA SSD | ≤ 2.6 s. Goal only, no reference hardware |
| P5 | Reopen with a saved index, 1M files | Overview ≤ 0.3 s, caught up ≤ 1 s after 50,000 changed files |
| P6 | Directory walk, compared with WizTree without admin | Not slower |
| P7 | Live change visible after a file is closed | ≤ 1 s |
| P8 | Scrolling, zooming and resizing with 3M files | 99% of frames ≤ 16.7 ms |
| P9 | Search as you type, 1M files | ≤ 50 ms per keystroke |
| P10 | Memory | ≤ 100 bytes per file, names included, plus 150 MB |
| P11 | Launch to visible window | ≤ 0.3 s |

## 5. What the user sees

### 5.1 Choosing what to scan

- **U1** The start screen lists drives with name, file system, used/free bar, what they hold by type, and when they were last looked at. A folder can be picked, dropped on the window, or passed as an argument.
- **U2** Opening an NTFS drive asks for administrator approval, once per app session. If there is a stored index, the app shows it at once and does not wait for the answer. If the user declines, it stays on the screen with its age, and an offer to ask again. If there is none, the app says the scan will be slower and may miss protected folders, then uses the directory walk.
- **U3** Scanning a folder never asks for admin. If its drive is already indexed, opening the folder is a zoom, not a scan. Otherwise the walk starts, with an offer to scan the whole drive instead.
- **U4** Progress shows files found, bytes accounted for and elapsed time. Scans can be cancelled at any time. Walks show partial results as they arrive; MFT scans show progress and then the finished result.

### 5.2 Main window

```
┌───────────────────────────────────────────────────────────────────────────┐
│ C:  ›  (all folders)                  [ search or filter                ] │
├──────────────────────────┬────────────────────────────────┬───────────────┤
│ Folder tree              │ Treemap                        │ Summary       │
│                          │                                │               │
│ Users      312 GB ██████ │ ┌───────────────┬────────────┐ │ 812 GB used   │
│  Anna      298 GB █████  │ │ Users         │ Games      │ │ 118 GB free   │
│   Videos   141 GB ██     │ │ ┌──────┬────┐ │ ┌────┬───┐ │ │               │
│   AppData   84 GB █      │ │ │Videos│App…│ │ │    │   │ │ │ Top folders   │
│ Games      287 GB █████  │ │ └──────┴────┘ │ └────┴───┘ │ │ File types    │
│ Program …   96 GB ██     │ ├───────────────┴──┬─────────┤ │ Largest files │
│ Windows     41 GB █      │ │ Program Files    │ Windows │ │               │
│                          │ └──────────────────┴─────────┘ │               │
├──────────────────────────┴────────────────────────────────┴───────────────┤
│ ● Live   1,204,332 files   Scanned in 0.9 s   Not accounted for: 0.4 GB   │
└───────────────────────────────────────────────────────────────────────────┘
```

- **U5** All panes share one location, one selection and one filter. Selecting in any pane highlights it in the others.
- **U6 Summary** answers "what is using my space" for the current location: used and free, top folders, space per file type, largest files, and the Recycle Bin's size.
- **U7 Top folders** skips folders that only pass through to one big child. `Users › Anna › Videos` is listed rather than three rows that say the same thing.
- **U8 Folder tree** columns: name, size on disk, share of parent, file size, files, folders, modified. Sortable, and only visible rows are laid out.
- **U9 Largest files** and **File types** are also available as full-size views.

### 5.3 Treemap

- **U10** Nested squarified layout with folder headers, so the hierarchy can be read without hovering. Header text is larger for larger folders, as on a map. Folders that hold nothing but one other folder share its header (`Users › Anna`).
- **U11** Double-click zooms in with a short animation. Breadcrumbs, Backspace and the mouse back button go out again. The mouse wheel goes one level in or out.
- **U12** Items too small to draw are merged into one marked "smaller items" block with its total. Nothing disappears silently.
- **U13** Colour by file type (default), age or folder. The palette must work with common colour vision deficiencies, in light and dark themes. Any two colours can touch, which limits it to six types plus grey for the rest. On the first real drive, half the space ended up grey, because games use their own file extensions, so for file types that are not known, the folder decides: `steamapps` and other game libraries, `Program Files` and `Windows`, and folders such as `node_modules`. Clicking a type or age in the summary fades everything else.
- **U14** Live updates change sizes in place but keep the arrangement. Every folder is judged by itself: its contents are arranged anew only when blocks worth more than a quarter of its area have changed places in size, or when it has grown or shrunk by half. What is new joins the last row. The picture then fades over instead of jumping. Blocks follow about twice a second, the folder tree and the summary once, the lists every two seconds, and each of them at once if something it shows is gone, so that nobody clicks on it. The row under the pointer stays under the pointer. With colours by folder, each folder keeps its colour for as long as it is there.
- **U27** What is deleted while it is on the screen stays in its place in every pane, crossed out and without colour, and says whether it was deleted or is in the Recycle Bin. It counts for nothing. A folder takes its contents along and leaves one block. A scan that the user asks for and a reopened drive start without them. When a drive has to be read again by itself (6.4), they stay, and what has gone in the meantime is marked as well. Programs create and delete small files all the time, so files below 10 MB that came after the scan leave nothing behind, and of the rest the 20,000 largest are kept. The others still count in the block that their folder leaves behind when it is deleted as well.

### 5.4 Search and filters

- **U15** One box that takes plain text plus `ext:`, `type:`, `size:`, `modified:` and `path:`, for example `type:video size:>1GB modified:<2025-01-01`. Common filters are also clickable.
  Plain text looks in the names of files and of the folders they are in, `*` and `?` stand for other characters, quotation marks allow spaces, and `-` in front excludes. Everything has to match. The README has the full list.
- **U16** A filter applies to every pane, and sizes and totals are recalculated for the matches.

### 5.5 File actions

- **U17** Open, reveal in Explorer, copy path, Explorer's Properties dialog, move to Recycle Bin. They are in a menu on right-click and have the same keys as in Explorer where there are any. Multi-select works in the tree, the lists and the treemap.
- **U18** The delete confirmation shows item count, total size and **space actually freed**. That can be less than the total size, for example when a file has other hard links.
- **U19** If Windows cannot recycle an item (too large for the bin, network or some removable drives), the app **refuses and explains**. It never falls back to permanent deletion. Windows itself does fall back: it deletes for good, without a word, what is larger than the Recycle Bin may get, even when told to use it. So the app reads the limit and the policies for the drive from the registry first, and stays 2% below. Files whose path has 260 characters or more are refused as well, since they arrive in the Recycle Bin but cannot be restored from there. A folder with such files inside is no problem.
- **U28** Before anything is moved, the app checks that the path still leads to the same file record as in the index. If something else is there by now, it is left alone.
- **U20** Afterwards the app states that space is freed only when the Recycle Bin is emptied, with a button that opens the bin. The question before names what the selected items free. The message after it names all that is in the bin, as emptying it frees everything. If the bin is not among what was read, it only names what was moved.
- **U21** Delete is disabled, with a reason, for drive roots, the Windows and Program Files folders themselves, everything under Windows, `System Volume Information`, and the page and hibernation files. Also for the folders of the user and of programs that everything else is in, such as `Users`, `ProgramData` and `AppData\Local`. What is inside those can be deleted.
- **U22** The app does not delete with administrator rights. Items that need them are reported and can be revealed in Explorer.

### 5.6 General

- **U23** Light, dark and high contrast, following Windows by default. A contrast theme of Windows goes before the colour setting of the app, as in other programs. Windows defines only a few colours for those, so the others are mixed from them until text keeps a contrast of 7:1 on every background, and each colour in the treemap 3:1 to what is behind it. Whatever has a background gets an edge as well. Correct at mixed DPI across monitors.
- **U24** Everything works from the keyboard. The tree and lists are exposed to screen readers. The treemap itself is not readable that way, so the tree must contain everything the treemap shows.
- **U30** A list is one stop for the Tab key, and the arrow keys go from row to row. F6 goes straight to the next list, and Shift+F6 back. As long as nothing has the keyboard, the arrow keys are for the tree, or for the largest files when those are shown. An outline shows where the keyboard is, but only when it was used last, and not the mouse. What pointing at something explains shows as well when the keyboard gets there. When a menu or a dialog closes, the keyboard is back where it was.
- **U25** Units match Explorer by default (1 GB = 1024³ bytes) so numbers can be compared. Decimal SI units are a setting. A search for `size:>1GB` then means the decimal one as well.
- **U29** The settings are a page of their own, opened from the menu or with Ctrl+comma: colours as in Windows, light or dark; units (U25); remembering drives (6.4); whether to ask for administrator rights, for those who cannot give them; and whether to look for newer versions (U31). What changes at once needs no button to save it. They are kept as readable text in `%LOCALAPPDATA%\Files Explorer\settings.txt`, and what the app does not understand there counts as not set. Something only becomes a setting if people need it different ways, not because we could not decide.
- **U31** The app looks for a newer version a few seconds after it starts, and once a day while it stays open, or after an hour if that failed. If there is one, a button next to the menu says so, in every view, and nothing else gets in the way. One click fetches the installer, shows how far that is, and starts it. Windows then asks for administrator rights, the app closes, and the new version opens and says that it is one. If anything goes wrong, the old version stays and says why. If looking fails, only the settings say so, as being offline is no problem worth a message. A copy that was not installed cannot replace itself, so there the button leads to the page of the release. The settings also have a button to look now, and one for what is new.
- **U32** What is shown can be saved as a table: the open folder with everything in it, or what the search finds there. The columns are WizTree's, so that what reads its files reads these too. In the app the list separator of Windows goes between them, as Excel only then splits them, and a script gets commas everywhere. The file is written in the background under another name and then replaces an older one. Three million rows take 3 s. The app says so when Excel cannot open all of them. From the command line, `--csv` does it without a window.
- **U26** v1 is in English, with UI text kept in one place so translation can follow.

### 5.7 Changes over time

- **U32** "Changes" stands next to the map and the lists. It says how much more or less the folder that is shown takes up than at an earlier time, and lists what made the difference, the largest first. At first that is the time closest to a week ago. A list has the others.
- **U33** The list goes down to what explains a change: to the file in a folder that grew, or the few files, but to the folder if many things in it did. A last line says what the smaller changes add up to, so that everything together is always the whole difference.
- **U34** Each row has the size then and now, and a bar to the right for more and to the left for less. Instead of a size it can say that something is new, deleted or moved. Something that was renamed or moved to another folder is recognised, and both rows say where it was or is.
- **U35** A line shows how large the folder was at each of these times. The part since the chosen one stands out. A click on it chooses another time.
- **U36** The summary has the same difference in one line, in every view, which leads to the list.
- **U37** What takes up less than 1 MB is not kept. If something was not there at the earlier time, the app says that it was not there or smaller than that.
- **U38** Dates and times are those of the time zone of the PC, as in Explorer.

A search does not go together with this, as only names and sizes of the larger things are known of the past. The view says so, with a button that clears the search. Folders and drives that are read folder by folder have no past yet.

### 5.8 Cleaning up

- **U39** "Clean up" lists what could go, in groups with a sentence on what each one is and what happens without it. It is up to the user to select and move things to the Recycle Bin, as everywhere else in the app (5.5). The app never removes anything by itself, and there is no button that takes everything at once.
- **U40** The groups are in four levels. Only the first two count as "probably safe to remove":

  | Level | Groups |
  |---|---|
  | Safe to remove: programs do without them, or make them again | Temporary files that have not changed for a week, caches of browsers and apps, graphics caches, crash reports |
  | You can get these back: that takes a command or a download | Downloads of developer tools (npm, pip, Cargo, NuGet and others), packages in projects (`node_modules`, `venv`), build output |
  | Only you can tell | Installers and disk images in the downloads that have not changed for 30 days, backups of iPhones and iPads |
  | Windows has to remove these | The version of Windows before this one, files of Windows Update, temporary files and crash reports of Windows, the Recycle Bin. A button opens the storage settings of Windows |

- **U41** If in doubt, something is left out. A place counts only if it is known for one use, or if what is in it gives it away. `Cache` is a cache only with `Cache_Data` in it. `node_modules` counts only next to a `package.json`, together with a lock file or in a Git repository, and not in programs, games or extensions of editors, which come with such folders as well. A Python environment counts only if the project says which packages belong in it, as nothing else could bring them back. `target` needs a `Cargo.toml` or `pom.xml` next to it, and so on. All of this is in `crates/app/src/cleanup/rules.rs`.
- **U42** For packages and build output, the date is when the rest of the project last changed. That tells which projects are not in use any more.
- **U43** Selecting a group selects all of it. Where a file in use would keep a whole folder from being moved, as in graphics caches, the files are listed one by one. Things below 1 MB are left out.
- **U44** On the drive with the user's own folder, those of other users are left out, as they are not theirs to remove.
- **U45** The summary says how much is probably safe to remove, if it is 1 GB or more. That leads to the list.

Looking for all of this takes about 90 ms for 3 million files, in the background.

## 6. How it works

### 6.1 Processes

```
┌──────────────────────────┐  named pipe: commands    ┌──────────────────────────┐
│ App (normal rights)      │ ───────────────────────► │ Helper (administrator)   │
│ UI, index, search,       │                          │ reads MFT and journal    │
│ stored index, actions    │ ◄─────────────────────── │                          │
└──────────────────────────┘  another pipe: results   └──────────────────────────┘
```

The app itself runs **without** administrator rights. The same `.exe` starts a second copy of itself as an elevated helper when an MFT scan is needed. Reasons:

- Files opened from an elevated app would themselves run as administrator.
- Drag and drop from Explorer into an elevated window is blocked by Windows.
- GPU drivers, fonts and UI code stay out of the privileged process.

Rules for the helper:

- **S1** Exactly four commands: scan volume, follow journal from position, next changes, stop. Asking for the next changes is what keeps the helper from running ahead of the app. It opens volumes for reading only and never changes, deletes, opens or runs files. A fifth one, to enable a journal, may follow, and would only be used after the user has agreed.
- **S2** Raw MFT records never leave the helper, because small files keep their *contents* inside the record. Only names, sizes, dates, attributes and IDs are passed on.
- **S3** The pipes have random names and are restricted to the user who started the app. Each side checks that the other is the process it expects, and that both run the same program file. The helper exits when the app does.
- **S4** It treats everything read from disk as hostile. A crafted USB stick must not be able to crash or take over an elevated process. The parser contains no `unsafe` code and is fuzzed.

Results go through a second pipe and not through shared memory: passing on 1.4 million files and folders takes about 50 ms, partly while still reading, so there is little to gain from the extra care that shared memory with a privileged process needs.

One known limit: if a *different* account approves the administrator prompt, the check of the program file may fail. The app then reads folder by folder.

### 6.2 MFT scan

1. Read volume geometry and the MFT's location on disk.
2. Note the journal's current position **before** reading anything (used in step 7).
3. Read the MFT's allocation bitmap and skip long unused stretches.
4. Read in large chunks, bypassing the Windows file cache: eight reads of 1 MiB at a time on SSDs, one of 4 MiB after the other on hard disks.
5. Parse chunks in parallel on all cores. Verify each record's integrity markers. Records caught mid-write are read again a moment later.
6. Merge files whose metadata spans several records, link children to parents, then sum sizes from the bottom up.
7. Replay the journal from slightly before the position in step 2. This picks up changes made during the scan, and recent ones not yet written to the MFT on disk.

Step 7 is what makes a scan of a drive in use consistent, and it is the same code as live updates.

**Own parser.** The scan is the product, and we need parallel, streaming, column-oriented output. The existing `ntfs-reader` and `ntfs` crates serve as independent checks in tests. M0 also measures `FSCTL_QUERY_FILE_LAYOUT`, a documented Windows call that returns names and stream sizes for a whole NTFS volume. If it is close to raw reading, it is the safer choice.

### 6.3 Directory walk

Used without admin rights, for folders, and for every file system other than NTFS.

- Worker threads list directories with large buffers, using calls that return size, allocated size and file ID together, so no file has to be opened.
- On NTFS the file ID holds the MFT record number. The walk therefore produces the same kind of records as an MFT scan and goes through the same code from there on, and hard links are recognised in both.
- Parallelism depends on the device: high for SSDs, one or two threads for hard disks, limited for network shares.
- Files that Windows itself has compressed ("compact") are listed as taking no space, so each of them is asked about separately. On an installation compressed as a whole that takes longer than the rest of the walk. If real PCs turn out to have many, the sizes of these files can follow after the overview is shown.
- Junctions, symbolic links and mount points are listed but not followed, so nothing is counted twice and loops cannot occur.
- Folders that cannot be read are marked, and counted in the status bar.
- ReFS, including Dev Drive, always uses the walk. It has no MFT, `FSCTL_QUERY_FILE_LAYOUT` does not support it, and journal records carry no file sizes.

### 6.4 Live updates and reopening

**While open, NTFS with the helper.** The helper follows the USN change journal. A journal record says *which* file changed and how, but not its new size, so the helper asks Windows for that file's record as it is now. Changes are grouped per file, sent in batches a few times per second, and folder totals are adjusted up the tree. The app applies them between two frames, for at most 4 ms each time.

Windows writes some things to the journal only when a file is closed. A log that a program keeps open shows its new size after that, or after the next scan. NTFS's own files are not in the journal at all.

The journal also says nothing when Windows writes a compressed or sparse file from memory to the disk, which is seconds after the file was closed, and is what decides how much space it takes. So the helper looks at such files once more after 15 seconds.

**While open, everything else.** For folders, other file systems, and drives without administrator rights, Windows tells the path of what has changed (`ReadDirectoryChangesW`), and nothing else about it. So the folder that it is in is listed again, and compared with what the index has. That gives the same as a new scan, and works on every local file system. How it goes:

- The app listens from before the first folder is read, so nothing is missed in between.
- It listens at the root of the drive and picks out what is in the scanned folder. Listening to the folder itself would keep the folders above it from being renamed.
- It waits 50 ms for more, and spends at most a fifth of the time on listing.
- A folder that is new in one place while the same one is gone in another has been moved, if the file system gives it the same number, and what is inside is kept. Otherwise everything in it is read.
- If more changes at once than Windows keeps in memory for the app (1 MB), it reads everything again once that is over.
- Servers do not tell everything that others change, so folders on network drives are not followed. The status bar says so.
- ReFS (Dev Drive) often does not tell when a folder is deleted, only what was in it. That the folder above has changed is told once someone opens it. So the folder above one that is not found any more is listed as well, and so is a folder whose date is another. An empty folder can still stay in the list until something else happens next to it.
- If a file has several names (hard links), only the name that was used has the right size and date in its folder. The app takes the latest it has seen. So it is right where a new scan on ReFS has old numbers, but it does not notice if the date of such a file is set back.

On GitHub's Windows machines, news of a closed file came after 0.12 s in the middle and 2 s at most, and after 7,000 to 9,000 changes and 20,000 new files there was no difference to a new scan on NTFS, exFAT and a folder on C:.

**Taking out a drive.** Windows does not let go of a USB drive while a program has anything open on it, and following keeps a folder or the drive itself open. So the app and the helper ask to be told beforehand, close it, and stop following. What was found stays on the screen.

**On reopen.** The app stores the index together with the journal's ID and position. The next time it shows the stored index at once, marked "catching up", and applies everything that happened since. Catching up needs the helper, and therefore the approval in U2. The index is stored after a scan, and again whenever the journal has grown by 8 MB. So closing the app takes no time, and there is little to catch up with. A new file replaces the old one only when it is complete.

A full rescan happens automatically, with a stated reason, while the stored index is on the screen, when:

- the journal has been recreated (different ID), or has already discarded the needed position. Windows usually keeps 32 MB of it, which was enough for several times the 50,000 files of P5,
- the space in use has drifted away from what the files add up to since the drive was kept, by more than 1% of it and for over 10 seconds. That happens when another operating system has written to it, which leaves nothing in the journal. It is only checked when a drive is reopened, until it fits once. Afterwards nothing can be missed, and while a large game is being deleted the two numbers are never from the same moment,
- the last full scan was over a week ago, to be safe. This too is only checked when a drive is reopened.

If the volume's serial number or size is another one, or the stored index is damaged or from an incompatible version, it is not used at all.

If a drive has no journal, the status bar says that changes cannot be followed. Offering to enable one is left for later, as Windows 11 keeps one on its own drive by itself.

**Earlier times.** Next to the stored index there is a smaller file for each earlier time, with everything that took up 1 MB or more. For a drive with 2.4 million files that is one twentieth of the entries and 3 MB. Keeping one takes about 50 ms in the background, reading it 6 ms and comparing 70 ms. One is made when a drive is opened again, of how it was in the end the last time, and one a day while it is open. The last one of each day stays for 8 days, then the first one of each week for 60 days, and then the first one of each 30 days until they are 400 days old. That is less than 30 in all. The two trees are compared by name, folder by folder. What is gone in one place and new in another is the same thing if NTFS has it under the same number, which also counts how often that number was used.

**Privacy.** The stored index lists file names from the whole drive, including other users' folders. It lives in the user's `%LOCALAPPDATA%`, readable only by that user, and administrators. "Remember drives" in the settings turns it off, which also deletes what is there, the earlier times as well. Drives that were not opened for half a year are forgotten.

### 6.5 Counting sizes correctly

The main number is **size on disk**, because that is what deleting frees. File size is shown next to it.

| Case | Rule |
| --- | --- |
| Hard links | Counted once. Charged to a link outside `Windows\WinSxS` if there is one, otherwise to the link whose folder has the lowest record number, and within one folder to the first by name, so the choice is stable between scans and during live updates. Other links show 0 and a badge |
| Compressed and sparse files | Space actually allocated |
| Windows "compact" compression | Size of the compressed stream |
| Alternate data streams | Added to their file |
| Very small files stored in the MFT | 0 on disk. The space belongs to `$MFT` |
| OneDrive and other online-only files | 0 on disk, with a cloud badge |
| NTFS system files | Shown in a "File system" group |

- **C1** The status bar compares the sum with what Windows reports as used, and shows the difference as "not accounted for". The gap is never hidden.
- **C2** For an MFT scan of an idle volume, that difference must be below 0.5%.
- **C3** Walk results can be less exact than MFT results. Windows does not always keep folder-listing sizes current for hard-linked files. The UI marks walk results as "estimated". Measured on a Windows Server drive with 1.2 million files: 0.3 GB too much and 0.02 GB too little, of 131 GB.

### 6.6 Index

- One array per field, with nodes addressed by 32-bit number, and names in one shared text block. That is roughly 50 bytes per file plus the name.
- Children are linked lists, so inserting and removing are cheap during live updates. Sorting happens per folder, when it is displayed.
- A live update says which records may have changed and what is in them now, not what happened to them. That makes it harmless to hear of something twice, or to read a file in a folder that is only heard of later. Such a file waits without a place until its folder arrives.
- A node keeps its number for as long as it stands for the same file, also when that is renamed or moved. Numbers of deleted files are used again, but only after everything on screen has been told.
- Names are stored so that invalid Unicode, which NTFS allows, survives unchanged.
- The stored index is the same arrays in a versioned, checksummed file, in blocks of 1 MB that are compressed and checked on their own, so that all cores work on them. It takes about 20 bytes per file. v2 snapshots can build on this format.

### 6.7 UI

- `eframe`/`egui` with the `wgpu` renderer. It repaints only on input, animation or new data, so an idle window uses no CPU.
- On Windows, the window is made as one that others can be seen through, although everything in it is painted. Otherwise G-Sync takes it for a game, and lets the screen follow it, even when it is set to full screen only. As the app draws only when something changes, the refresh rate then goes up and down, and an OLED screen flickers. This way Windows puts the whole screen together by itself, at a steady rate. On the reference machine, with an OLED screen and G-Sync, that ended the flicker.
- The treemap is a custom GPU-drawn widget. Layout stops at blocks smaller than a few pixels, so its cost depends on window size and not on file count.
- Screen reader support comes through AccessKit, which egui includes. A list has the focus as a whole and names its current row as the active one, so rows that are out of view do not have to exist. Only rows in view are exposed. On GitHub's Windows machines a script uses the app with the keyboard only, and asks Windows after each key what a screen reader is told. Tab has to reach everything that can be used, and nothing may be without a name.
- egui does not look like a native Windows app, and tidy typography takes work. The prototype (`crates/app`) was tried on the reference machine and egui was accepted.
- Measured in the prototype with 3 million files on a 4-core cloud machine without a graphics card: arranging a 3000 × 2000 pixel treemap takes 2 to 8 ms, and an idle window uses no CPU. Smoothness on real hardware (P8) is still to be measured.
- A search makes a second set of totals that shares names and structure with the full one, so every pane follows it without knowing about searches. It runs in the background and stops when the next letter is typed. On the same cloud machine it takes 7 to 31 ms per million files, and at most 24 to 33 ms on GitHub's Windows machines.

### 6.8 Updates

- The app asks GitHub for the list of releases, through Windows' own functions for that, so the proxy and the certificates of the PC apply. The question contains nothing but the name and version of the app. There is no server of our own. GitHub answers 60 such questions an hour from one address. Where many people share one, looking can fail, and works at another time.
- The release with the highest version counts, also if it is marked as an early one. Drafts do not, nor do versions with anything after the three numbers, such as `0.2.0-test`, so a release can be tried out before it is offered to everybody.
- GitHub lists the SHA-256 of every file. The installer is fetched into `%LOCALAPPDATA%\Files Explorer\update`, opened so that no other program can change or replace it, and only then checked and started. Otherwise a program without administrator rights could put its own there, to be started with them. Without a hash, or with another one, it is not started.
- This protects against broken downloads and programs on the PC, not against somebody who can publish releases in the project's name. Signed releases (Q2) would, if the app then checks the signature.
- The installer is started without administrator rights and asks for them itself. That way it knows whose rights to open the new version with. It is the same installer as for the first time, with one argument that makes it open the app at the end.
- `FX_RELEASES` at build time makes the app look elsewhere. That is for the test, and not possible in a finished program.

### 6.9 Code layout

```
crates/ntfs     MFT record parser. No unsafe, no Windows calls, testable on any OS
crates/volume   Volume reading, change journal, directory walk (Windows)
crates/index    Tree, totals, stored index
crates/ipc      Messages between app and helper
crates/shell    Opening, showing in Explorer, Recycle Bin (Windows)
crates/update   Looking for releases, fetching and starting the installer (Windows)
crates/app      UI, search, filters, file actions, and helper mode. Builds the single .exe
crates/bench    Command-line scanner and benchmark runner
```

Recycle Bin support calls the Windows shell directly (`IFileOperation`, aborting any item that Windows flags as not recyclable, after checking the limits in U19). The common `trash` crate is now marked unmaintained by its author.

## 7. Quality

| Area | Approach |
| --- | --- |
| Parser | Unit tests on prepared NTFS images, runnable on Linux. Continuous fuzzing. Cross-check against `ntfs-reader` |
| Scan correctness | Generated virtual disks with hard links, sparse, compressed, compacted, many-stream and highly fragmented files, paths over 260 characters and invalid Unicode names. MFT and walk results must agree apart from documented differences |
| Live updates | Run thousands of random file operations, with the news arriving late and in pieces, then require the live index to equal a fresh scan. In memory on every build, and with a real journal on Windows |
| Delete safety | Tests that oversized, network, open, replaced and protected items are refused and still exist afterwards, and that what was moved can be restored. On Windows on every build, with real files and with the Recycle Bin turned off or nearly full. The app itself is also driven with keys there, until files are in the Recycle Bin |
| Updates | On every build, an installed version changes itself to a newer one on GitHub's Windows, started from Explorer without administrator rights. It finds the newer one on a server on the same PC, first with a wrong file, which has to be refused. Another test asks the real GitHub |
| Speed | `bench` runs P1–P3, P5 and P6 on fixed volumes on the reference machine, against WizTree, WinDirStat and eDirStat. Medians of at least 5 runs, with hardware and versions recorded |
| Volumes to try by hand | BitLocker, 4K-sector disk, USB stick, almost-full drive, Dev Drive, network share |

Supported system: Windows 11 on x64. Windows 10 22H2 and ARM64 are expected to work but are not tested before release.

Distribution: one portable `.exe` and an installer, plus winget. Both come with the licences of all packages in the program, collected by a script. All of them allow this use. The app goes online only to look for a newer version and to fetch it (6.8), and there is no telemetry. The installer is made with Inno Setup and puts the program into Program Files, for everybody on the PC. That takes administrator rights once, but then no program without them can replace the one that asks for them later. It removes everything again, also the settings and the lists of files of whoever removes it. On GitHub's Windows machines, every build is installed, updated while the app is open, and removed. The build script draws the icon, a small treemap, at every size that Windows uses, and puts it into the program with its name and version, which is what the question for administrator rights shows. The manifest in it asks for no rights itself, as only the helper needs them.

## 8. Milestones

Each milestone ends with something that can be run and judged.

| | Content | Done when |
| --- | --- | --- |
| **M0 Prove it** | Bench tool with raw MFT reading and `FSCTL_QUERY_FILE_LAYOUT` side by side. Treemap prototype with 3M synthetic files | Section 4 targets confirmed or revised with measurements. Look and feel of egui accepted or rejected |
| **M1 Engine** | Full MFT scan, directory walk, index, size rules | C2, P1–P3, P6 and P10 met from the command line |
| **M2 Overview** | App and helper, all views, treemap, search and filters | Usable daily for finding space. P8, P9 and P11 met |
| **M3 Live** | Journal following, stored index, catch-up | Random-operation test passes. P5 and P7 met |
| **M4 Release** | Recycle Bin, settings, accessibility pass, packaging, signing | v1.0 |

M0 comes first because it tests the two assumptions the rest depends on: that we can match WizTree, and that egui can look good enough.

**Status.** M0's prototype half is done: egui is accepted, and on the reference machine (1.9M files, 4K at 240 Hz) 99% of frames came within 6.3 ms when zooming and 4.9 ms when scrolling and pointing. Resizing took 19.9 ms, over P8's 16.7. Its work per frame has since been cut to about a third, and a later run there gave 5.2 ms for resizing, scrolling and pointing, and 6.8 for zooming. The size of the window was not recorded in that run, so 4K is still to be confirmed. The benchmark results from there are still missing.

M1 is under way. Working: MFT scan, directory walk, index, and all size rules of section 6.5, checked against ntfs-3g on real images. On a 4-core cloud machine with 3 million files, building the tree now takes about 175 ms instead of 300, and the totals by type and age 140 ms instead of 385. Memory (P10) is met on a Windows Server drive with 1.2 million files: 79 bytes per name in the finished index, and at most about 200 MB in use during the scan, where P10 allows about 270. The scan accounts for all space in use there (C2). Still open, and only measurable on the reference machine: P1 and P6 against WizTree, P2, and P3 as far as its 1.9 million files show it.

M2 is built, and waits for measurements on the reference machine. Working: start page, helper, scans in the background with partial results for walks, treemap, tree with sortable columns, largest files, file types, search and filters. On the 4-core cloud machine P9 is met (at most 31 ms for 1 million files), and the window has its first content after about 90 ms (P11). On the reference machine the slowest search took 26 ms, so P9 is met there. P11 is not: the window came after 839 ms, 795 of them until the graphics were ready. The app now starts DirectX 12 only, instead of Vulkan, DirectX 12 and OpenGL, and lists the graphics cards once instead of twice. If that fails it tries all of them. With that the window came after 628 ms: 322 until the graphics cards were found, and 251 more until the graphics were ready. P8 is met at 4K: 99% of the frames came within 6.8 ms on a 240 Hz screen, with 2.4 million files, which took 3.57 s to scan. With 3 million files the app uses 398 MB, and 452 MB during a search that matches nearly all of them, where P10 allows 455.

M3 is built, and waits for a longer trial on the reference machine. A first run there, with C: live and 2.4 million files and folders at 4K, was as smooth as before: 99% of the frames came within 6.2 ms when zooming and 5.7 at most otherwise, and changes on the drive never took more than 1.8 ms of a frame. The scan took 3.43 s and the slowest search 25 ms. The window came after 527 ms, 290 of them until the graphics cards were found, so P11 is still not met. wgpu opens one card after the other, so the app now opens all of them at once before that, and wgpu then finds them within a few milliseconds. On the reference machine that saved nothing: the window came after 683 ms, with the cards open after 397, found after 399 and set up after 628. The next version came after 514 ms: the NVIDIA card was open after 235, the graphics of the processor after 299 and the software one of Windows after 304, and everything was set up after 474. So Windows seems to open one card after the other even when asked for all at once, and about 70 ms go to cards that are not used. wgpu gives no way to leave them out. The app no longer has wgpu compile shaders that check indirect drawing, which it does not use, and no longer lets Windows optimise the shaders at every start, which graphics drivers do again anyway. On GitHub's machines that makes the slowest shader of egui take 43 ms instead of 80, and the window came after 276 to 300 ms instead of 310 to 324. `--time-start` writes down what the time goes to. Opening from the stored index has not been timed there yet. The file actions, the settings, the keyboard and screen reader support and the installer of M4 are built as well, and tested on GitHub's Windows machines. A release is made by a workflow of its own, as a draft to look over first. What is left of M4 is winget and signing. Live updates are checked in three ways. Random changes to a made-up drive, with the news arriving late and in pieces, must give the same as a new scan, in the index and in everything the app adds up. On GitHub's Windows machines thousands of changes to a real drive are followed and compared with a new scan. There, on a drive with 1.45 million files and folders, news of a closed file came after 0.12 to 0.15 s, and after 0.25 at most (P7), and catching up with 50,000 new files took 0.22 to 0.24 s (P5). The index of such a drive takes 25 MB, is stored in 0.23 s and open again after 0.1 s. Following it from there took another 0.07 s after 1,000 new files. On a 4-core cloud machine, 3 million files open in 0.25 s from a file of 73 MB, and are stored in 0.2 s. A few dozen changes take 0.01 ms there, and 50,000 of them 0.33 s in all, spread over several frames. Known differences to a new scan: logs that are open all the time, the journal's own size, and dates of folders, which Windows writes late.

On GitHub's Windows machines a scan can wait before its first data arrives. Finding the MFT, which takes a few small reads, took 1.4 and 4.6 s at first and 0.06 and 1.8 s right after. Opening the drive takes no time, and the pauses in our own code add up to at most 17 ms per record. In the slowest run a single sector already took 145 ms, so the likely cause is a disk still busy writing the build that has just finished. Not proven, and to be checked on the reference machine.

## 9. Risks

| Risk | Response |
| --- | --- |
| Cannot beat WizTree by a visible margin on NVMe | Measured in M0. If so, live index and overview carry the product, as they already must on SATA and hard disks (section 4) |
| egui looks unfinished | Settled in M0: egui is accepted. The engine still does not depend on the UI toolkit |
| Antivirus flags an unsigned tool that reads raw disks | Sign releases, and submit false positives |
| The journal discards history quickly on busy drives | Automatic rescan with an explanation. Optionally offer a larger journal |
| Undocumented NTFS details differ between Windows versions | Skip unknown data and count it as "not accounted for", never guess |

## 10. Open questions

Each has a default that applies unless changed.

| # | Question | Default |
| --- | --- | --- |
| Q1 | Final name? "Files Explorer" is easily confused with Windows' File Explorer | Keep as a working name until M4 |
| Q2 | How to sign releases? Without a certificate, the admin prompt says "unknown publisher" | SignPath Foundation signs open source programs for free, and is then shown as the publisher. A project has to be released already in the form that is to be signed, so the first release comes without. After that, a maintainer applies. Each release then needs their approval, a code signing policy on the project's page, and two-factor sign-in for everybody in the team |

Parked, since the admin prompt is acceptable: whether journal following can work without admin through `FSCTL_READ_UNPRIVILEGED_USN_JOURNAL`. Worth testing if the v2 background service comes up.

## 11. Sources

Checked 2026-12-29.

- Microsoft documentation source: [FSCTL_READ_USN_JOURNAL](https://github.com/MicrosoftDocs/sdk-api/blob/docs/sdk-api-src/content/winioctl/ni-winioctl-fsctl_read_usn_journal.md), [USN_RECORD_V3](https://github.com/MicrosoftDocs/sdk-api/blob/docs/sdk-api-src/content/winioctl/ns-winioctl-usn_record_v3.md) (no size field), [FSCTL_GET_NTFS_FILE_RECORD](https://github.com/MicrosoftDocs/sdk-api/blob/docs/sdk-api-src/content/winioctl/ni-winioctl-fsctl_get_ntfs_file_record.md), [FSCTL_QUERY_FILE_LAYOUT](https://github.com/MicrosoftDocs/windows-driver-docs/blob/staging/windows-driver-docs-pr/ifs/fsctl-query-file-layout.md) (not supported by ReFS), [hard links and stale directory entries](https://github.com/MicrosoftDocs/win32/blob/docs/desktop-src/FileIO/hard-links-and-junctions.md), [IFileOperation flags](https://github.com/MicrosoftDocs/sdk-api/blob/docs/sdk-api-src/content/shobjidl_core/nf-shobjidl_core-ifileoperation-setoperationflags.md)
- Refusing items that cannot be recycled: [Electron's implementation](https://github.com/electron/electron/blob/main/shell/common/platform_util_win.cc)
- Other tools: [WizTree download page](https://diskanalyzer.com/download) (version and terms seen through search results, not read directly), [WinDirStat](https://github.com/windirstat/windirstat), [eDirStat](https://github.com/xangelix/edirstat)
- Signing: [SignPath Foundation's terms](https://signpath.org/terms) (seen through search results on 2026-12-30, not read directly)
- Libraries: [egui](https://github.com/emilk/egui), [ntfs-reader](https://github.com/kikijiki/ntfs-reader), [trash](https://github.com/Byron/trash-rs)

The floor values in section 4 are calculated, not measured. The bytes-per-file figure in section 6.6 is an estimate. Windows behaviour not covered by a link above comes from general knowledge and should be confirmed during M0 and M1.
