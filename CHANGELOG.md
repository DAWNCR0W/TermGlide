# Changelog

All notable changes to TermGlide are recorded here. The project follows Semantic Versioning.

## Unreleased

### Security

- Update `serde_json` and `url` to patched releases, and refresh the locked
  `rustix`, Serde, `chacha20` and `pin-project-lite` versions.

### Added

- Switch between English and Korean controls with `Ctrl-K`, or start in Korean
  with `--ui-language ko`. Follow the [Korean guide](README.ko.md) for a walkthrough.
- Toggle between recent tabs with `Alt-0`, reorder tabs with `Ctrl-Shift-PageUp/Down`,
  and use the command palette to duplicate a URL or search by host.
- Save a viewport or full-page PNG, dump Markdown or links, and use CSS selectors
  to wait for dynamic content or extract a single visible region.
- Inspect the loaded page's title, HTTP status and dimensions without taking a screenshot.
  Structured outputs use a 1280 × 800 viewport unless overridden.
- Search the graphical page with `Ctrl-F`, including words across inline tags.
- Open a built-in offline demo with `--demo` or `F7`. Use the local command menu
  before launching Chrome.
- Coalesce automatic redraws to the newest available frame. Use `--max-fps` to set
  an interactive update budget for animations.
- Press `h` or `F6` to click visible controls by typing short labels. Use `Tab` and
  `Alt-Enter` to open a highlighted web link in another tab.
- Select the current web address with `Ctrl-L` and recall this tab's earlier URLs
  with the arrow keys. Use `g` for an empty address field.
- Jump between headings in the reader, browse the outline with `o`, and refresh
  text in place with `Ctrl-R`. Search highlights the selected phrase across wrapped lines.
- Select a browser with the `TERMGLIDE_BROWSER` environment variable.

### Fixed

- Recover the final animation frame after a slow terminal or a suspended client
  falls behind Chrome's live image stream.
- Verify temporary directory removal after slow filesystem operations. Check
  both browser directories during the same quiet period to reduce exit latency.
- Keep hybrid text readable on 16-color and monochrome terminals. Let narrow
  runs of Korean text use nearby blank space. Match page colors to the nearest
  fixed 256-color cube entry or gray level.
- Avoid screenshot stalls in small terminals and keep the demo's button visible
  in compact layouts. Preserve exact CSS viewport and screenshot dimensions.
- Keep forms and tabs open after a rejected paste. Handle Ctrl-C after a burst of
  input while a page is waiting for a server response.
- Restore the previous reader or filtered link list when closing a panel. Support
  mouse selection and multi-word filtering by label, origin and path.
- Keep labels that fit inside menus readable in hybrid mode. Decode non-interlaced
  screenshots directly into the output surface a row at a time.
- Stop Chrome and clean up temporary profiles when a scripted command is interrupted.
  Keep terminal control sequences in HTML out of interactive output.
- Show readable page content while slow resources are loading. Respond to `Ctrl-C`
  during browser startup and navigation, including an unanswered HTTP request.
- Measure terminal text and read page content in an isolated execution context so
  site-specific replacements for DOM methods do not break the renderer.
- Closing a child tab returns to its live opener. Tab titles update after navigation
  and the command palette prioritizes contiguous search phrases.

## [1.2.0] - 2026-12-29

### Added

- Pause inactive page tasks with `--freeze-background`, or unload inactive tabs from
  the command palette after confirming that unsaved state may be discarded.
- Set `TERMGLIDE_CELL_SIZE` to correct missing pixel measurements. Prefer the current
  terminal type when inherited graphics hints disagree.

### Fixed

- Render translated, scaled and partially clipped text more reliably in hybrid mode.
  Keep obscured labels graphical when their visibility is uncertain.
- Dismiss blocking JavaScript dialogs without confirming actions or entering text.
- Improve cold Chrome startup diagnostics and isolate test connection deadlines
  from simulated timeouts.

### Build and distribution

- Update base64 and compatible Rust dependencies, the Rust installer and the GitHub
  Release action.
- Add optional Developer ID signing and notarization for future macOS builds.
  The 1.2.0 Apple Silicon executable retains its ad-hoc signature without notarization.

## [1.1.0] - 2026-12-29

### Added

- Add hybrid text over graphics, Kitty PNG and Sixel rendering with updates to changed bands.
- Browse multiple tabs, open a command palette with Ctrl-K and restore recently closed URLs.
- Start the address prompt without Chrome, load extra tabs on demand and stream changes from the foreground page.
- Read and search wrapped page text with `r`, filter web links with `f`, and use `[` or `]` for history.
- Start with `--reader` or use `dump --format text` for bounded plain-text output.

### Fixed

- Keep printable shortcuts in focused editors and support Unicode editing and paste in the address bar.
- Refresh delayed page updates, reserve the status row for controls, and reduce redundant ANSI output.

### Dependencies

- Update rustls to 0.23.46 and rustls-webpki to 0.103.16.

## [1.0.0] - 2026-08-06

### Added

- Supervised local Chrome/Chromium discovery, isolated launch, CDP control, crash detection, and
  temporary-profile cleanup.
- Interactive terminal browsing with keyboard, mouse, address-bar, reload, zoom, resize, and
  cancellation handling.
- Cell, half-block, quadrant, and braille screenshot projection with bounded decoding and output.
- `doctor`, `inspect`, `snapshot`, and `dump` automation commands.
- DOM, accessibility-tree, proxy, user-agent, viewport, image, JavaScript, and resource-limit
  controls.

[1.2.0]: https://github.com/DAWNCR0W/TermGlide/releases/tag/v1.2.0
[1.1.0]: https://github.com/DAWNCR0W/TermGlide/releases/tag/v1.1.0
[1.0.0]: https://github.com/DAWNCR0W/TermGlide/releases/tag/v1.0.0
