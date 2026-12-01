[![release](https://github.com/slacktek/logtui/actions/workflows/release.yml/badge.svg?event=release)](https://github.com/slacktek/logtui/actions/workflows/release.yml)

# logtui

`logtui` follows several log files in one terminal window. It filters the lines as you type. You can show, hide, add and remove each file at any time.

## Requirements

- Rust 1.100 or later. The crate uses edition 2024. `Cargo.toml` sets `rust-version = "1.100"`, and older compilers refuse to build it.
- Linux is the tested platform. The tests and manual checks ran on Linux only.
- macOS and Windows build (type-checked for `aarch64-apple-darwin` and `x86_64-pc-windows-msvc`), but nobody has run `logtui` on them yet. Known differences on Windows:
  - `logtui` cannot detect log rotation. It still handles truncation.
  - `--system` and `S` scan `/var/log`, which does not exist on Windows.
  - `~` in the file browser and in the config file needs the `HOME` variable.
- A terminal with ANSI color support.

## Build and install

```sh
cargo build --release
```

The binary is `target/release/logtui`.

To install it, run `cargo install --path .`. Cargo puts the binary in `~/.cargo/bin`, so the default config file is `~/.cargo/bin/logtui.conf`. Use `--config <FILE>` to put the config file in another place.

## Release builds

`scripts/release.sh` builds a stripped binary and packs it into `dist/` with a `SHA256SUMS` file. The release profile in `Cargo.toml` sets `strip = true`, `lto = true`, `codegen-units = 1` and `panic = "abort"`.

| Platform | Target | Linking |
|---|---|---|
| Linux | `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` | Fully static. No shared libraries. |
| Windows | `x86_64-pc-windows-msvc` | The C runtime is linked in (`.cargo/config.toml`). No Visual C++ redistributable is needed. |
| macOS | `x86_64-apple-darwin`, `aarch64-apple-darwin` | Dynamic against the system library. macOS does not allow a static executable. |

On Linux, install the target once, then build:

```sh
rustup target add x86_64-unknown-linux-musl
scripts/release.sh
```

Each archive contains `THIRD-PARTY-NOTICES.txt`. It lists the license of every dependency. To regenerate it after you change dependencies, run:

```sh
cargo install --locked cargo-about --features cli
cargo about generate about.hbs > THIRD-PARTY-NOTICES.txt
```

Build the macOS and Windows binaries on those systems. Cross-compiling needs a linker for the target. The workflow in `.github/workflows/release.yml` does this: it builds every target on a matching runner, runs the tests, and attaches the archives to a GitHub release when you push a tag such as `v0.1.0`.

## Run

```sh
logtui /var/log/app.log /var/log/db.log
logtui -n 1000 -f error /var/log/*.log
logtui --system
```

| Option | Default | Meaning |
|---|---|---|
| `-n, --lines <N>` | 200 | Lines to load from the end of each file at start |
| `--buffer <N>` | 100000 | Maximum lines kept in memory. The oldest lines are removed first. |
| `-f, --filter <PATTERN>` | none | Filter to apply at start |
| `--system` | off | Follow all readable log files in `/var/log` |
| `--save` | off | Also save the files from the command line in the config file |
| `--config <FILE>` | `logtui.conf` next to the binary | Config file to use |

A file that does not exist yet is allowed. `logtui` waits for the file and reads it from the start when it appears.

## Saved sources and the config file

- The config file is `logtui.conf`. It is in the same directory as the binary.
- The file has one path per line. Lines that start with `#` are comments. `logtui` does not keep comments when it rewrites the file.
- Press `+` in the UI to add a file by path, or press `b` to pick files in the file browser. `logtui` saves the file in the config file at once.
- `logtui` starts all saved sources at each start. This is true for every way to start `logtui`, with or without files on the command line.
- The reader accepts any file content. Bytes that are not valid UTF-8, a byte order mark and `\r\n` line ends do not stop the load.
- A relative path in the config file is relative to the directory of the config file, not to the current directory.
- If the config file exists but `logtui` cannot read it, the status line shows the error. `logtui` does not write the file in this case, so it cannot destroy your saved sources.
- Press `d` on a source to remove it. If the source is saved, `logtui` also deletes it from the config file.
- Files from the command line are for this session only. Use `--save` to save them.
- Sources from `--system` and `S` are for this session only.
- `logtui` never follows the same file twice. This rule applies to the config file, the command line, the `+` prompt and the system scan. Two paths that point to the same file (for example a symbolic link) count as one file.
- If you add a session source again with `+`, `logtui` saves it. It does not add a second source.
- If `logtui` cannot write the config file (for example, the binary is in a directory that you cannot write to), the status line shows the error. The source stays active. Use `--config <FILE>` to choose another location.

## File browser

Press `b` to open the file browser. Use it to pick the files that `logtui` follows and saves.

- The browser starts in the last directory that you used. At first it starts in the directory of the selected source, or in `/var/log`.
- A directory shows as `name/`. The first row, `../`, goes to the parent directory.
- Each file has a check box:
  - `[ ]` The file is not followed. The row shows the file size.
  - `[~]` The file is followed for this session only. It is not in the config file.
  - `[x]` The file is saved in the config file. `logtui` starts it at each start.
- Press `Space` on a file to check or uncheck it. The change takes effect at once. The browser stays open, so you can check more files.
  - Checking a file that is not followed starts it and saves it in the config file.
  - Checking a `[~]` file saves it. `logtui` does not add a second source.
  - Unchecking a saved file removes the source and deletes it from the config file. The buffered lines of that source are lost.
- Press `Enter` on a directory to open it. Press `Enter` on a file to check or uncheck it.
- Press `←`, `h` or `Backspace` to go to the parent directory. The cursor stays on the directory that you left.
- Press `/` to find a file. Type part of a name. The list shows only the names that match, and the cursor goes to the first match. `Enter` keeps the find text. `Esc` clears it.
- Press `.` to show or hide hidden files. Press `~` to go to your home directory. Press `r` to read the directory again.
- A file that you cannot open shows `no access`. You can still check it. `logtui` shows the error in the source list.
- A long directory path in the title is shortened from the left, so the name of the current directory stays visible.
- Press `Esc`, `q` or `b` to close the browser. If a find text is active, the first `Esc` clears it.

## System logs

`--system` and the `S` key scan `/var/log` up to 4 levels deep. The scan adds regular text files that you can read. The scan skips:

- rotated and compressed files, such as `syslog.1`, `app.log.gz` and `auth.log-20260101`
- binary files, such as `wtmp`, `btmp` and `lastlog`, and any file with a NUL byte in its first 4 KiB
- the directories `journal`, `private` and `sa`, hidden names and `README` files
- empty files, unless the name is a well-known log name (`*.log`, `syslog`, `messages`, and similar)

The status line shows how many files `logtui` added and how many it could not read. The scan stops at 300 files. Run `logtui` as a user in the `adm` group, or as root, to read more files.

The systemd journal is binary. `logtui` does not read it.

## Keys

| Key | Action |
|---|---|
| `/` | Edit the filter. The view updates as you type. `Enter` keeps the filter. `Esc` cancels. |
| `Esc` | Clear the filter |
| `v` | Invert the filter. Hide the lines that match. |
| `r` | Switch between regex and literal text |
| `l` | Set the minimum level: all, DEBUG, INFO, WARN, ERROR |
| `1`-`9` | Show or hide source 1-9 |
| `Tab` | Move focus between the source list and the log |
| `Space`, `Enter` | Show or hide the selected source (source list has focus) |
| `o` | Show only the selected source (source list has focus) |
| `d`, `Delete` | Remove the selected source (source list has focus) |
| `D` | Remove all sources that are not saved (source list has focus) |
| `a`, `n` | Show all sources, show no source |
| `b` | Open the file browser. Check files to follow and save them. |
| `+` | Follow another file by path and save it in the config file |
| `S` | Follow all readable log files in `/var/log` |
| `j` `k`, `↑` `↓`, `PgUp` `PgDn` | Scroll, or move in the source list |
| `g`, `G`, `End` | Go to top, go to bottom. `G` and `End` resume follow. |
| `f` | Turn follow on or off |
| `←` `→`, `Home` | Scroll sideways, reset |
| `p` | Pause or resume the display. New lines wait in a queue of 100,000 events. When the queue is full, the file readers wait. |
| `s` | Show or hide the source tag in front of each line |
| `h` | Hide or show the source list. `Tab` shows a hidden list and moves focus to it. |
| `c` | Clear the buffer |
| `?` | Show help |
| `q`, `Ctrl-C` | Quit |

A hidden source keeps reading. Its lines return when you show the source again. A removed source stops reading and loses its lines.

## Filter rules

- The pattern is a regular expression. Use `a|b` to match one of two words.
- The match ignores case. If the pattern has an uppercase letter, the match respects case.
- Matches are highlighted in yellow. An inverted filter highlights nothing.
- If the pattern is not valid, the last valid pattern stays active. The error shows next to the filter.

## Colors

- Each source has its own color in the source column.
- `logtui` finds the first level word in each line. The check ignores case and matches whole words only. These words map to levels:
  - ERROR: `fatal`, `critical`, `crit`, `panic`, `error`, `err`
  - WARN: `warning`, `warn`
  - INFO: `notice`, `info`
  - DEBUG: `debug`, `dbg`
  - TRACE: `trace`
- ERROR lines are red. WARN lines are yellow. DEBUG lines are gray. TRACE lines are dark gray. INFO lines and lines without a level use the default color.
- A line without a level word takes the level of the previous line from the same file. A stack trace keeps the color and the level filter of its error line.
- A line with no level and no earlier line with a level always passes the level filter.

## File handling

- `logtui` polls each file every 100 ms. Each source uses one thread.
- If a file is truncated, `logtui` reads it from the start.
- If a file is rotated (renamed, then recreated), `logtui` reads the rest of the old file, then the new file.
- `logtui` holds a last line without a newline until the newline arrives.
- `logtui` removes ANSI escape codes from lines. It replaces tabs with four spaces.

## Limits

- Lines from different files appear in the order in which `logtui` reads them. `logtui` does not sort by timestamp.
- Long lines are not wrapped. Use `←` and `→` to scroll sideways.
- The filter cursor stays at the end of the text. You can delete with `Backspace`, `Ctrl-U` and `Ctrl-W`.
- Standard input and mouse input are not supported.
- Removing a source does not ask for confirmation. Press `+` to add it again.

## Test

```sh
cargo test
```

The tests cover the file tailer (rotation, truncation, partial lines, stop flag), the config file, the system scan, the file browser, the filter, source toggles, source removal, scrolling, buffer eviction and the screen output.

## License

MIT. See `LICENSE`.
