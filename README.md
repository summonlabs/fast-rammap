# <img src="docs/icon.png" width="32" alt=""> Fast RAMMap

Shows how Windows is using physical memory. The window is laid out like
[RAMMap](https://learn.microsoft.com/sysinternals/downloads/rammap) by Mark Russinovich and Bryce Cogswell. It reads
every page of a 64 GB PC in about 0.13 seconds.

It is one `.exe` for 64-bit Windows 10 and 11. There is nothing to install. It was tested on Windows 11, build 26300.

The window opens where you last closed it. That position is all the program stores, in the registry under
`HKEY_CURRENT_USER\Software\Fast RAMMap`.

![The Use Counts tab: memory by use and by list](docs/use-counts.png)

## Download

Get the zip file from the [latest release](https://github.com/summonlabs/fast-rammap/releases/latest), unpack it and start
`fast-rammap.exe`. The program is not signed, so Windows names an unknown publisher.

## Speed

Measured on a Ryzen 7 9800X3D with 64 GB, which is 16,159,750 pages. The time runs from the start of the program until
the numbers are on screen.

| | Fast RAMMap | RAMMap 1.64 |
| --- | ---: | ---: |
| Time with 18 GB in use or cached | 0.15 s | 9.5 s |
| Time with 53 GB in use or cached | 0.15 s | 35.6 s |
| Its own memory with 18 GB in use or cached | 0.16 GB | 2.1 GB |
| Its own memory with 53 GB in use or cached | 0.16 GB | 3.1 GB |

Fast RAMMap needs up to 0.33 GB for a moment while it reads memory again.

## What it shows

| Tab | Contents |
| --- | --- |
| Use Counts | Memory by use and by list: active, standby, modified, transition, zeroed, free and bad |
| Processes | Private, standby, modified and page table memory of each process |
| Priority Summary | Standby memory by priority, and how much of it was reused since Windows started |
| Physical Pages | Every page: address, list, use, priority, file and offset, or process and address |
| Physical Ranges | The address ranges that hold memory |
| File Summary | How much of each file is in memory |
| File Details | The pages of each file |

Click a column heading to sort. Physical Pages has a filter below the table. Type a name in a table to jump to it.

| Key | Action |
| --- | --- |
| F5 | Read memory again |
| Ctrl+F | Find |
| Ctrl+S, Ctrl+O | Save what is shown, open a saved file |
| Ctrl+Tab | Next tab |

A saved file (`.frmap`) holds the names of the processes and files that were in memory. `fast-rammap -o <file>` opens
one from the command line.

## The Empty menu

These commands only run when you pick them. Memory is read again afterwards.

| Command | What Windows does |
| --- | --- |
| Empty All | Runs all of the commands below, from top to bottom |
| Empty Working Sets | Takes pages away from all processes. They get them back as they use them. |
| Empty System Working Set | Does the same for the system file cache |
| Empty Modified Page List | Writes changed pages to disk |
| Empty Standby List | Drops all cached pages |
| Empty Priority 0 Standby List | Drops the cached pages that Windows would reuse first |

## Differences from RAMMap

- File Summary and File Details also list the files of the file system itself, such as `$Mft` and directories.
- On the Processes tab, the standby memory of all processes adds up to the figure in Use Counts. RAMMap 1.64 shows more on
  current Windows 11: it also counts cached file pages whose offset, in units of 512 bytes, equals the process ID.
- If a file was replaced and its old version is still in memory, each version has its own row. RAMMap adds them up.
- There is no color setting, and the command line does not empty lists or save files.
- Saved files have their own format. RAMMap's `.rmp` files cannot be opened.

## Building

You need [Rust](https://rustup.rs) 1.88 or later for `x86_64-pc-windows-msvc`, and the C++ build tools and Windows SDK
from Visual Studio.

```powershell
cargo build --release
```

The program is `target\release\fast-rammap.exe`. `cargo test --lib` runs the tests, which need no administrator rights.

To build a copy for others, run `.\build-release.ps1` instead. Rust writes folder names of your PC into a program, and the
script leaves them out. Pass on `LICENSE` and `THIRD-PARTY-NOTICES.txt` with it.

## How it works

Windows only answers these questions for administrators, so the program asks for those rights when it starts.

- `NtQuerySystemInformation(SystemMemoryListInformation)` gives the totals in one call. They are on screen first.
- `NtQuerySystemInformation(SystemSuperfetchInformation)` gives the state of each page. All processor threads ask, 16,384
  pages at a time, and count while they read. Each page is kept in 8 bytes.
- The same call names the process behind each page, and the FileInfo driver names the files.
- Tables only make the text of the rows on screen.

Calls into Windows are in `src/sys`. The compiler refuses `unsafe` code everywhere else.

## License

[Apache License 2.0](LICENSE). The work of others is listed in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).

RAMMap and Sysinternals are Microsoft's. Fast RAMMap is a separate program, not made or endorsed by Microsoft.
