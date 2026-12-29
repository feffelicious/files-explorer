# Files Explorer

A fast disk space overview for Windows. Working name, early days: see the [spec](docs/SPEC.md).

Milestone M0 is in progress. Two things exist so far:

- `fxbench`, a command-line tool that measures how fast an NTFS drive can be scanned.
- `fxmap`, a prototype window with the treemap, folder tree and summary, to judge how it looks and feels.

## Running the benchmark

Get `fxbench.exe` from the newest [CI run](https://github.com/feffelicious/files-explorer/actions/workflows/ci.yml) (artifact `fxbench-windows-x64`, requires being signed in to GitHub), or build it with [Rust](https://rustup.rs): `cargo build --release`.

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
- The program is not signed, so Windows may warn about it.

### Reading the report

| Line | Meaning |
| --- | --- |
| Disk floor | Time to read the MFT from disk without parsing it. The raw scan cannot be faster |
| raw MFT | Our own reading and parsing, up to a finished folder tree with sizes |
| Windows call | The same result through `FSCTL_QUERY_FILE_LAYOUT`, where Windows does the parsing. It can beat the disk floor when Windows already has the MFT in memory |
| first | The first run of each method, before repeated runs have warmed up any caches |
| Whole programs | Launch to exit for our scan and for WizTree, measured the same way |
| Not accounted for | Space Windows reports as used that the scan did not find |

## Trying the prototype

Get `fxmap.exe` from the same place (artifact `fxmap-windows-x64`) and start it. It opens with a made-up drive of three million files.

- **Scan drive C:** starts it again as administrator and shows your real drive. It only reads.
- Double-click a folder or turn the mouse wheel to zoom in. Backspace, the mouse back button or the wheel go out again.
- Click a file type or age on the right to pick it out in the treemap.
- Arrow keys and Enter work in the folder tree.
- **Test smoothness**, top right, moves things around for 16 seconds and times every frame.

Search, file actions and live updates are not in it yet.

## Tests

`cargo test` covers the parsers. `tests/ntfs-image.sh` and `tests/fragmented-mft.sh` compare the scanner with ntfs-3g on real NTFS images; they need Linux and root.

## Licence

[MIT](LICENSE)
