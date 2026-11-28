//! lsp-gate — PreToolUse/PostToolUse hook that puts a language server in front
//! of every file edit an AI agent makes.
//!
//!   lsp-gate gate   PreToolUse:  deny only on LSP infrastructure failure.
//!   lsp-gate hook   PostToolUse: diagnostics after edit as additionalContext.
//!   lsp-gate status which language servers are warm.
//!   lsp-gate sleep  put every language server to sleep now.
//!
//! Same stdin/stdout JSON contract and verdicts as the Python scripts. Speedups:
//!   * gate: a full `lsp-diag` preflight runs once per extension; a healthy verdict
//!     is cached for OC_LSP_GATE_TTL seconds (default 600) and later edits only
//!     check that the warm daemon socket answers (~1 ms instead of 0.3-18 s);
//!   * hook: talks to the warm lsp-daemon socket directly (no python3 + bun
//!     start-up); falls back to `lsp-diag` when the daemon cannot answer.

use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}

/// The `lsp-diag` client (Bun). Override with `LSP_DIAG`.
fn lsp_diag_bin() -> String {
    std::env::var("LSP_DIAG")
        .unwrap_or_else(|_| home().join(".local/bin/lsp-diag").to_string_lossy().into_owned())
}

/// Server registry. Override with `LSP_JSON`.
fn default_lsp_json() -> String {
    std::env::var("LSP_JSON").unwrap_or_else(|_| {
        std::env::var("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".config"))
            .join("lsp-tools/servers.json")
            .to_string_lossy()
            .into_owned()
    })
}

/// Warm-daemon socket. Override with `LSP_SOCKET`.
fn default_sock() -> String {
    std::env::var("LSP_SOCKET").unwrap_or_else(|_| {
        std::env::var("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".local/share"))
            .join("lsp-tools/lsp-daemon.sock")
            .to_string_lossy()
            .into_owned()
    })
}

const EDIT_TOOLS: [&str; 5] = ["Edit", "Write", "MultiEdit", "NotebookEdit", "Update"];
const ASM_EXT: [&str; 2] = [".asm", ".s"];
const ASM_TIMEOUT_MS: u64 = 4_000;
const GATE_TIMEOUT_MS: u64 = 15_000;
const GATE_SUBPROCESS: Duration = Duration::from_secs(20);
const HOOK_SUBPROCESS: Duration = Duration::from_secs(45);
const NEVER_GATE_EXT: [&str; 33] = [
    ".log", ".lock", ".bak", ".orig", ".rej", ".patch", ".diff", ".tmp", ".png", ".jpg", ".jpeg",
    ".gif", ".webp", ".ico", ".pdf", ".zip", ".gz", ".xz", ".zst", ".tar", ".so", ".o", ".a",
    ".bin", ".db", ".sqlite", ".woff", ".woff2", ".ttf", ".otf", ".mp4", ".mp3", "",
];
const HOOK_EXT_FALLBACK: [&str; 37] = [
    ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".py", ".go", ".rs", ".c", ".h", ".cpp",
    ".hpp", ".java", ".sh", ".bash", ".zsh", ".json", ".yaml", ".yml", ".toml", ".sql", ".php",
    ".rb", ".lua", ".md", ".asm", ".s", ".tf", ".zig", ".vue", ".svelte", ".clj", ".pl", ".f90",
    ".rst", ".vim",
];

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn load_servers() -> Map<String, Value> {
    std::fs::read_to_string(default_lsp_json())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn code_ext(servers: &Map<String, Value>) -> HashSet<String> {
    servers
        .values()
        .filter_map(|s| s.get("extensionToLanguage")?.as_object())
        .flat_map(|m| m.keys().map(|k| k.to_lowercase()))
        .collect()
}

/// `.ext` like Python `os.path.splitext` / Node `extname` (dotfiles have none).
fn ext_of(path: &Path) -> String {
    path.extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default()
}

fn tool_path(input: &Value) -> Option<PathBuf> {
    let raw = ["file_path", "notebook_path", "path"]
        .iter()
        .filter_map(|k| input.get(*k)?.as_str())
        .find(|s| !s.is_empty())?;
    let expanded = match raw.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest),
        None => PathBuf::from(raw),
    };
    let abs = if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir().ok()?.join(expanded)
    };
    Some(normalize(&abs))
}

/// Lexical normalisation like `os.path.abspath` (no symlink resolution).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn daemon_sock() -> String {
    default_sock()
}

fn daemon_alive() -> bool {
    let sock = daemon_sock();
    Path::new(&sock).exists() && UnixStream::connect(&sock).is_ok()
}

struct RunOut {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Run a command with a hard timeout; `None` = timed out (child killed).
fn run_with_timeout(cmd: &mut Command, limit: Duration) -> std::io::Result<Option<RunOut>> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut out_pipe = child.stdout.take().expect("piped stdout");
    let mut err_pipe = child.stderr.take().expect("piped stderr");
    let out_t = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out_pipe.read_to_string(&mut s);
        s
    });
    let err_t = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err_pipe.read_to_string(&mut s);
        s
    });
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = out_t.join().unwrap_or_default();
    let stderr = err_t.join().unwrap_or_default();
    Ok(status.map(|st| RunOut { code: st.code(), stdout, stderr }))
}

fn emit(v: &Value) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{v}");
}

fn read_stdin_json() -> Option<Value> {
    let mut s = String::new();
    std::io::stdin().read_to_string(&mut s).ok()?;
    serde_json::from_str(&s).ok()
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

// ------------------------------------------------------------------- gate

fn allow(note: &str) {
    let mut out = Map::new();
    if !note.is_empty() {
        out.insert("systemMessage".into(), note.into());
    }
    emit(&Value::Object(out));
}

fn deny(reason: &str) {
    let first = reason.lines().next().unwrap_or("");
    emit(&json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        },
        "systemMessage": format!("LSP gate denied edit: {first}"),
    }));
}

/// `lsp-diag` prints `<file>  (<server>: <N> diagnostik)` as the first line when
/// it really produced diagnostics. Exit code 1 therefore means "diagnostics in
/// the file", **not** a crashed server — and diagnostic text itself may
/// legitimately contain strings like `ENOENT` or `Bun`. Denying the edit on
/// such text deadlocked the gate: the edit that fixes the error was refused.
fn looks_like_diagnostics(out: &str) -> bool {
    out.lines()
        .next()
        .is_some_and(|line| line.contains(" diagnostik)"))
}

/// Text hint that `lsp-diag` itself died (no diagnostics header present).
fn looks_like_crash(out: &str) -> bool {
    out.contains("ENOENT") || out.contains("at spawn") || out.contains("Bun v")
}

fn cache_path() -> PathBuf {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(dir).join("lsp-tools-gate-ok.json")
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn read_cache() -> Map<String, Value> {
    std::fs::read_to_string(cache_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn cache_fresh(ext: &str) -> bool {
    let ttl = env_u64("OC_LSP_GATE_TTL", 600);
    ttl > 0
        && read_cache()
            .get(ext)
            .and_then(Value::as_u64)
            .is_some_and(|t| now_secs().saturating_sub(t) < ttl)
}

fn cache_ok(ext: &str) {
    let mut m = read_cache();
    m.insert(ext.into(), now_secs().into());
    let tmp = cache_path().with_extension(format!("tmp{}", std::process::id()));
    if std::fs::write(&tmp, Value::Object(m).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, cache_path());
    }
}

fn gate() {
    if matches!(std::env::var("LSP_GATE").unwrap_or_default().to_lowercase().as_str(), "off" | "0" | "false") {
        return allow("");
    }
    let Some(data) = read_stdin_json() else {
        return allow("LSP gate: unreadable hook input, edit passed through.");
    };
    if !data.is_object() {
        return allow("LSP gate: unexpected hook input shape, edit passed through.");
    }
    if data.get("hook_event_name").and_then(Value::as_str) != Some("PreToolUse") {
        return;
    }
    let tool = data.get("tool_name").and_then(Value::as_str).unwrap_or("");
    if !EDIT_TOOLS.contains(&tool) {
        return;
    }
    let Some(input) = data.get("tool_input").filter(|v| v.is_object()) else {
        return;
    };
    let Some(path) = tool_path(input) else {
        return allow("LSP gate: no path in tool input, edit passed through.");
    };
    let ext = ext_of(&path).to_lowercase();
    if NEVER_GATE_EXT.contains(&ext.as_str()) {
        return allow("");
    }
    if !code_ext(&load_servers()).contains(&ext) {
        return allow(&format!(
            "LSP gate: no LSP server in .lsp.json for '{ext}' — edit of {} passed through without check.",
            file_name(&path)
        ));
    }
    if !path.is_file() {
        return allow(&format!(
            "LSP gate: {} does not exist yet — check will run after write (PostToolUse).",
            file_name(&path)
        ));
    }
    // Fast path: this extension's server was verified recently and the daemon is up.
    if cache_fresh(&ext) && daemon_alive() {
        return; // same as a clean lsp-diag run (exit 0): no output
    }

    let timeout = if ASM_EXT.contains(&ext.as_str()) { ASM_TIMEOUT_MS } else { GATE_TIMEOUT_MS };
    let mut cmd = Command::new(lsp_diag_bin());
    cmd.arg("--timeout").arg(timeout.to_string()).arg(&path);
    let res = match run_with_timeout(&mut cmd, GATE_SUBPROCESS) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return allow(&format!(
                "LSP gate: lsp-diag for {} did not complete in {} s — edit passed through.",
                file_name(&path),
                GATE_SUBPROCESS.as_secs()
            ));
        }
        Err(e) => return allow(&format!("LSP gate: lsp-diag failed ({e}) — edit passed through.")),
    };
    let out = match res.stdout.trim() {
        "" => res.stderr.trim().to_string(),
        s => s.to_string(),
    };
    let silent_ok = out.contains("žádná diagnostika do");
    match res.code {
        Some(1) if !out.is_empty() => {
            if !looks_like_diagnostics(&out) && looks_like_crash(&out) {
                return deny(&format!(
                    "LSP server for '{ext}' crashed on start — gate is fail-closed ({}).\nFix .lsp.json/binary, or use `LSP_GATE=off`.",
                    out.lines().next().unwrap_or("no output")
                ));
            }
            cache_ok(&ext);
            allow(&format!(
                "LSP: target file already contains errors — allowing corrective edit; post-edit state reported by PostToolUse hook. Previous lsp-diag finding:\n{out}"
            ))
        }
        Some(124) => {
            cache_ok(&ext);
            allow(&format!(
                "LSP gate: server for '{ext}' responds but emits no diagnostics — edit of {} passed through.",
                file_name(&path)
            ))
        }
        Some(2) if silent_ok => {
            cache_ok(&ext);
            allow(&format!(
                "LSP gate: server for '{ext}' responds but emits no diagnostics — edit of {} passed through.",
                file_name(&path)
            ))
        }
        Some(2) => deny(&format!(
            "LSP server for '{ext}' not available ({}) — gate is fail-closed. Use `LSP_GATE=off` only exceptionally.",
            if out.is_empty() { "no output" } else { &out }
        )),
        Some(0) => cache_ok(&ext),
        _ => {}
    }
}

// ------------------------------------------------------------------- hook

fn pick_server(servers: &Map<String, Value>, ext: &str) -> Option<String> {
    servers.iter().find_map(|(name, cfg)| {
        cfg.get("extensionToLanguage")?
            .get(ext)
            .filter(|v| !v.is_null() && v.as_str() != Some(""))
            .map(|_| name.clone())
    })
}

/// Ask the warm daemon directly. `None` = daemon unavailable or refused.
fn diags_via_daemon(file: &Path, server: &str, timeout_ms: u64, grace_ms: u64) -> Option<Vec<Value>> {
    let sock = daemon_sock();
    let mut stream = UnixStream::connect(&sock).ok()?;
    let limit = Duration::from_millis(timeout_ms + grace_ms + 10_000).min(HOOK_SUBPROCESS);
    stream.set_read_timeout(Some(limit)).ok()?;
    let req = json!({
        "file": file.to_string_lossy(),
        "server": server,
        "timeoutMs": timeout_ms,
        "graceMs": grace_ms,
    });
    writeln!(stream, "{req}").ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let reply: Value = serde_json::from_str(line.trim()).ok()?;
    if reply.get("ok").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    reply.get("diags")?.as_array().cloned()
}

/// Same text as `lsp-diag` stdout for one file.
fn format_diags(file: &Path, server: &str, diags: &mut [Value]) -> String {
    const SEV: [&str; 5] = ["?", "error", "warning", "info", "hint"];
    let num = |d: &Value, k: &str| d.get(k).and_then(Value::as_i64).unwrap_or(0);
    diags.sort_by_key(|d| (num(d, "line"), num(d, "start")));
    let mut s = format!("{}  ({server}: {} diagnostik)", file.display(), diags.len());
    for d in diags.iter() {
        let (line, start, end) = (num(d, "line"), num(d, "start"), num(d, "end"));
        let sev = SEV.get(num(d, "severity") as usize).copied().unwrap_or("info");
        let code = match d.get("code") {
            Some(Value::String(c)) if !c.is_empty() => format!(" [{c}]"),
            Some(Value::Number(c)) => format!(" [{c}]"),
            _ => String::new(),
        };
        let range = if end > start + 1 { format!("{line}:{start}-{end}") } else { format!("{line}:{start}") };
        let msg = d.get("msg").and_then(Value::as_str).unwrap_or("").lines().next().unwrap_or("");
        s.push_str(&format!("\n  {range:<12} {sev:<8} {msg}{code}"));
    }
    s
}

fn hook() {
    let Some(data) = read_stdin_json() else { return };
    if !data.is_object() {
        return;
    }
    match data.get("hook_event_name") {
        None | Some(Value::Null) => {}
        Some(v) if v.as_str() == Some("PostToolUse") => {}
        _ => return,
    }
    let tool = data.get("tool_name").and_then(Value::as_str).unwrap_or("");
    if !EDIT_TOOLS.contains(&tool) {
        return;
    }
    let Some(input) = data.get("tool_input").filter(|v| v.is_object()) else { return };
    let Some(path) = tool_path(input) else { return };
    if !path.is_file() {
        return;
    }
    let servers = load_servers();
    let mut exts = code_ext(&servers);
    if exts.is_empty() {
        exts = HOOK_EXT_FALLBACK.iter().map(|s| s.to_string()).collect();
    }
    let ext = ext_of(&path);
    let ext_lower = ext.to_lowercase();
    if !exts.contains(&ext_lower) {
        return;
    }
    let is_asm = ASM_EXT.contains(&ext_lower.as_str());

    // Fast path: warm daemon over the unix socket.
    if std::env::var("LSP_NO_DAEMON").is_err() {
        if let Some(server) = pick_server(&servers, &ext) {
            let timeout = if is_asm { ASM_TIMEOUT_MS } else { env_u64("LSP_TIMEOUT_MS", 30_000) };
            let grace = env_u64("LSP_GRACE_MS", 1_200);
            if let Some(mut diags) = diags_via_daemon(&path, &server, timeout, grace) {
                let errors = diags.iter().filter(|d| d.get("severity").and_then(Value::as_i64) == Some(1)).count();
                if errors > 0 {
                    report(&format_diags(&path, &server, &mut diags));
                }
                return;
            }
        }
    }

    // Fallback: the bun client (starts the daemon or uses the cold path).
    let mut cmd = Command::new(lsp_diag_bin());
    if is_asm {
        cmd.arg("--timeout").arg(ASM_TIMEOUT_MS.to_string());
    }
    cmd.arg(&path);
    let Ok(Some(res)) = run_with_timeout(&mut cmd, HOOK_SUBPROCESS) else { return };
    if res.code != Some(1) {
        return;
    }
    let out = match res.stdout.trim() {
        "" => res.stderr.trim(),
        s => s,
    };
    if !out.is_empty() {
        report(out);
    }
}

// ------------------------------------------------------- daemon: status/sleep

/// Jeden požadavek na teplý daemon (stejný protokol jako `lsp-diag`).
fn daemon_call(req: &Value) -> Option<Value> {
    let sock = daemon_sock();
    let mut stream = UnixStream::connect(&sock).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    writeln!(stream, "{req}").ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    serde_json::from_str(line.trim()).ok()
}

/// `oc-lsp status` — který server právě nespí (a jak dlouho je idle).
fn status() {
    let Some(reply) = daemon_call(&json!({"op": "status"})) else {
        println!("lsp-daemon neběží — všechny LSP servery spí (probudí se prvním lsp-diag voláním).");
        return;
    };
    let idle_s = reply.get("idleMs").and_then(Value::as_u64).unwrap_or(0) / 1000;
    let entries = reply.get("entries").and_then(Value::as_array).cloned().unwrap_or_default();
    if entries.is_empty() {
        println!("pool prázdný — všechny LSP servery spí (idle timeout {idle_s} s).");
        return;
    }
    println!("běžící LSP servery (idle timeout {idle_s} s):");
    for e in &entries {
        println!(
            "  {:<12} root={}  idle={}s  requests={} docs={}",
            e.get("server").and_then(Value::as_str).unwrap_or("?"),
            e.get("root").and_then(Value::as_str).unwrap_or("?"),
            e.get("idleSec").and_then(Value::as_i64).unwrap_or(-1),
            e.get("requests").and_then(Value::as_u64).unwrap_or(0),
            e.get("docs").and_then(Value::as_u64).unwrap_or(0),
        );
    }
}

/// `oc-lsp sleep` — okamžitě uspí všechny jazykové servery (daemon sám usne do minuty).
fn sleep_all() {
    match daemon_call(&json!({"op": "sleep"})) {
        Some(reply) => {
            let killed = reply.get("killed").and_then(Value::as_u64).unwrap_or(0);
            println!("uspáno: {killed} serverů (procesy ukončeny, daemon sám usne do 60 s).");
        }
        None => println!("lsp-daemon neběží — už spí."),
    }
}

fn report(diag_text: &str) {
    emit(&json!({
        "hookSpecificOutput": {
            "hookEventName": "PostToolUse",
            "additionalContext": format!(
                "LSP diagnostika po úpravě (oprav chyby, pokud souvisí s tvou změnou):\n{diag_text}"
            ),
        },
    }));
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("gate") => gate(),
        Some("hook") => hook(),
        Some("status") => status(),
        Some("sleep") => sleep_all(),
        _ => {
            eprintln!("usage: lsp-gate <gate|hook|status|sleep>  (hook JSON on stdin)");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{looks_like_crash, looks_like_diagnostics};

    /// Regression: pyright reports `"ENOENT" is not defined`; the gate used to
    /// read the word ENOENT as a crashed server and denied the fixing edit.
    const DIAG_WITH_ENOENT: &str = "/tmp/x/enoent_case.py  (pyright: 1 diagnostik)\n  6:7        error    \"ENOENT\" is not defined [reportUndefinedVariable]";

    #[test]
    fn diagnostics_header_wins_over_crash_words() {
        assert!(looks_like_diagnostics(DIAG_WITH_ENOENT));
        assert!(looks_like_crash(DIAG_WITH_ENOENT));
        // gate() only denies when the header is missing -> must not deny here
        assert!(!(!looks_like_diagnostics(DIAG_WITH_ENOENT) && looks_like_crash(DIAG_WITH_ENOENT)));
    }

    #[test]
    fn bun_panic_without_header_is_a_crash() {
        let panic = "panic: Segmentation fault at address 0x0\nBun v1.2.20";
        assert!(!looks_like_diagnostics(panic));
        assert!(looks_like_crash(panic));
    }

    #[test]
    fn spawn_failure_is_a_crash() {
        let out = "lsp-diag: /tmp/x.py: spawn ENOENT";
        assert!(!looks_like_diagnostics(out));
        assert!(looks_like_crash(out));
    }

    #[test]
    fn clean_or_unrelated_output_is_not_a_crash() {
        for out in ["", "lsp-diag: čisto (0 chyb, 0 varování)", "/tmp/x.py  (rust: 0 diagnostik)"] {
            assert!(!looks_like_crash(out), "unexpected crash hint in {out:?}");
        }
    }
}
