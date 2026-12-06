# Contributing

Thanks for considering a contribution to the WWM MIDI Player.

## Development setup

Install [Rust](https://rustup.rs) (MSVC toolchain), [Git LFS](https://git-lfs.com)
and [Node.js](https://nodejs.org) (only for the UI preview), then:

```powershell
git clone https://github.com/KrapFey/wwm-midi-player.git
cd wwm-midi-player
git lfs pull          # TOH.sf2, the bundled SoundFont
pre-commit install    # optional: the repository's commit checks
```

Run the app from source:

```powershell
cd src-tauri
cargo run                       # the app; its data goes to dev-data/ in the repo
node ..\scripts\preview.mjs     # the UI in a normal browser with a mock backend, for UI work
```

The page files in `src/web/static` are embedded into the exe when it's built:
rebuild after editing them (the preview serves them live).

## Testing and linting

```powershell
cd src-tauri
cargo test                              # unit tests + Api scenarios (tests/api.rs)
cargo clippy --all-targets -- -D warnings
cargo fmt
```

`cargo test` covers the backend: the MIDI reader and timing, song analysis, the
playback engine (driven by a recording synth), keybindings, settings, playlists,
the updater, and the page-facing `Api` end to end (tests/api.rs, with a fake
shell). The HTML/CSS/JS in `src/web/static/` has no automated tests; check UI
changes in the app or the preview (`scripts/preview.mjs`; URL parameters set up
views - see `src/web/static/js/mock.js`).

## Making changes

1. Fork the repo and create a branch off `main`.
2. Keep pull requests focused on one feature or fix at a time.
3. Add or update tests for backend changes in `src-tauri/`.
4. Run `cargo test` and `cargo clippy` locally before pushing.
5. Write commit messages in the form `type: Short description` (e.g.
   `feat: Add seek support to the progress bar`, `fix: Correct octave
   folding for WWM notes`) — common types are `feat`, `fix`, `refactor`,
   `chore`, and `style`.
6. Open a pull request describing what changed and why, and how you tested
   it (screen recording/screenshots are appreciated for UI changes, since
   there's no automated GUI test suite to lean on).

## Project layout

See [CLAUDE.md](CLAUDE.md) for a full breakdown of the codebase layout and
how playback works internally — useful context before making non-trivial
changes.

## Reporting bugs / requesting features

Open a GitHub issue with steps to reproduce (for bugs) or the use case
you're trying to solve (for feature requests). For security issues, see
[SECURITY.md](SECURITY.md) instead of opening a public issue.

## Code of Conduct

This project follows a [Code of Conduct](CODE_OF_CONDUCT.md). By
participating, you're expected to uphold it.
