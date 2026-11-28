# lsp-tools

**Dej svému coding agentovi kompilátor.**

Agent umí editovat 84 typů souborů. Bez jazykového serveru edituje naslepo:
napíše kód, řekne „hotovo" a chyba vyskočí až v terminálu. `lsp-tools` strčí
skutečnou LSP kontrolu před každý edit a po každém zápisu.

| Binary | Jazyk | Role |
|---|---|---|
| `lsp-daemon` | Bun / TypeScript | drží jazykové servery teplé |
| `lsp-diag` | Bun / TypeScript | CLI: diagnostika souboru, teplá i studená |
| `lsp-gate` | Rust | `PreToolUse` / `PostToolUse` hook pro OpenCode a Claude Code |

## Proč

- **84 přípon, 42 serverů, jeden registr.** `servers.json` je obyčejná mapa
  server → příkaz → přípona → jazyk. Žádné MCP, žádný editor.
- **Teplo je 3–5× rychlejší.** Studený start 3–5 s (bootstrap + načtení
  projektu). Daemon drží server naživu, takže opakovaný check posílá jen
  `didOpen` / `didChange`. `lsp-gate` navíc cachuje zdravý verdikt na 10 minut,
  takže většina editů stojí ~1 ms.
- **Fail-closed, ale ne debilně.** Gate odmítne jen když je rozbitá LSP
  infrastruktura. Když soubor už chyby má, opravný edit projde — jinak by se
  edit, který chybu řeší, odmítal navždy.
- **Nic nespí věčně.** Nečinné servery se zabíjí po 10 minutách, daemon usne
  minutu po posledním. `lsp-gate status` ukáže, co bdí; `lsp-gate sleep` uspí vše.

## Instalace

Potřeba: [Bun](https://bun.sh) ≥ 1.2, Rust ≥ 1.75 a jazykové servery, které
chceš používat (`pyright`, `rust-analyzer`, `typescript-language-server`,
`gopls`, `clangd`, …) v `PATH`.

```bash
git clone https://github.com/Enigmancrack/lsp-tools
cd lsp-tools
./install.sh
```

## Použití

```bash
lsp-diag src/main.rs               # diagnostika; exit 1 = jsou chyby
lsp-diag --list                    # servery + přípony
lsp-gate status                    # co je teplé
lsp-gate sleep                     # uspat všechno
```

## Zapojení hooků

Stejný stdin/stdout kontrakt jako Claude Code (`hook_event_name`, `tool_name`,
`tool_input.file_path`). Claude Code `~/.claude/settings.json`:

```json
{
  "hooks": {
    "PreToolUse":  [{ "matcher": "Edit|Write|MultiEdit|NotebookEdit",
                      "hooks": [{ "type": "command", "command": "lsp-gate gate" }] }],
    "PostToolUse": [{ "matcher": "Edit|Write|MultiEdit|NotebookEdit",
                      "hooks": [{ "type": "command", "command": "lsp-gate hook" }] }]
  }
}
```

OpenCode: zaregistruj stejné dva příkazy jako `PreToolUse` / `PostToolUse`
hooky. Gate neřeší, který agent JSON poslal.

## Konfigurace

`~/.config/lsp-tools/servers.json` — obyčejná mapa. Příkazy piš bez absolutních
cest (`rust-analyzer`, ne `/home/ty/.../rust-analyzer`).

| Proměnná | Default | Význam |
|---|---|---|
| `LSP_JSON` | `~/.config/lsp-tools/servers.json` | registr serverů |
| `LSP_DIAG` | `~/.local/bin/lsp-diag` | klient, kterého volá gate |
| `LSP_SOCKET` | `~/.local/share/lsp-tools/lsp-daemon.sock` | socket daemonu |
| `LSP_TIMEOUT_MS` | `30000` | timeout na první diagnostiku |
| `LSP_GRACE_MS` | `1200` | čekání na projektové diagnostiky |
| `LSP_DAEMON_IDLE_MS` | `600000` | zabít nečinný server |
| `LSP_DAEMON_LINGER_MS` | `60000` | daemon usne po vyprázdnění poolu |
| `LSP_NO_DAEMON` | — | `1` = vždy studená cesta |
| `OC_LSP_GATE_TTL` | `600` | jak dlouho se cachuje zdravý verdikt |
| `LSP_GATE` | — | `off` / `0` / `false` vypne gate |

## Omezení

- `asm-lsp` odpovídá, ale nedává diagnostiku. Pro `.asm` / `.s` bere gate
  „server odpověděl" jako úspěch, místo aby visel.
- První volání v projektu platí inicializaci serveru; další re-use teplý proces.
- Když `lsp-diag` neodpoví do 20 s, edit projde a důvod se vypíše. Dostupnost
  je důležitější než deadlock.

## Licence

MIT.
