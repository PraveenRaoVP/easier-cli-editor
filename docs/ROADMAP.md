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
| tree-sitter syntax highlighting for all target languages | ✅ | files > 128 KB re-highlight after a 150 ms typing pause; > 4 MB are not highlighted |
| Buffer-word autocomplete popup | ✅ | stand-in until LSP lands |
| Layered TOML config, workspace settings, recent projects | ✅ | |
| System clipboard (`wl-copy`, `xclip`, OSC 52) | ✅ | |
| Grapheme-cluster-aware cursor movement | ⬜ | currently char-based |
| Incremental tree-sitter parsing on a worker thread | ⬜ | removes the full re-parse per edit |
| Comment toggling (`gcc`, Ctrl-/) | ⬜ | comment tokens already in `ez-syntax::LANGUAGES` |
| Marks, jump list, block-visual mode | ⬜ | |
| Dot-repeat of Visual-mode changes | ⬜ | normal-mode changes repeat today |
| Soft wrap | ⬜ | |

## Phase 2: Developer tooling
| Feature | Status |
|---|---|
| `ez-lsp`: completion, hover, signature help, go to definition/references, rename, diagnostics, code actions, semantic tokens | ⬜ |
| Code folding (tree-sitter and LSP folding ranges) | ⬜ |
| Project-wide search and replace (ripgrep-style via `ignore` + `regex`) | ⬜ |
| `ez-git`: status, stage/unstage hunks, diff viewer, commit, branches, log graph, stash, cherry-pick, revert, merge/rebase, conflict UI, remotes, push/pull/fetch | ⬜ |
| `ez-term`: multiple PTY terminals, splits, shell selection, searchable output | ⬜ |
| `ez-tasks`: ecosystem detection (Maven/Gradle/uv/pip/composer/npm/pnpm/CMake) + `.ez/tasks.toml` | ⬜ |
| Bottom panel (Problems, Output, Terminal, Git Changes) | ⬜ |

## Phase 3: Advanced IDE
| Feature | Status |
|---|---|
| `ez-dap` debugging: breakpoints, conditional breakpoints, stepping, variables, watch, call stack, attach | ⬜ |
| `ez-templates`: project scaffolding (Spring Boot, FastAPI, Laravel, Angular, React+Vite, Next.js, CMake, infra) with variables, conditional files and git init | ⬜ |
| Database explorer (PostgreSQL, MySQL/MariaDB, SQLite, MongoDB) | ⬜ |
| API client (collections, environments, cURL and OpenAPI import) | ⬜ |
| Docker / Compose manager and environment profiles | ⬜ |
| Workspace session persistence (open files, cursors, layout, terminals, AI context) | ⬜ |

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
