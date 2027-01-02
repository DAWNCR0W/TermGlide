# TermGlide

> The graphical web, inside your terminal.

[한국어 안내서](README.ko.md)

[![CI](https://github.com/DAWNCR0W/TermGlide/actions/workflows/ci.yml/badge.svg?branch=develop)](https://github.com/DAWNCR0W/TermGlide/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/DAWNCR0W/TermGlide)](https://github.com/DAWNCR0W/TermGlide/releases/latest)
[![Rust 1.92+](https://img.shields.io/badge/Rust-1.92%2B-orange.svg)](https://www.rust-lang.org)
[![License](https://img.shields.io/badge/license-Apache--2.0%20OR%20MIT-blue.svg)](#license)

TermGlide is a graphical terminal browser backed by local Chrome or Chromium. Browse a
page with your mouse, search its text without leaving the terminal, or filter links by name
and open one in another tab. All tabs in a session share an isolated temporary profile.

![TermGlide showing the local field guide with Korean text and a mountain illustration](docs/images/hybrid.png)

_The [local demo](docs/demo.html) rendered from TermGlide’s hybrid ANSI output at 128 × 38.
The text uses terminal glyphs. The mountains use colored block characters._

## Try TermGlide 1.2

Download the archive and matching checksum from the [1.2.0 release](https://github.com/DAWNCR0W/TermGlide/releases/tag/v1.2.0).
The macOS archive is for Apple Silicon and is not notarized by Apple.
Extract the executable, add it to your PATH and open two pages.

```console
termglide doctor
termglide https://example.com --tab https://github.com/DAWNCR0W/TermGlide
```

Press `Ctrl-N` to load the second tab. Press `r` to read the README, `/` to find a phrase,
and `Esc` to return to graphics. Press `Ctrl-K` to find a tab or command by name.

To try a source build without visiting a site, run `termglide --demo` or press
`F7` at the starting prompt. Press `h`, then type the yellow label beside
**Change sky**. The page, landscape and interaction are built in. Opening a link
to GitHub needs a connection.

Use `--ui-language ko` for Korean terminal controls. Press `Ctrl-K` and search
for `한국어` or `English` to switch during a session. Set `TERMGLIDE_UI_LANGUAGE`
to `en` (default) or `ko` for future launches. The setting leaves website
content, browser language and scripted output unchanged.

## Choose a renderer

| Mode | What appears in the terminal |
| --- | --- |
| `auto` | Uses terminal hints to choose a supported mode. The default for interactive sessions |
| `hybrid` | Renders visible text as terminal glyphs over a quadrant image. Works in ordinary Unicode color terminals |
| `kitty` | Transfers PNG images with the [Kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/) |
| `sixel` | Uses a palette of up to 256 colors and [Sixel graphics](https://vt100.net/docs/vt3xx-gp/chapter14.html) |
| `quadrant`, `halfblock`, `braille`, `cells` | Draws the page using only colored character cells |

| Kitty | Sixel |
| --- | --- |
| ![Kitty output](docs/images/kitty.png) | ![Sixel output](docs/images/sixel.png) |

_The same page reconstructed from live image transfers with Kitty’s native screen parser
and libsixel. The images show the graphics area without the text status bar._

Automatic selection recognizes Kitty, Ghostty and common Sixel hints such as `TERM=foot`.
An interactive Unicode terminal with JavaScript enabled normally gets hybrid mode
when no graphics protocol is advertised. The text layer also works with `--color 16`
and `--color mono`. Set `NO_COLOR` for monochrome output with automatic selection.
Auto selection avoids image protocols in multiplexers, pipes and snapshots.
Explicitly choose `--renderer sixel` or `--renderer kitty`
only on a compatible terminal. When a terminal omits pixel dimensions, TermGlide uses
8 × 16 pixels per cell for the missing axes. You can override
both dimensions if the Sixel image and mouse do not line up. For example, run
`TERMGLIDE_CELL_SIZE=9x18 termglide --renderer sixel https://example.com` for 9 × 18
pixel cells. The accepted width is 2–128 pixels and height is 4–256 pixels. Invalid
values fall back to terminal measurements.

Hybrid mode measures visible text in the main document. It can render
translated and scaled labels as well as visible segments of clipped lines. Rotated,
masked, ellipsized or densely overlapping text can remain graphical. Use `--reader` for continuous reading
or `--renderer quadrant` for a purely graphical cell view. For snapshots and pipes,
`hybrid` uses the quadrant renderer. Run `termglide doctor` in your terminal to check the
selected mode and Chrome installation.

## Requirements

- Rust `1.92.0` for source builds.
- A local Google Chrome, Chromium, or compatible Chromium executable.
- An xterm-compatible TTY for interactive mode.

If Chrome is installed outside the usual locations, set `TERMGLIDE_BROWSER` to its absolute
executable path. Pass `--browser-executable /absolute/path/to/chrome` for a one-time override.
Check the selected path with `termglide doctor`.

## Build from source

```console
cargo build --locked --release -p termglide
./target/release/termglide doctor
./target/release/termglide https://example.com
./target/release/termglide "terminal browser projects"
```

## Tabs and commands

| Action | Keys |
| --- | --- |
| Search titles, hosts and commands in English or Korean | `Ctrl-K` or `F4` |
| Create or close a tab | `Ctrl-T`, `Ctrl-W` |
| Next or previous tab | `Ctrl-N`, `Ctrl-P` or `Ctrl-PageDown`, `Ctrl-PageUp` |
| Jump to a tab | `Alt-1` through `Alt-9` or click its title |
| Return to the last viewed tab | `Alt-0` |
| Move the current tab left or right | `Ctrl-Shift-PageUp` or `Ctrl-Shift-PageDown` |
| Open another copy of the URL | `Ctrl-K`, type `duplicate`, then `Enter` |
| Open the selected link or address in a new tab | `Alt-Enter` |
| Reopen the most recently closed URL | `Alt-U`, or `Ctrl-Shift-T` if the terminal reports Shift |

The default start prompt runs before Chrome launches. Use `--tab URL` up to 15 times
alongside the primary address. Each extra tab loads on first selection. A session can
hold up to 16 tabs, including pages opened by websites. Changing tabs keeps live page
state, the address draft, zoom and reading position. Closing a tab discards its page
state. When you close a tab opened from another page, you return to its opener if it is
still loaded. Reopening a closed URL starts a fresh navigation. Closing the last tab exits.

### Animation and background tabs

Automatic repainting tracks input at full speed for a short burst and then limits
passive animation to about 30 updates per second. A static page needs no repaint timer
when the browser's frame stream is available. Use `--max-fps 12` on a slow connection
or `--max-fps 60` for smoother animation. The range is 1–120. Direct input, resizes and
local controls can draw immediately.

By default Chrome keeps loaded tabs live. For long sessions, run
`termglide --freeze-background https://example.com --tab https://example.org`.
When you switch tabs, TermGlide asks Chrome to pause tasks in the background page.
Selecting it again resumes the same document. The tab strip marks paused pages.
Background timers and live updates may stop until you return. See the
[Chrome Page Lifecycle guide](https://developer.chrome.com/docs/web-platform/page-lifecycle-api).

To release memory, press `Ctrl-K` and search for **Unload inactive tabs** or `메모리`.
Press `Enter` to review the warning. Press `Esc` to cancel or `Y` to unload.
**Unsaved changes, form values, history and reader positions in unloaded tabs are lost.**
These tabs keep their URLs and load again when selected. The current page stays open.
If you need to keep a page's state, use the pause option instead.

## Browse from the keyboard

Run `termglide` without a URL to open the address bar on the default start screen.
Type a URL, a local address such as `localhost:3000`, or a search phrase. The address bar and
CLI use the same search provider. Use arrows, Home, End, Delete and Backspace to edit text.
`Ctrl-U` clears the line. Pasting never submits an address automatically.
Press `Ctrl-L` to select the current HTTP(S) address. Start typing to replace it or
press `End` to append. Press `Up` for earlier web addresses in this tab and `Down`
to return to your draft. The list comes from the tab's current navigation history and
is discarded when the field closes. TermGlide keeps file paths and data URLs out of the field.

| Action | Keys |
| --- | --- |
| Start a new address or search | `g` |
| Select the current address | `Ctrl-L` |
| Click a visible control | `h` or `F6`, then type the label |
| Find text on the graphical page | `Ctrl-F`, type a phrase, then `Enter`. Use `Down` and `Up` to step through matches |
| Open a readable snapshot | `r` or `F2` |
| Search the snapshot | `/`, type a query, then `Enter`. Use `n` and `N` to cycle through hits |
| Navigate reader sections | `o` for the outline, or `Tab` and `Shift-Tab` to jump between headings |
| Refresh the reader without reloading the page | `Ctrl-R` in reader mode |
| Browse links | `f` or `F3`, type to filter, then arrows and `Enter` |
| Back and forward | `[` and `]`, or `Alt-Left` and `Alt-Right` |
| Zoom with the default viewport | `+` and `-` |
| Reload the page | `l` or `Ctrl-R` |
| Move focus and activate | `Tab`, `Shift-Tab` and `Enter` |
| Scroll | Arrows, Page Up, Page Down or the mouse wheel |
| Show help or close a panel | `?` or `F1` for help, `Esc` to close |
| Try the offline demo | `F7` |
| Quit | `Ctrl-C` |

When an editable field has focus, printable shortcuts go to the page. Use the function keys
or `Ctrl-L` in a form. The last terminal row is reserved for local controls.
TermGlide rejects a bracketed paste into a webpage if it exceeds 64 KiB of UTF-8 or
contains a NUL byte. The page stays open and the existing text is preserved.

TermGlide dismisses JavaScript alerts, confirmations and prompts
so that a hidden dialog cannot block keyboard input. TermGlide never answers yes to
a confirmation or submits prompt text. Sites that require those dialogs may need a
desktop browser.

### Find on the page

`Ctrl-F` searches rendered text in the main document, including phrases that span
inline tags. Press `Enter` for the next match or `Up` for the previous one.
`Ctrl-A` selects the query. `Esc` removes the highlight and resumes live updates
at the new scroll position. The field accepts up to 256 UTF-8 bytes. A `+` after the
match count means the scan stopped at a limit of 16,000 text nodes, 524,288 UTF-16
units or 2,000 matches. Search skips typed form values and editable content.

### Click hints

Try `h` on a page with links, buttons or text fields. Type the one or two letters next to
the control you want. You can also use `Tab` or `Shift-Tab` to select a label, then `Enter`
to click or `Alt-Enter` to open a web link in a new tab. The status bar previews
the selected control's name and the link's origin when there is space. Use `Backspace` to clear a prefix
and `Esc` to cancel. Use `F6` while typing in a form.

Hints mark up to 200 visible controls in the main document. They stay on a still image
while the page runs. TermGlide checks that the original target still occupies that
position before clicking. If the page has changed, press `h` again. Controls inside
frames, closed shadow trees or a canvas may require a mouse.

### Reader and links

The reader wraps the main document’s rendered text to the terminal width. On a page with
one substantial article, it tries to start at that article. Press `Home` to see earlier
content, including menus. The reader keeps a snapshot
of up to 128 KiB. Use `j` and `k` to scroll a line, or `o` and `Enter` to jump to a
heading. Press `Ctrl-R` to capture the latest text and keep your place when possible. The link
picker examines the first 2,000 document links and lists up to 200 visible HTTP(S) destinations.
Type words from the label, site or path in any order. The filter ignores the query and
fragment. Use the mouse wheel or arrow keys to move, then click a row or press `Enter`.
`Alt-Enter` opens it in a new tab. Closing the link picker or help with `Esc` returns
you to the previous panel, including your reading position and search.
For buttons and script-driven controls, use click hints or the mouse.
Use `--renderer halfblock` or `--renderer cells` if your font lacks the block glyphs.

## Automation

When piped, `termglide --reader URL` writes the same plain text as `dump --format text`.
Use `--select` to extract one visible region, or `--wait-for` to wait for a page update.

```console
termglide dump --format text https://example.com
termglide dump --format markdown --select article https://github.com/DAWNCR0W/TermGlide
termglide dump --format links --select body https://example.com
termglide inspect https://example.com
termglide dump --format dom https://example.com
termglide dump --format accessibility https://example.com
termglide snapshot --format png --output page.png https://example.com
termglide snapshot --format png --full-page --wait-for h1 --output full.png https://example.com
termglide snapshot --format ansi --output page.ansi https://example.com
termglide --renderer kitty snapshot --format ansi --output page.kitty https://example.com
termglide --renderer sixel snapshot --format ansi --output page.six https://example.com
```

### Document output

- `inspect` returns JSON. The original `url`, `browser` and `engine` fields remain.
  The `page` object adds the title, final HTTP(S) URL, HTTP status when available,
  language, content type, viewport and document dimensions, device scale and link count.
- `dump --format links` returns an ordered JSON array of `url`, `origin` and `label`
  entries. It uses the same visibility checks and bounds as the link picker.
- `dump --format markdown` preserves headings, links, lists, fenced code, quotes and
  simple tables. It uses image descriptions and skips scripts and editable controls.
  The scan covers up to 20,000 nodes, 64 levels, 64 table columns and 1,048,576 text
  units. Output is capped at 1 MiB. Exceeding a limit fails the export.
- `dump --select CSS` works with `text`, `markdown`, `links` and `dom`. It waits for
  the first rendered match in the main document. Combine it with `--wait-for CSS`
  to check a separate readiness condition. An element can be below the fold.
- `--wait-for` is also available for snapshots, inspection and pipes. The wait starts
  after the initial load. Each selector is limited to 2,048 bytes and its first 4,096
  matches. Use `--wait-timeout-ms` to adjust the 10,000 ms wait (1–120,000 ms).
  Invalid selectors exit with code 2. A missed deadline exits with code 15.

Document output and PNGs use a 1280 × 800 viewport by default. Override it with
`--viewport WIDTHxHEIGHT`. Cell and ANSI output still follow terminal geometry.
Browser scrollbars are hidden in PNGs. `--full-page` captures the current scrollable document.
It does not scroll to trigger lazy loading. The scaled image is limited to
16,384 pixels on either side and 16,777,216 pixels in total. The CDP transport
and `--data-limit` can impose a smaller bound.

Quota failures do not publish a partial result. Snapshots replace the destination
only after a successful capture. Terminal output filters control characters in HTML.
Pipe a DOM dump to a file to keep the original markup. URLs, HTML and accessibility
trees may contain sensitive content. Review them before sharing.

Run `termglide --help`, `termglide dump --help` or `termglide snapshot --help` for options.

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
[docs/testing.md](docs/testing.md). Maintainers can configure [macOS signing and notarization](docs/macos-release.md) for future releases.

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
