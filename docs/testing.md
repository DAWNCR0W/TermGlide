# Testing

## Complete local gate

Run these commands from the repository root with Rust `1.92.0`:

```console
cargo fmt --all -- --check
cargo check --locked --workspace --all-targets
cargo test --locked --workspace --all-targets
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo build --locked --release -p termglide
```

The integration tests use local loopback fixtures. Tests that require Chrome return without running
when no executable is discovered, so a green test command alone does not prove browser readiness.

Both Ubuntu jobs and Windows quality run `bash .github/scripts/check-chrome.sh` to require working Chrome.
A cold-start timeout gets one more attempt with a new temporary profile. Other startup
errors stop immediately. The tests themselves run once. The Chrome integration check
is required for promotion to main. On macOS run `bash .github/scripts/test-sign-macos.sh`
to test signing with mock tools and no distribution credentials.

The quality and release workflows both run the local packaging action. It checks
the archive contents, checksum, executable bytes, CLI version and help on the
target operating system. On Linux and Windows, quality jobs also use the extracted
application to read the built-in demo and verify English and Korean page text.
To repeat the browser check with an extracted executable, run
`./termglide --ui-language ko --reader --demo | grep '그림과 한글'`.

## Dependency checks

Before publishing, use [cargo-audit](https://rustsec.org/) with a current advisory
database. Run `cargo audit --deny warnings` from the repository root to check
`Cargo.lock`, including transitive dependencies and yanked releases. Check the
maintained Rust version with `cargo check --locked --workspace --all-targets`
after updating dependency versions.

## Browser runtime check

Run the public diagnostic and confirm `external_chrome.status` is `ready`:

```console
./target/release/termglide doctor
```

Then run a real interactive PTY smoke against a local data URL:

```console
./target/release/termglide \
  'data:text/html,<title>TermGlide 1.2</title><body>TermGlide 1.2</body>'
```

Verify that a frame appears, input and resize work, `Ctrl-C` exits, the terminal is restored, the
Chrome child exits, and its temporary profile is removed.

For the focused renderer journey:

```console
env -u NO_COLOR TERM=xterm-256color cargo test --locked -p termglide \
  --test external_terminal_backend_matrix_chrome \
  external_terminal_backend_matrix_chrome -- --exact --nocapture
```

## Interactive regression checks

Run the local Chrome tests for editable fields, address input, link filtering, delayed
JavaScript paints and text extraction.

```console
cargo test --locked -p termglide --test external_interactive_controls_chrome --test external_cli_dom
```

For a manual session, open a page on a local HTTP server with two links, a text field
and enough text to scroll. Confirm that typing `gl+-rf` in the field leaves the page open.
Use `Ctrl-L` to paste a second URL, edit it, then cancel. Check that no pasted text reached
the field. Use `F2` to search the reader with `/`, resize the terminal and check that the
match stays visible. Press `Esc`, open the link picker with `F3`, filter and follow a link.
On a page with no focused editor, verify `[` and `]` restore the expected documents.
Check `Ctrl-C` and terminal restoration from each panel.

## Graphics and tab checks

```console
cargo test --locked -p termglide --test multi_tab_chrome --test live_terminal_chrome
cargo test --locked -p tg-terminal --lib
./target/release/termglide --renderer hybrid "file://$PWD/docs/demo.html"
```

Click **Change sky**, then try the reader, command palette and link picker. Repeat with
`--renderer kitty` or `--renderer sixel` in a compatible terminal. Resize the terminal,
switch to a second tab, then switch back and check that the new sky is still visible.
No graphics should remain after quitting. To test lazy loading, start with a second
`--tab` URL on a local HTTP server and observe that its request arrives only after
selecting that tab.

The live terminal test is Unix-only. It uses an actual PTY and local Chrome, checks
protocol framing, image cleanup, Korean text, keyboard and mouse updates, and terminal
restoration. It does not require a graphical desktop or a separate emulator installation.

## Scripted outputs

```console
cargo test --locked -p termglide --test external_cli_dom --test external_cli_inspect_chrome
cargo test --locked -p termglide --test external_cli_limits --test external_cli_recovery_chrome
cargo test --locked -p tg-browser --test loopback_http
```

The CLI fixtures exercise delayed selectors, extraction with a hidden first match,
Unicode Markdown, full-page PNG dimensions and preservation of a previous file on
quota failure. Unix tests send SIGTERM to a CLI child while its HTTP request is
pending and check profile removal. Chrome tests use local documents and loopback
servers. Idle speculative connections must not hold up a real page request.

## Background resource checks

Use `--freeze-background` with two tabs, edit a local form, switch tabs and return.
Confirm the first document resumes with the same field value. Open **Unload inactive
tabs** from the command palette, cancel and verify that both documents remain intact.
Repeat with disposable pages and confirm with `Y`. The selected tab must keep its
state. A tab marked idle must reopen from its original URL when selected.
