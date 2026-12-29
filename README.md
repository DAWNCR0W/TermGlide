# TermGlide

> The graphical web, inside your terminal.

[![CI](https://github.com/DAWNCR0W/TermGlide/actions/workflows/ci.yml/badge.svg?branch=develop)](https://github.com/DAWNCR0W/TermGlide/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/DAWNCR0W/TermGlide)](https://github.com/DAWNCR0W/TermGlide/releases/latest)
[![Rust 1.92+](https://img.shields.io/badge/Rust-1.92%2B-orange.svg)](https://www.rust-lang.org)
[![License](https://img.shields.io/badge/license-Apache--2.0%20OR%20MIT-blue.svg)](#license)

TermGlide runs a local Chrome or Chromium process, controls it over the loopback Chrome DevTools
Protocol (CDP), and projects the rendered page into terminal cells. Version 1.0 intentionally has
one browser engine and one lifecycle: every session uses an isolated temporary browser profile
that is removed when the session ends.

![TermGlide rendering a graphical web page inside Terminal.app](docs/images/termglide_preview.png)

_TermGlide 1.0 running in Terminal.app with the quadrant renderer and an isolated Chrome session._

## Try the development build

Build from this branch to use the reader, link picker and plain-text output. These features
are newer than the published 1.0.0 binaries.

```console
cargo build --locked --release -p termglide
./target/release/termglide --reader https://example.com
```

Press `Esc` to see the graphical page. Press `f`, type part of a link label or host, then
press `Enter` to follow the selected link. Press `[` to go back.

## Included in 1.0

- Interactive browsing with keyboard, mouse, scrolling, reload, zoom, and an address bar.
- `cells`, `halfblock`, `quadrant`, and `braille` terminal renderers with automatic selection.
- Deterministic `doctor`, `inspect`, `snapshot`, and `dump` commands for automation.
- DOM and accessibility-tree dumps through CDP.
- Optional proxy, proxy-bypass, user-agent, image, JavaScript, viewport, scale, and data-limit
  controls.

TermGlide does not include a separate Rust-native web engine, persistent Chrome profiles, browser
extensions, credential import, synchronization, or a remote-browser mode.

## Requirements

- Rust `1.92.0` for source builds.
- A local Google Chrome, Chromium, or compatible Chromium executable.
- An xterm-compatible TTY for interactive mode.

Run the environment check first:

```console
cargo run --locked -p termglide -- doctor
```

Use `--browser-executable /absolute/path/to/chrome` if automatic discovery cannot find the browser.

## Build and run

Prebuilt binaries for Linux, macOS, and Windows are published with each GitHub release; download
the archive for your platform, extract it, and add `termglide` to your `PATH`. Or build from source:

```console
cargo build --locked --release -p termglide
./target/release/termglide doctor
./target/release/termglide https://example.com
./target/release/termglide "terminal browser projects"
```

## Browse from the keyboard

Run `termglide` without a URL to open the address bar on the default start screen.
Type a URL, a local address such as `localhost:3000`, or a search phrase. The address bar and
CLI use the same search provider. Use arrows, Home, End, Delete and Backspace to edit text.
`Ctrl-U` clears the line. Pasting never submits an address automatically.

| Action | Keys |
| --- | --- |
| Open the address bar | `g` or `Ctrl-L` |
| Open a readable snapshot | `r` or `F2` |
| Search the snapshot | `/`, type a query, then `Enter`. Use `n` and `N` to cycle through hits |
| Browse links | `f` or `F3`, type to filter, then arrows and `Enter` |
| Back and forward | `[` and `]`, or `Alt-Left` and `Alt-Right` |
| Zoom with the default viewport | `+` and `-` |
| Reload the page | `l` or `Ctrl-R` |
| Move focus and activate | `Tab`, `Shift-Tab` and `Enter` |
| Scroll | Arrows, Page Up, Page Down or the mouse wheel |
| Show help or close a panel | `?` or `F1` for help, `Esc` to close |
| Quit | `Ctrl-C` |

When an editable field has focus, printable shortcuts go to the page. Use the function keys
or `Ctrl-L` in a form. The last terminal row is reserved for local controls.

The reader wraps the main document’s rendered text to the terminal width. On a page with
one substantial article, it tries to start at that article. Press \`Home\` to see earlier
content, including menus. The reader keeps a snapshot
of up to 128 KiB. Close and reopen the reader to refresh it after a page update. The link
picker examines the first 2,000 document links and lists up to 200 visible HTTP(S) destinations.
Opening a link navigates the current tab to its URL. For buttons and script-driven controls,
use the graphical page. In automatic mode, 256-color and truecolor terminals prefer quadrants.
Use `--renderer halfblock` or `--renderer cells` if your font lacks the block glyphs.

## Automation

When piped, `termglide --reader URL` writes the same plain text as `dump --format text`.
A text dump over the output limit fails before writing any partial text.

```console
termglide dump --format text https://example.com
termglide inspect https://example.com
termglide dump --format dom https://example.com
termglide dump --format accessibility https://example.com
termglide snapshot --format ansi --output page.ansi https://example.com
```

Run `termglide --help` for the complete CLI contract.

## Configuration

`termglide doctor` prints the active default configuration path. Pass `--config PATH` to use an
explicit TOML file. Unknown fields are rejected.

```toml
version = 1

[browser]
homepage = "about:newtab"
default_search = "https://duckduckgo.com/?q={query}"

[render]
backend = "auto"

[network]
proxy = ""
no_proxy = []
data_limit_bytes = 0

[javascript]
enabled = true
```

Architecture and testing details live in [docs/architecture.md](docs/architecture.md) and
[docs/testing.md](docs/testing.md).

## Security

TermGlide treats the browser process, CDP endpoint, terminal state, and temporary profile as
security boundaries. Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## Contributing

Contributions are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md) for the branch workflow,
project boundaries, and required validation. Regular pull requests target `develop`; `main` is
reserved for releases promoted from `develop`.

## Support

If TermGlide is useful to you, you can support its continued development on
[Ko-fi](https://ko-fi.com/dawncr0w). Bug reports, code contributions, and thoughtful feedback are
equally appreciated.

## License

TermGlide is licensed under [Apache-2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option.
