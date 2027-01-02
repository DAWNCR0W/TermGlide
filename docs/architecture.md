# Architecture

TermGlide uses one local Chrome session for graphics and text.

```text
CLI/config -> isolated Chrome process -> loopback CDP -> PNG/DOM/text/accessibility data
           -> bounded terminal projection -> ANSI output
```

## Workspace ownership

| Package | Responsibility |
|---|---|
| `apps/termglide` | CLI parsing, product policy, automation output, and interactive orchestration |
| `tg-browser` | Chrome/Chromium discovery, supervised process lifecycle, and input translation |
| `tg-network` | Bounded CDP WebSocket transport and typed CDP operations |
| `tg-terminal` | PNG decoding, RGBA projection, terminal-cell diffing, and ANSI encoding |
| `tg-platform` | Configuration paths, TTY ownership, terminal restoration, and shutdown signals |
| `tg-config` | Strict versioned TOML configuration |
| `tg-url` | Address/search classification and URL policy |
| `tg-core` | Shared limits, cancellation, clock, identifiers, and error categories |

## Session lifecycle

1. The CLI resolves configuration, URL/search input, renderer, terminal geometry, and limits.
2. `tg-browser` discovers or validates a local executable and launches it with a unique temporary
   profile and an ephemeral loopback debugging port.
3. The browser connection uses a flattened CDP session for each open page.
4. The terminal renderer projects Chrome frames while the input adapter translates events
   back into CDP keyboard, mouse, wheel, focus, and resize operations.
5. The CDP connection, Chrome process, temporary profile, and terminal state are cleaned up on every
   exit path. Combined operation/cleanup failures retain both causes.

The native Chrome window starts at a minimum of 320 × 240 to keep the compositor
responsive on small terminals. CDP sets the requested CSS viewport and scale before
navigation. Input mapping and frame projection use those page dimensions.

## Live views

The empty start prompt is local. Once a page is requested, all tabs share the same isolated
Chrome process tree. Additional command-line URLs start as pending tabs. Each gets a page
target on first activation. Chrome retains the DOM and navigation history. TermGlide stores
local panels and zoom per tab, and only the active tab owns a frame cache. Tab discovery
tracks changes in page targets, including popups. The active tab’s status row and the
optional tab strip are excluded from pointer translation and projection.

The real terminal path starts with a PNG capture and subscribes to Chrome compositor
events for the foreground page. Frames are acknowledged on the corresponding CDP
session. The stream stops on tab switches, focus loss and local panels. Queued frames
from a stopped stream are discarded. A bounded screenshot loop with idle backoff is
available for Chrome versions that reject streaming and for injected event streams.
Identical small PNG payloads skip decoding. Larger images use cell or pixel comparisons.
The foreground renderer keeps only the newest unpainted frame. If the stream pauses
after a burst, a deadline presents that frame. New input can bypass the deadline.
A delayed frame or a slow terminal write can leave the stream behind the browser.
After the stream goes quiet, TermGlide checks the current image once, respecting
the frame budget. Identical frames do not rearm the check. An idle page has no
periodic screenshot timer.

The initial graphical view waits for DOM readiness for up to 350 ms after the
navigation response. It can show text while images are still loading. The terminal
input adapter detects a quit request during startup, navigation and other protocol
waits. It buffers up to 8,192 physical events in order. Synthesized Unix key releases
are added only when events are consumed. Queued pastes share a 1 MiB budget. A larger
paste occupies the whole budget until the active view validates it. A full queue
applies backpressure to terminal reads. Cancellation stops the pending operation
before the session releases graphics and closes the browser.

- **Hybrid** measures visible text in Chrome, overlays printable graphemes on the projected
  cells, reduces colors for the terminal and sends only changed cell runs. The text layer
  avoids editable content and falls back to graphics when runs collide or do not fit.
  Monochrome keeps the glyphs. The 16-color path uses the basic and bright
  [SGR codes](https://invisible-island.net/xterm/ctlseqs/ctlseqs.html). The 256-color
  path compares the closest cube color to the closest gray level by squared RGB distance.
- **Kitty and Sixel** partition the viewport into at most 32 bands aligned with cell rows.
  The renderer compares decoded pixels against the previous frame. Kitty uses separate
  image IDs for changed bands. Sixel emits changed bands at absolute positions and uses
  one shared palette on a full refresh. On exit, Kitty frees only TermGlide’s placements.
- **One-shot ANSI images** use a single transfer. Kitty reuses Chrome’s encoded PNG.
  Sixel decodes the image, selects a palette and run-length encodes its color planes.

By default background documents stay live. With `--freeze-background`, Chrome receives
a lifecycle pause request after another page becomes active. It resumes that page before
the next capture. A confirmed unload closes only inactive targets whose URLs can be
reopened. After Chrome acknowledges a close, the client evicts local panel state and
stores the URL for lazy loading. Pending URLs and the active tab are left alone.

The address bar, reader, link picker and help consume their own input locally. The page
keeps running behind these views. Returning to graphics invalidates the previous cell
baseline so that text panels leave no stale rows. The reader uses a bounded snapshot of
the main document’s rendered text. The picker validates HTTP(S) destinations in Rust and
displays the destination origin ahead of the page-supplied label.

The reader indexes headings and search matches by UTF-8 byte range. It remaps lowercase
matches to whole graphemes and reflows lines without changing those ranges. Refresh
looks for the nearest occurrence of the first visible line in a fresh snapshot.

Click hints stop the live feed and keep one frame until selection or cancellation.
A helper in an isolated main-frame execution context holds the original DOM references.
It sends bounded positions to the client, which places labels after text projection
or directly in the native pixel buffer. At selection, the helper checks visibility,
position, hit testing and the original label and destination. A valid click goes
through CDP mouse input. A changed target cancels the action. Verification and dispatch
are separate commands, so a page can still move between them.

Page search sends the query as a separate CDP value to an isolated helper. The
helper searches bounded text nodes, scrolls to the selected range, and sends the
count and visible rectangles back to the terminal. The client highlights either
the projected glyphs or the corresponding pixels. No page selection or injected
stylesheet is required.

## Dialog handling

The application enables dialog dismissal on its page sessions. Chrome can block the
command that opened a dialog until it receives a response. The CDP receive path sends
a negative response on that same session and tracks its request ID within the existing
response budget. This permits either response order without a nested wait. The local
notice contains no dialog text. Library clients retain explicit dialog control by default.

## Product boundaries

- Chrome owns web standards, JavaScript, network behavior, media, and sandboxing.
- TermGlide never reads or reuses a normal Chrome profile.
- Only local loopback CDP endpoints created by the supervised process are accepted.
- Screenshots, DOM, accessibility data, events, and output are bounded by explicit quotas.
- Interactive mode uses button/wheel mouse capture without pointer-motion flooding.
- The terminal renderer retains a last accepted frame and publishes only validated complete output.
