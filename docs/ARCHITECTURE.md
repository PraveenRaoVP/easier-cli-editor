# ez: Architecture

ez is a local-first, terminal-native IDE. The design follows one rule above all others:

> **The document model, the interaction engines and the terminal UI are independent layers.**
> No editing logic lives in the UI, and no UI type leaks into the editing core.

That rule lets Vim keys, standard keys and the mouse all drive the *same* document and selection
model, and it lets future front-ends (a GUI, a headless agent, a test harness) reuse everything
except `ez-tui`.

## Layers

```
┌────────────────────────────────────────────────────────────────────────┐
│ Presentation         ez-tui      ratatui rendering, crossterm events,   │
│                                  layout tree, hit-testing, overlays     │
├────────────────────────────────────────────────────────────────────────┤
│ Interaction          ez-input    Vim modal engine, Standard (mouse-     │
│                                  first) engine, Effect protocol         │
├────────────────────────────────────────────────────────────────────────┤
│ Core                 ez-core     Rope document, transactions, undo      │
│                                  tree, selections and multi-cursor,     │
│                                  movements, text objects, registers,    │
│                                  search, UI-free key type               │
├────────────────────────────────────────────────────────────────────────┤
│ Services             ez-syntax   tree-sitter highlighting               │
│                      ez-workspace file tree, file ops, fuzzy finder,    │
│                                  recent projects                        │
│                      ez-config   layered TOML settings                  │
│                      (Phase 2+)  ez-lsp, ez-git, ez-term, ez-tasks,     │
│                                  ez-ai, ez-dap, ez-templates ...        │
└────────────────────────────────────────────────────────────────────────┘
```

Dependency direction is strictly downward. `ez-core` depends on nothing in the workspace.
`ez-input` depends only on `ez-core`. Service crates never depend on `ez-input` or `ez-tui`.

## ez-core

| Module        | Responsibility |
|---------------|----------------|
| `document`    | `Document`: a `ropey::Rope`, its path, language id, version counter, dirty flag, history. |
| `transaction` | `Transaction`: a sorted list of non-overlapping `Change { start, end, text }` in char offsets. Every mutation goes through `Document::apply`, so undo, highlighting invalidation and (later) LSP `didChange` all hook into one place. |
| `history`     | Linear undo/redo stack of transactions plus their inverse. Edits can be *grouped* (one Insert-mode session undoes as one step). |
| `selection`   | `Range { anchor, head }` and `Selection { ranges, primary }`. Multi-cursor is native: every operation maps over all ranges. |
| `movement`    | Pure functions over a rope: words, WORDs, lines, paragraphs, find-char, bracket matching, vertical movement with a sticky column. |
| `textobject`  | `iw aw iW aW i" a" i( a( i{ a{ i[ a[ i< a< ip ap` and so on. |
| `register`    | Named, numbered, unnamed and black-hole registers. `+` and `*` delegate to a `Clipboard` trait that the UI layer implements. |
| `search`      | Regex search forward and backward over a rope. |
| `key`         | `Key { code, mods }`: the UI-free input type. The TUI converts crossterm events into it. |

Positions are **char indices** into the rope. Grapheme-cluster awareness is a later refinement
(see the roadmap). Lines are 0-based internally and 1-based in the UI.

## ez-input: interaction engines

Both engines implement:

```rust
pub trait InputEngine {
    fn handle_key(&mut self, key: Key, ctx: &mut EditCtx) -> Vec<Effect>;
    fn mode(&self) -> ModeLabel;
    fn pending(&self) -> String;     // e.g. "2d" while an operator waits for a motion
}
```

`EditCtx` borrows a document, its view's selection, the registers and the viewport height. The
engine mutates those directly through core APIs and returns **effects** for anything outside
its reach: open the command line, save, quit, split, focus the next window, scroll the
viewport, show a message, trigger completion, and so on. The TUI interprets effects. This keeps
the engines testable without a terminal: the test suite feeds key strings into the engine and
asserts on the resulting text and cursor.

### Vim engine (`ez-input::vim`)

A real modal engine, not a table of shortcuts:

* **Modes**: Normal, Insert, Replace, Visual, Visual-Line, plus an operator-pending sub-state.
  Command-line mode is an effect handled by the TUI's command palette.
* **Grammar**: `["x][count]operator[count](motion | textobject)`, or `[count]action`.
  Counts multiply (`2d3w` deletes 6 words).
* **Operators**: `d c y > < gu gU g~ =`(placeholder).
* **Motions**: `h j k l w b e ge W B E gE 0 ^ $ gg G f F t T ; , % { } H M L n N * #`.
* **Text objects**: everything in `ez-core::textobject`.
* **Registers**: `"a`–`"z`, `"A`–`"Z` (append), `"0`–`"9`, `""`, `"_`, `"+`, `"*`.
* **Macros**: `q{reg}` … `q`, `@{reg}`, `@@`. Recorded as key sequences and replayed through
  the same engine, so a macro behaves exactly like typing.
* **Dot repeat**: the keys of the last change, including text typed in Insert mode, are
  recorded and replayed.
* **Undo/redo**: `u`, `Ctrl-r`; each Insert session is one undo group.

### Standard engine (`ez-input::standard`)

Non-modal, for mouse-first use: typing inserts, arrows move, Shift+arrows select, Ctrl+arrows
move by word, Ctrl-S/Z/Y/C/X/V/A/F work as in a GUI editor.

### Interaction modes

| Mode   | Keyboard engine | Mouse capture | Mouse behaviour |
|--------|-----------------|---------------|-----------------|
| Vim    | Vim             | off           | Terminal-native selection; ez ignores the mouse. |
| Mouse  | Standard        | on            | Click places the cursor, drag selects, double-click selects a word, Ctrl+click adds a cursor, wheel scrolls, everything clickable. |
| Hybrid | Vim             | on            | Same as Mouse, except a drag-selection enters Visual mode so Vim operators apply to it. **Default.** |

Toggle: **Ctrl+Shift+M** (needs a terminal with the kitty keyboard protocol: kitty, ghostty,
foot, WezTerm, Alacritty 0.13+), **F2** everywhere, or `:mode vim|mouse|hybrid`.

## ez-tui

* **Event loop**: a reader thread forwards crossterm events into an `mpsc` channel of
  `AppEvent`. LSP, PTY, git and AI workers will push into the same channel later, so the UI
  thread never blocks.
* **Layout**: the screen holds an optional explorer sidebar, a tree of split panes, a status
  line and a command line. Every pane owns its own tabs (`View`s), and each `View` holds a
  selection and a scroll offset onto a shared `Document`, so the same file can be open in two
  panes.
* **Hit-testing**: rendering records the screen rectangle of every clickable element (tabs,
  tab close buttons, pane bodies, explorer rows, split borders, palette entries) in a
  `HitMap`. Mouse events are resolved against the previous frame's `HitMap`.
* **Overlays**: the command palette (`:` and F1), the file finder (Ctrl-P), prompts (new
  file, rename) and confirm dialogs. All of them are keyboard- and mouse-operable.
* **Terminal capabilities**: SGR mouse reporting via crossterm, kitty keyboard enhancement
  when the terminal supports it, cursor shape changes per mode, and OSC 52 clipboard as a
  fallback when `wl-copy` and `xclip` are unavailable. A panic hook always restores the terminal.

## Services

* **ez-syntax**: language detection by file name, and tree-sitter-highlight configurations for
  Java, Python, PHP, JavaScript, TypeScript/TSX, C/C++, Rust, JSON, YAML, HTML, CSS, Bash and
  Markdown. Highlights are cached per `(document, version)` and exposed as char ranges tagged
  with a capture name. `ez-tui` maps capture names to colours through the theme.
* **ez-workspace**: a lazy file tree that respects `.gitignore`, file and folder
  create/rename/delete, a gitignore-aware file walker for the fuzzy finder (nucleo), and a
  recent-projects store.
* **ez-config**: `~/.config/ez/config.toml` overlaid by `<workspace>/.ez/settings.toml`.

## Future subsystems (planned interfaces)

| Subsystem | Crate | Protocol / tool | Talks to UI through |
|-----------|-------|-----------------|---------------------|
| Language intelligence | `ez-lsp` | LSP over stdio (jdtls, basedpyright, intelephense, typescript-language-server, angular-ls, clangd, rust-analyzer) | `AppEvent::Lsp` and transactions that produce `didChange` |
| Git | `ez-git` | `git` CLI (porcelain v2, `--format` logs) | `AppEvent::Git`, Git panel |
| Terminal | `ez-term` | `portable-pty` + a VT parser (`vt100` / `alacritty_terminal`) | `AppEvent::Pty` |
| Tasks | `ez-tasks` | Ecosystem detection + `.ez/tasks.toml` | Output panel |
| AI | `ez-ai` | Provider trait: Anthropic, OpenAI-compatible, Ollama | AI panel; edits arrive as `Transaction`s staged for accept/reject |
| Debug | `ez-dap` | DAP (java-debug, debugpy, codelldb, vscode-js-debug, xdebug) | Debug panel |
| Templates | `ez-templates` | TOML manifests + variable substitution | Wizard overlay |
| Project intelligence | `ez-intel` | tree-sitter queries per framework (Spring, FastAPI, Laravel, Angular, React) | Architecture graph panel |
| Plugins | `ez-plugin` | Built-in trait first, WASM (wasmtime) later | Command registry, panels |

Because every edit is a `Transaction`, AI agent edits, LSP code actions, rename-symbol and
template generation can all be previewed as diffs and accepted or rejected through one
mechanism.
