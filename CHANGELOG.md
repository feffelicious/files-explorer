# Changes

## Not released yet

- **Folders are live too.** What changes in a folder shows up by itself, as it does for whole drives. That needs no administrator rights, so it also works for drives that are read without them, and for USB sticks and other drives that are not NTFS. Only network drives still need F5
- **Save as CSV**, in the menu "More" or with Ctrl+S, for Excel or a script. It saves the open folder, or what a search has found in it, with the same columns as WizTree. With `--csv` it works from the command line as well, without opening a window
- A USB drive that is on the screen can be removed safely. Until now Windows said that it was in use, if it was an NTFS drive that was read with administrator rights
- Keys pressed quickly on a slow PC do what they should. Enter or Delete could be about the next file if an arrow key came right after it, and in "Clean up" an arrow key could go past what had just been opened
- After something is moved to the Recycle Bin, the message says how much emptying it frees in all, and not only for what was moved last. Where changes do not show up by themselves, the size of the Recycle Bin in the summary now grows as well

## 0.2.0

Shows what has changed over time, and what is probably safe to remove.

- **Changes over time.** The new view "Changes" shows how much more or less a drive or folder takes up than at an earlier time, for example a week ago, and what made the difference: what is new, deleted, moved, or has grown. A line shows the size over time, and the summary says the difference in every view. The first time to compare with is from when you first open a drive with this version
- **Clean up.** The new view lists what is probably safe to remove, with a sentence on what it is and what happens without it: temporary files, caches, crash reports, packages and build output of projects, old installers and backups of phones. It also shows what Windows can remove in its own settings. Nothing goes until you select it and move it to the Recycle Bin
- Dates are now in the time zone of your PC, as in Explorer. They were in UTC before

Good to know:

- If you used the installer for 0.1.0, the program offers this version by itself, and installs it when you click.
- **It is still not signed.** Windows may warn about it, and names an unknown publisher when it asks for administrator rights. To start it anyway, choose **More info** and then **Run anyway**. `SHA256SUMS.txt` lets you check that a download is complete and unchanged.

## 0.1.0

The first release. It is an early version: it does what is listed here and is tested on every build, but few people have used it yet.

- Shows what takes up space on a drive or in a folder: as a treemap, a folder tree, lists of the largest files and file types, and a summary
- Reads whole NTFS drives in seconds, with administrator rights. A drive with 2.4 million files took 3.4 seconds on the PC where that was measured
- Everything else, or without those rights: reads folder by folder, which is slower
- Shows changes on an NTFS drive within about a second. What is deleted stays visible, crossed out, until you scan again
- Opens a drive you have looked at before at once, and catches up with what has changed
- Search and filters by name, type, size and date
- Opens files, shows them in Explorer, copies their paths and moves them to the Recycle Bin. It never deletes anything for good
- Works with the keyboard only, with screen readers and with the contrast themes of Windows
- Says when there is a newer version, and installs it when you click. For that it asks GitHub when it starts, and once a day while it stays open. It goes online for nothing else, and you can turn it off in the settings

Good to know:

- **It is not signed yet.** Windows may warn about it, and names an unknown publisher when it asks for administrator rights. To start it anyway, choose **More info** and then **Run anyway**. `SHA256SUMS.txt` lets you check that a download is complete and unchanged.
- It is made for Windows 11 on x64. It should also run on Windows 10 22H2, but nobody has tried that yet.
- The name may still change.
