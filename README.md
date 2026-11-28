# lsp-tools

**Give your coding agent a compiler.**

Your agent can edit 84 file types. Without a language server it edits blind: it
writes code, says "done", and the error shows up in your terminal ten seconds
later. `lsp-tools` puts a real LSP check in front of every edit and after every
write.

Three pieces, one stack:

| Binary | Language | Role |
|---|---|---|
| `lsp-daemon` | Bun / TypeScript | keeps language servers warm; one process per (server, project root) |
| `lsp-diag` | Bun / TypeScript | CLI: diagnostics for a file, warm or cold |
| `lsp-gate` | Rust | `PreToolUse` / `PostToolUse` hook for OpenCode and Claude Code |

```
agent ──Edit──► lsp-gate gate ──► lsp-diag ──► lsp-daemon ──► language server
                      │                              (warm, ~1 ms when cached)
                      └── deny only when the server itself is broken
agent ◄─Edit─── lsp-gate hook ◄── diagnostics as additionalContext
```

## Why this exists

- **84 extensions, 42 servers, one registry.** `servers.json` is a plain map of
  server → command → extension → language. No MCP, no editor, no per-language
  glue.
- **Warm beats cold by 3–5×.** Cold start is 3–5 s per call (server bootstrap +
  project load). The daemon keeps the server alive, so repeated checks only send
  `didOpen` / `didChange`. `lsp-gate` also caches a healthy verdict per
  extension for 10 minutes, so most edits cost ~1 ms.
- **Fail-closed, but not stupid.** The gate denies only when the LSP
  infrastructure is broken. If the target file already contains errors, it lets
  the corrective edit through — otherwise the edit that fixes the error would be
  refused forever.
- **Nothing sleeps forever.** Idle servers are killed after 10 minutes; the
  daemon exits ~1 minute after the last one. `lsp-gate status` shows what is
  awake, `lsp-gate sleep` puts everything to sleep now.

## Install

Requirements: [Bun](https://bun.sh) ≥ 1.2 and Rust ≥ 1.75. Plus the language
servers you actually want (`pyright`, `rust-analyzer`, `typescript-language-server`,
`gopls`, `clangd`, …) on `PATH`.

```bash
git clone https://github.com/Enigmancrack/lsp-tools
cd lsp-tools
./install.sh
```

The installer puts:

```
~/.local/bin/lsp-diag              symlink to the client
~/.local/bin/lsp-gate              compiled Rust hook
~/.local/share/lsp-tools/          lsp-daemon.ts, lsp-diag.ts, node_modules
~/.config/lsp-tools/servers.json   server registry (never overwritten)
```

## Use

```bash
lsp-diag src/main.rs               # diagnostics; exit 1 = errors found
lsp-diag --list                    # every configured server + extensions
lsp-diag --server rust src/main.rs # force a server
lsp-diag --no-daemon src/main.rs   # cold path (debugging / A-B)
lsp-gate status                    # which servers are warm
lsp-gate sleep                     # put every server to sleep now
```

## Hook wiring

The stdin/stdout contract is the same one Claude Code uses:
`hook_event_name`, `tool_name`, `tool_input.file_path` in, a JSON decision out.

**Claude Code** (`~/.claude/settings.json`):

```json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Edit|Write|MultiEdit|NotebookEdit",
        "hooks": [{ "type": "command", "command": "lsp-gate gate" }]
      }
    ],
    "PostToolUse": [
      {
        "matcher": "Edit|Write|MultiEdit|NotebookEdit",
        "hooks": [{ "type": "command", "command": "lsp-gate hook" }]
      }
    ]
  }
}
```

**OpenCode**: register the same two commands as `PreToolUse` / `PostToolUse`
hooks in your plugin or config. The gate reads the hook JSON from stdin and
writes `hookSpecificOutput` to stdout; it does not care which agent sent it.

## Configuration

`~/.config/lsp-tools/servers.json`:

```json
{
  "rust": {
    "command": "rust-analyzer",
    "args": [],
    "extensionToLanguage": { ".rs": "rust" }
  },
  "typescript": {
    "command": "typescript-language-server",
    "args": ["--stdio"],
    "extensionToLanguage": { ".ts": "typescript", ".tsx": "typescriptreact" }
  }
}
```

Use bare command names (`rust-analyzer`, not `/home/you/.../rust-analyzer`)
so the registry stays portable. Commands are resolved through `PATH`.

Environment variables:

| Variable | Default | Meaning |
|---|---|---|
| `LSP_JSON` | `~/.config/lsp-tools/servers.json` | server registry |
| `LSP_DIAG` | `~/.local/bin/lsp-diag` | client used by the gate |
| `LSP_SOCKET` | `~/.local/share/lsp-tools/lsp-daemon.sock` | warm daemon socket |
| `LSP_TIMEOUT_MS` | `30000` | first-diagnostics timeout |
| `LSP_GRACE_MS` | `1200` | extra wait for project-wide diagnostics |
| `LSP_DAEMON_IDLE_MS` | `600000` | kill an idle server after this |
| `LSP_DAEMON_LINGER_MS` | `60000` | daemon exits this long after the pool empties |
| `LSP_NO_DAEMON` | unset | `1` = always use the cold path |
| `OC_LSP_GATE_TTL` | `600` | seconds a healthy verdict is cached |
| `LSP_GATE` | unset | `off` / `0` / `false` disables the gate |

## Bundled servers

| Server | Extensions |
|---|---|
| `ansible` | `.yaml`, `.yml` |
| `asm-lsp` | `.asm`, `.s` |
| `astro` | `.astro` |
| `basedpyright` | `.py`, `.pyi` |
| `bash` | `.bash`, `.sh` |
| `biome` | `.json5`, `.jsonc` |
| `clangd` | `.c`, `.cc`, `.cpp`, `.cxx`, `.h`, `.hh`, `.hpp` |
| `clojure-lsp` | `.clj`, `.cljc`, `.cljs`, `.edn` |
| `csharp` | `.cs` |
| `css` | `.css`, `.less`, `.sass`, `.scss` |
| `css-language-server` | `.css`, `.less`, `.sass`, `.scss` |
| `docker-langserver` | `.containerfile`, `.dockerfile` |
| `esbonio` | `.rest`, `.rst` |
| `eslint` | `.cjs`, `.js`, `.jsx`, `.mjs`, `.svelte`, `.ts`, `.tsx`, `.vue` |
| `fortls` | `.f`, `.f03`, `.f08`, `.f77`, `.f90`, `.f95`, `.for` |
| `gopls` | `.go` |
| `html` | `.htm`, `.html` |
| `jdtls` | `.java` |
| `jedi-language-server` | `.py`, `.pyi` |
| `json` | `.json` |
| `lua` | `.lua` |
| `markdown` | `.markdown`, `.md`, `.mdc`, `.mdown`, `.mkd` |
| `marksman` | `.mdx` |
| `perlnavigator` | `.pl`, `.pm`, `.t` |
| `php` | `.php` |
| `prisma` | `.prisma` |
| `pylsp` | `.py`, `.pyi` |
| `pyright` | `.py`, `.pyi` |
| `rust` | `.rs` |
| `sqls` | `.sql` |
| `svelte` | `.svelte` |
| `tailwindcss` | `.css`, `.htm`, `.html`, `.js`, `.jsx`, `.less`, `.scss`, `.svelte`, `.ts`, `.tsx`, `.vue` |
| `taplo` | `.toml` |
| `terraform` | `.tf`, `.tfvars` |
| `texlab` | `.bib`, `.cls`, `.ltx`, `.sty`, `.tex` |
| `ty` | `.py`, `.pyi` |
| `typescript` | `.cjs`, `.js`, `.jsx`, `.mjs`, `.ts`, `.tsx` |
| `vim-language-server` | `.vim`, `.vimrc` |
| `vue` | `.vue` |
| `xml` | `.csproj`, `.plist`, `.props`, `.targets`, `.xml`, `.xsd`, `.xsl`, `.xslt` |
| `yaml` | `.yaml`, `.yml` |
| `zls` | `.zig` |

Edit `servers.json` to add your own; no code changes needed.

## Notes and limits

- `asm-lsp` responds but emits no diagnostics. The gate treats "server answered"
  as success for `.asm` / `.s` instead of hanging.
- The first call for a project pays the server's initialization cost; later calls
  reuse the warm process.
- The gate is deliberately conservative: if `lsp-diag` cannot answer within 20 s,
  the edit is allowed and the reason is reported. Availability beats a deadlock.
- Diagnostics are reported as `additionalContext`, not as a hard failure. The
  agent is told what broke; it decides whether the error is related to its edit.

## License

MIT.
