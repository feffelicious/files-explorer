# Files Explorer

A fast disk space overview for Windows. Working name, early days: see the [spec](docs/SPEC.md).

Milestone M0 is in progress. What exists so far is `fxbench`, a command-line tool that measures how fast an NTFS drive can be scanned.

## Running the benchmark

Get `fxbench.exe` from the newest [CI run](https://github.com/feffelicious/files-explorer/actions/workflows/ci.yml) (artifact `fxbench-windows-x64`, requires being signed in to GitHub), or build it with [Rust](https://rustup.rs): `cargo build --release`.

Close programs that use the disk heavily, then open Terminal **as administrator** and run:

```
.\fxbench.exe C: --wiztree "C:\Program Files\WizTree\WizTree64.exe"
```

Leave out `--wiztree` if it is not installed. It takes around a minute, prints a report and writes `fxbench-C.json`.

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

## Tests

`cargo test` covers the parsers. `tests/ntfs-image.sh` and `tests/fragmented-mft.sh` compare the scanner with ntfs-3g on real NTFS images; they need Linux and root.

## Licence

[MIT](LICENSE)
