# ez: Roadmap

Status legend: ✅ done · 🟡 partial · ⬜ not started

## Phase 1: Foundation (MVP)

| Feature | Status | Notes |
|---|---|---|
| Cargo workspace with layered crates | ✅ | see `ARCHITECTURE.md` |
| Rope document model, transactions, undo/redo groups | ✅ | `ez-core` |
| Multi-cursor selection model | ✅ | Ctrl/Alt+click adds a cursor; Alt-n (Vim) / Ctrl-d (Mouse) adds the next match |
| Vim engine: modes, motions, operators, text objects, counts | ✅ | |
| Vim registers, macros, dot-repeat | ✅ | |
| Standard (mouse-first) key engine | ✅ | |
| Vim / Mouse / Hybrid toggle | ✅ | F2, Ctrl+Shift+M, `:mode` |
| Mouse: click, drag-select, double-click word, wheel, clickable tabs/tree/palette, drag-to-resize sidebar and splits | ✅ | |
| File explorer with create/rename/delete | ✅ | |
| Tabs per pane, vertical/horizontal splits | ✅ | |
| Command palette (`:` with fuzzy completion, F1 palette) and command history | ✅ | |
| Fuzzy file finder (Ctrl-P) | ✅ | |
| In-file regex search, `:s` and `:%s` substitution | ✅ | |
| tree-sitter syntax highlighting for all target languages | ✅ | files > 4 MB are not highlighted |
| Buffer-word autocomplete popup | ✅ | merged with LSP items since Phase 2 |
| Layered TOML config, workspace settings, recent projects | ✅ | |
| System clipboard (`wl-copy`, `xclip`, OSC 52) | ✅ | |
| Grapheme-cluster-aware cursor movement | ✅ | `h l x $`, inclusive ranges and clicks treat a cluster (e + accent, emoji sequences) as one character; positions stay char indices |
| Incremental tree-sitter parsing on a worker thread | ✅ | the UI never parses; only the changed region is re-highlighted |
| Comment toggling (`gcc`, Ctrl-/) | ✅ | `gc{motion}`, `gcc`, Visual `gc`, Ctrl-/ in Mouse mode; tokens from `ez-syntax::LANGUAGES` |
| Marks, jump list, block-visual mode | ✅ | local marks live in `Document`; global marks (`m{A-Z}`, per session) and the jump list are engine effects stored by the TUI (`jumps.rs`); `:{n}`, go to definition and search-result jumps are recorded too |
| Dot-repeat of Visual-mode changes | ✅ | repeats on an area of the same size at the cursor |
| Soft wrap | ✅ | `:set wrap` / `editor.wrap`; breaks at blanks; `j k` move by buffer line |

## Phase 2: Developer tooling

| Feature | Status | Notes |
|---|---|---|
| `ez-lsp`: completion, hover, signature help, definition/references/implementation, rename, diagnostics, code actions, formatting | ✅ | servers are found on `PATH`; `:lsp` shows what is running and what can be installed |
| LSP semantic tokens | ✅ | identifiers (types, functions, parameters, properties, macros, constants) are coloured by the server over tree-sitter highlighting |
| LSP incremental sync | ✅ | the document change log is replayed as ranged `didChange` events; full text when a server needs it or the log is too old |
| Code folding | ✅ | `zc zo za zR zM`, gutter click; ranges from the language server (`foldingRange`), else the syntax tree, else indentation |
| Project-wide search and replace | ✅ | Alt-F sidebar: regex, case, whole word, include/exclude globs, replace preview; unsaved buffers are searched as shown |
| `ez-git`: status, line/hunk staging, diff, commit/amend, branches, log graph, stash, cherry-pick, revert, reset, merge/rebase, conflict resolution, remotes, push/pull/fetch | ✅ | Alt-G screen, gutter signs, `]c [c`, `:blame` |
| GitHub pull requests (list, checkout, merge, review, create) | ✅ | through the `gh` CLI; needs `gh auth login` |
| `ez-term`: multiple PTY terminals, splits, shell selection, searchable scrollback | ✅ | Alt-T |
| `ez-tasks`: ecosystem detection (Maven/Gradle/uv/pip/composer/npm/pnpm/yarn/Cargo/CMake/Make) + `.ez/tasks.toml` | ✅ | `:task`, `:taskinit`; tasks run in a terminal tab |
| Bottom panel (Problems, Output, Terminal) | ✅ | Alt-J; git changes live in the Alt-G screen |

## Phase 3: Advanced IDE
| Feature | Status |
|---|---|
| `ez-dap` debugging: breakpoints, conditional breakpoints, stepping, variables, watch, call stack, attach | ✅ lldb-dap, gdb, debugpy, js-debug verified; codelldb, php-debug untested |
| `ez-templates`: project scaffolding (Spring Boot, FastAPI, Laravel, Angular, React+Vite, Next.js, CMake, infra) with variables, conditional files and git init | ✅ |
| Database explorer (PostgreSQL, MySQL/MariaDB, SQLite, MongoDB) | ✅ SQLite and PostgreSQL verified; MySQL/MariaDB and MongoDB (via `mongosh`) untested against a server |
| API client (collections, environments, cURL and OpenAPI import) | ✅ also Postman import and response chaining |
| Docker / Compose manager and environment profiles | ✅ |
| Workspace session persistence (open files, cursors, layout, terminals, AI context) | ✅ AI context comes with Phase 4 |

## Phase 4: AI
| Feature | Status |
|---|---|
| Provider-independent `ez-ai` (Anthropic, OpenAI-compatible, Ollama) | ⬜ |
| AI panel with modes: Ask, Explain, Edit, Generate, Refactor, Debug, Review, Agent | ⬜ |
| Context picker, `.aiignore`, token estimation, per-project history | ⬜ |
| Agent mode: plan → edit → run tests → present a diff → wait for approval | ⬜ |
| Accept/reject staged transactions per hunk | ⬜ |

## Phase 5: Ecosystem
| Feature | Status |
|---|---|
| Plugin API (built-in trait first, then WASM) | ⬜ |
| Project intelligence engine and architecture graph | ⬜ |
| GitHub/GitLab PRs and reviews | ⬜ |
| Remote development over SSH | ⬜ |
| Themes, keybinding manager, workflow recorder, health dashboard | ⬜ |
