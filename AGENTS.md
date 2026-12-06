# Agent instructions for ez

ez is a terminal IDE in Rust (edition 2024). Read `docs/ARCHITECTURE.md` before
changing structure and `docs/ROADMAP.md` to see what phase a feature belongs to.

## Layering rules (do not break)

* `ez-core` has no workspace dependencies and knows nothing about terminals, Vim or mice.
* `ez-input` depends only on `ez-core`. Engines return `Effect`s for anything outside
  the document (commands, windows, scrolling, LSP requests); they never touch the UI.
* Service crates (`ez-syntax`, `ez-workspace`, `ez-config`, `ez-lsp`, `ez-git`, `ez-term`,
  `ez-tasks`, …) never depend on `ez-input` or `ez-tui`.
* `ez-tui` is the only crate that uses ratatui or crossterm. Use `ratatui::crossterm`
  (the re-export) rather than adding crossterm directly, to keep versions in lock-step.
* Every text change goes through `Document::apply` / `apply_with_selection` with a
  `Transaction`, so undo, multi-cursor and (later) LSP sync stay correct.
  `EditCtx::apply_with_cursors` is the usual helper.
* Positions are char indices into the rope. Lines are 0-based internally.

## Workflow

```sh
cargo build                          # debug build, binary at target/debug/ez
cargo test --workspace               # must pass
cargo clippy --workspace --all-targets   # must be warning-free
cargo fmt                            # rustfmt.toml: max_width = 120
```

* Vim behaviour is tested in `crates/ez-input/src/vim/tests.rs` with a harness where
  `|` marks the cursor: `assert_eq!(t("|foo bar", "dw"), "|bar")`. Add a test for any
  engine change, and check expectations against real Vim behaviour.
* For UI changes, run the binary inside tmux and inspect `tmux capture-pane -p`; mouse
  input can be injected as SGR sequences, e.g. `tmux send-keys -l $'\e[<0;40;5M'`.
* New ex commands: add a `CommandSpec` to `COMMANDS` in `crates/ez-tui/src/commands.rs`
  (it feeds completion and the palette) and handle it in `run_command`.
* New overlays: state in `ui.rs`, keys in `App::overlay_key`, drawing in `render.rs`,
  and register clickable rectangles in `app.hits` while drawing.
* Do not add placeholder features: unimplemented roadmap items stay out of the UI.
* Background work (LSP, git network, search, tasks) never blocks the UI thread: use
  `EventTx::spawn` / `EventTx::apply` in `crates/ez-tui/src/event.rs` to get results back.

## Conventions

* Errors shown to users use Vim's `E###:` wording where a Vim equivalent exists.
* Keep dependencies pinned in the root `Cargo.toml` `[workspace.dependencies]`.
* Do not write outside the project or the user's ez config/data dirs.
