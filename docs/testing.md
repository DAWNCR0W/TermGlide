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

## Browser runtime check

Run the public diagnostic and confirm `external_chrome.status` is `ready`:

```console
./target/release/termglide doctor
```

Then run a real interactive PTY smoke against a local data URL:

```console
./target/release/termglide \
  'data:text/html,<title>TermGlide 1.0</title><body>TermGlide 1.0</body>'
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
