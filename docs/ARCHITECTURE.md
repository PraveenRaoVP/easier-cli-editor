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
│                      ez-lsp      language-server clients (stdio)        │
│                      ez-git      git CLI wrapper, diffs, gh PRs         │
│                      ez-term     PTY terminals + vt100 screen           │
│                      ez-tasks    task detection, .ez/tasks.toml         │
│                      (later)     ez-ai, ez-dap, ez-templates ...        │
└────────────────────────────────────────────────────────────────────────┘
```

Dependency direction is strictly downward. `ez-core` depends on nothing in the workspace.
`ez-input` depends only on `ez-core`. Service crates never depend on `ez-input` or `ez-tui`.

## ez-core

| Module        | Responsibility |
|---------------|----------------|
| `document`    | `Document`: a `ropey::Rope`, its path, language id, version counter, dirty flag, history, and a log of the last 256 applied transactions (`changes_since(version)`) so per-view state such as folds can follow edits. |
| `transaction` | `Transaction`: a sorted list of non-overlapping `Change { start, end, text }` in char offsets. Every mutation goes through `Document::apply`, so undo, highlighting invalidation and (later) LSP `didChange` all hook into one place. |
| `history`     | Linear undo/redo stack of transactions plus their inverse. Edits can be *grouped* (one Insert-mode session undoes as one step). |
| `selection`   | `Range { anchor, head }` and `Selection { ranges, primary }`. Multi-cursor is native: every operation maps over all ranges. |
| `movement`    | Pure functions over a rope: words, WORDs, lines, paragraphs, find-char, bracket matching, vertical movement with a sticky column. |
| `textobject`  | `iw aw iW aW i" a" i( a( i{ a{ i[ a[ i< a< ip ap` and so on. |
| `register`    | Named, numbered, unnamed and black-hole registers. `+` and `*` delegate to a `Clipboard` trait that the UI layer implements. |
| `search`      | Regex search forward and backward over a rope. |
| `key`         | `Key { code, mods }`: the UI-free input type. The TUI converts crossterm events into it. |
| `fold`        | Indent-based fold ranges anchored at char offsets, `Folds` (per view) and `FoldMap` for display-line navigation. |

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
  `AppEvent { Input, Lsp, Term, Syntax, Apply }`. LSP clients push `Lsp` events, terminals send a
  coalesced `Term` wake-up, and any background job (git network operations, project search,
  status refresh) finishes by sending an `Apply` closure that runs on the UI thread
  (`EventTx::spawn(work, done)`). After each batch of events `App::after_events` syncs open
  documents to language servers and refreshes git gutter signs, so the UI thread never blocks.
* **Rows**: `wrap.rs` maps buffer lines to screen rows (closed folds and soft wrap) for drawing,
  scrolling and mouse hits alike; `jumps.rs` holds the cross-file jump list and global marks.
* **Feature modules**: `lsp_ui.rs` (requests, diagnostics, completion cache), `git_ui.rs`
  (the git screen, gutter signs, conflicts), `term_ui.rs` (terminals and tasks), `search_ui.rs`
  (project search sidebar), `panel.rs` (Problems / Output / Terminal / Results / Debug / Console),
  `dap_ui.rs` (debugger), `db_ui.rs` (database sidebar and results grid), `http_ui.rs` (API client),
  `docker_ui.rs` (container screen and profiles), `template_ui.rs` (new-project wizard) and
  `session.rs` (workspace sessions) each extend `App` with an `impl` block and their own drawing
  function.
* **Layout**: the screen holds an optional sidebar (explorer, project search or databases), a tree of
  split panes (replaced by the git or Docker screen while it is open), an optional bottom panel, a status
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

* **ez-syntax**: language detection by file name, and tree-sitter grammars and highlight queries for
  Java, Python, PHP, JavaScript, TypeScript/TSX, C/C++, Rust, JSON, YAML, HTML, CSS, Bash and
  Markdown. A worker thread keeps a syntax tree per document, re-parses incrementally after
  edits and re-highlights only the changed region; `highlights()` never blocks (it returns the
  previous spans until the new ones arrive and a notifier wakes the UI through
  `AppEvent::Syntax`). The worker also computes fold ranges from the tree. Spans are char ranges
  tagged with a capture name; `ez-tui` maps capture names to colours through the theme and lays
  LSP semantic tokens over them.
* **ez-workspace**: a lazy file tree that respects `.gitignore`, file and folder
  create/rename/delete, a gitignore-aware file walker for the fuzzy finder (nucleo), and a
  recent-projects store.
* **ez-config**: `~/.config/ez/config.toml` overlaid by `<workspace>/.ez/settings.toml`.

## Developer-tooling services (Phase 2)

* **ez-lsp**: one client per (server, project root) over stdio, servers chosen per language
  from a priority list and found on `PATH`. Documents are synced from `App::after_events` with
  incremental `didChange` events built from the document's change log (full text as a fallback); responses and notifications arrive as `AppEvent::Lsp`. Edits from
  completion, rename, code actions and formatting are applied as `Transaction`s.
* **ez-git**: wraps the `git` CLI (porcelain v2 status, `--format` logs, unified diffs) and
  builds partial patches for hunk and line staging, discarding and unstaging, applied with `git apply`.
  Pull requests use the `gh` CLI. Network commands run in the background.
* **ez-term**: `portable-pty` plus a `vt100` parser; the TUI draws the parsed screen cells.
* **ez-tasks**: detects Maven, Gradle, npm/pnpm/yarn, uv/pip, composer, Cargo, CMake and Make
  projects and merges `.ez/tasks.toml`; tasks run in terminal tabs.
* **ez-workspace::search**: gitignore-aware project search and replace (`ignore` + `regex`).

## Advanced IDE services (Phase 3)

* **ez-dap**: a Debug Adapter Protocol client in the style of ez-lsp (reader/writer threads, no
  async runtime). A `DapSession` keeps typed session state (threads, stacks, breakpoints,
  output) and reports `DapEvent`s through a callback that `dap_ui.rs` forwards as `Apply`
  closures. Launch configurations come from `.ez/launch.toml`, `.vscode/launch.json` or
  per-language defaults; adapters (lldb-dap, gdb, codelldb, debugpy, js-debug, php-debug) are
  found on `PATH` or in `~/.local/share/ez/dap`. Lines are 0-based on the API side.
* **ez-templates**: templates are folders with a `template.toml` (variables with defaults,
  validation and conditions, conditional files, post-create steps); built-ins are embedded,
  user and workspace templates override them. `plan()` renders everything in memory and
  reports conflicts before `generate()` writes files and runs `git init`.
* **ez-db**: a `Connection` trait over SQLite (rusqlite, bundled), PostgreSQL (`postgres` with
  rustls), MySQL/MariaDB (`mysql`) and MongoDB (`mongosh`). Statement splitting and
  classification (read / write / schema, missing `WHERE`, destructive) drive the confirmation
  dialogs; results export to CSV, JSON or SQL inserts. Each live connection sits behind a mutex
  and is used only from worker threads.
* **ez-http**: parses `.http` files, resolves variables, environments and chained responses,
  sends requests with ureq on a worker thread, and converts cURL, OpenAPI and Postman.
* **ez-docker**: the `docker`/`podman` CLI (JSON output) for containers, images, volumes and
  networks, compose discovery and actions, and environment profiles from `.ez/profiles.toml`.

## Future subsystems (planned interfaces)

| Subsystem | Crate | Protocol / tool | Talks to UI through |
|-----------|-------|-----------------|---------------------|
| AI | `ez-ai` | Provider trait: Anthropic, OpenAI-compatible, Ollama | AI panel; edits arrive as `Transaction`s staged for accept/reject |
| Project intelligence | `ez-intel` | tree-sitter queries per framework (Spring, FastAPI, Laravel, Angular, React) | Architecture graph panel |
| Plugins | `ez-plugin` | Built-in trait first, WASM (wasmtime) later | Command registry, panels |

Because every edit is a `Transaction`, AI agent edits, LSP code actions, rename-symbol and
template generation can all be previewed as diffs and accepted or rejected through one
mechanism.
