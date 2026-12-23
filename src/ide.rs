//! Claude Code's IDE connection, as the VS Code extension offers it: a
//! WebSocket server on localhost, found through ~/.claude/ide/<port>.lock.
//! Claude Code then shows what is open and selected in kelp, and reads it
//! through tools. Protocol notes: claudecode.nvim's PROTOCOL.md.
use serde_json::{json, Value};
use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tungstenite::Message;

/// What kelp shows now. Lines and characters count from 0; `end` is just
/// past the last selected character.
#[derive(Clone, Default, PartialEq)]
pub struct Selection {
    pub path: String,
    pub text: String,
    pub start: (usize, usize),
    pub end: (usize, usize),
}

#[derive(Default)]
struct Shared {
    selection: Option<Selection>,
    /// open file in the editor and whether it has unsaved changes
    open: Option<(String, bool)>,
    root: String,
    clients: Vec<Sender<String>>,
}

/// Requests from Claude Code that the window carries out.
pub enum Command {
    Open(PathBuf, usize),
}

pub struct Ide {
    shared: Arc<Mutex<Shared>>,
    lock: PathBuf,
    token: String,
    pub commands: Receiver<Command>,
    last: Option<Selection>,
}

/// None without random bytes: a token that can be guessed is worse than no server.
fn token() -> Option<String> {
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).ok()?;
    Some(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// The folder where Claude Code looks for editors.
fn lock_dir() -> Option<PathBuf> {
    Some(crate::disk::claude_dir()?.join("ide"))
}

/// Port and token by folder, kept in ~/.cache/kelp/ide.json. A restarted
/// kelp takes them again, so Claude Code's retries to the old address connect.
fn saved() -> Option<(PathBuf, Value)> {
    let p = crate::disk::home()?.join(".cache/kelp/ide.json");
    // others could read the tokens in the file of an earlier version: they are not used again
    let open = std::fs::metadata(&p).is_ok_and(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o077 != 0);
    let v = std::fs::read_to_string(&p).ok().filter(|_| !open).and_then(|t| serde_json::from_str(&t).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}));
    Some((p, v))
}

fn listen(root: &str) -> Option<(TcpListener, String)> {
    let (path, mut all) = saved()?;
    let old = &all[root];
    // whether the kelp that holds this folder's saved port still runs
    let locks = lock_dir()?;
    let holder_alive = || {
        old["port"].as_u64().is_some_and(|port| {
            let lock = std::fs::read_to_string(locks.join(format!("{port}.lock"))).ok();
            let v: Value = lock.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
            v["ideName"] == "kelp" && alive(v["pid"].as_u64().unwrap_or(0))
        })
    };
    if let (Some(port), Some(tk)) = (old["port"].as_u64(), old["token"].as_str()) {
        // on a restart the kelp before this one may still be closing: it frees
        // the port within about 100 ms, so try for up to 350 ms while it runs
        let mut seen_gone = false;
        for _ in 0..8 {
            if let Ok(l) = TcpListener::bind(("127.0.0.1", port as u16)) {
                return Some((l, tk.to_string()));
            }
            let gone = !holder_alive();
            if gone && seen_gone {
                break;
            }
            seen_gone = gone;
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    // first start here, or the old port is taken
    let l = TcpListener::bind("127.0.0.1:0").ok()?;
    let tk = token()?;
    // another kelp window on this folder keeps its saved port: this window's is not saved over it
    let other_window = holder_alive();
    if !other_window {
        all[root] = json!({"port": l.local_addr().ok()?.port(), "token": tk});
        let _ = crate::disk::write_private(&path, all.to_string());
    }
    Some((l, tk))
}

impl Ide {
    pub fn start(root: &str) -> Option<Ide> {
        let (listener, token) = listen(root)?;
        let port = listener.local_addr().ok()?.port();
        let shared = Arc::new(Mutex::new(Shared { root: root.into(), ..Default::default() }));
        let (tx, rx) = channel();
        let (sh, tk) = (shared.clone(), token.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (sh, tk, tx) = (sh.clone(), tk.clone(), tx.clone());
                std::thread::spawn(move || serve(stream, sh, tk, tx));
            }
        });
        let dir = lock_dir()?;
        std::fs::create_dir_all(&dir).ok()?;
        // a kelp that was killed leaves its lock file; remove those whose process is gone
        for f in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(v) = std::fs::read_to_string(f.path()).map(|t| serde_json::from_str::<Value>(&t).unwrap_or_default()) else { continue };
            let pid = v["pid"].as_u64().unwrap_or(0);
            if v["ideName"] == "kelp" && !alive(pid) {
                let _ = std::fs::remove_file(f.path());
            }
        }
        let ide = Ide { shared, lock: dir.join(format!("{port}.lock")), token, commands: rx, last: None };
        ide.write_lock(root);
        Some(ide)
    }

    /// The lock file names the folder Claude Code must be started in to see
    /// kelp, so it follows the repository open in kelp.
    pub fn write_lock(&self, root: &str) {
        let lock = json!({
            "pid": std::process::id(),
            "workspaceFolders": [root],
            "ideName": "kelp",
            "transport": "ws",
            "authToken": self.token,
        });
        // the token in it lets a program read the selection and open files here
        let _ = crate::disk::write_private(&self.lock, lock.to_string());
        self.shared.lock().unwrap().root = root.into();
    }

    /// Tells connected Claude Code sessions what is selected, when it changed.
    pub fn update(&mut self, sel: Option<Selection>, open: Option<(String, bool)>) {
        let mut sh = self.shared.lock().unwrap();
        sh.open = open;
        if sel == self.last {
            return;
        }
        self.last = sel.clone();
        let Some(s) = sel else { return };
        sh.selection = Some(s.clone());
        let note = json!({"jsonrpc": "2.0", "method": "selection_changed", "params": selection_json(&s)}).to_string();
        sh.clients.retain(|c| c.send(note.clone()).is_ok());
    }

    pub fn lock_path(&self) -> PathBuf {
        self.lock.clone()
    }

    pub fn clients(&self) -> usize {
        self.shared.lock().unwrap().clients.len()
    }
}

impl Drop for Ide {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.lock);
    }
}

/// Whether process `pid` runs. Linux lists it in /proc; elsewhere `kill -0`
/// asks without sending a signal.
fn alive(pid: u64) -> bool {
    if std::path::Path::new("/proc/self").exists() {
        return std::path::Path::new(&format!("/proc/{pid}")).exists();
    }
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// A file URL for a path, with spaces and other special bytes as %XX.
fn file_url(path: &str) -> String {
    let mut url = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            url.push(b as char);
        } else {
            url += &format!("%{b:02X}");
        }
    }
    url
}

fn selection_json(s: &Selection) -> Value {
    json!({
        "text": s.text,
        "filePath": s.path,
        "fileUrl": file_url(&s.path),
        "selection": {
            "start": {"line": s.start.0, "character": s.start.1},
            "end": {"line": s.end.0, "character": s.end.1},
            "isEmpty": s.start == s.end,
        }
    })
}

/// One Claude Code connection: checks the token, then answers requests and
/// forwards selection changes.
fn serve(stream: TcpStream, sh: Arc<Mutex<Shared>>, token: String, cmds: Sender<Command>) {
    let check = |req: &tungstenite::handshake::server::Request, resp| {
        log("request", &format!("{:?}", req.headers().iter().filter(|(k, _)| *k != "x-claude-code-ide-authorization").collect::<Vec<_>>()));
        let ok = req.headers().get("x-claude-code-ide-authorization").is_some_and(|v| v.as_bytes() == token.as_bytes());
        if ok {
            // Claude Code asks for the "mcp" subprotocol and leaves when the reply does not name it
            let mut resp: tungstenite::handshake::server::Response = resp;
            if req.headers().get("sec-websocket-protocol").is_some_and(|v| v.as_bytes().split(|b| *b == b',').any(|p| p.trim_ascii() == b"mcp")) {
                resp.headers_mut().insert("sec-websocket-protocol", tungstenite::http::HeaderValue::from_static("mcp"));
            }
            Ok(resp)
        } else {
            let mut e = tungstenite::handshake::server::ErrorResponse::new(Some("bad token".into()));
            *e.status_mut() = tungstenite::http::StatusCode::UNAUTHORIZED;
            Err(e)
        }
    };
    // a connection that never says hello does not hold its thread for good
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut ws = match tungstenite::accept_hdr(stream, check) {
        Ok(ws) => ws,
        Err(e) => {
            log("handshake", &e.to_string());
            return;
        }
    };
    let _ = ws.get_mut().set_read_timeout(Some(Duration::from_millis(100)));
    let (tx, rx) = channel();
    {
        // a new session gets the current selection straight away
        let mut s = sh.lock().unwrap();
        if let Some(sel) = &s.selection {
            let _ = tx.send(json!({"jsonrpc": "2.0", "method": "selection_changed", "params": selection_json(sel)}).to_string());
        }
        s.clients.push(tx);
    }
    loop {
        while let Ok(note) = rx.try_recv() {
            log("note", &note);
            if ws.send(Message::text(note)).is_err() {
                return;
            }
        }
        match ws.read() {
            Ok(Message::Text(t)) => {
                // the selection sent at connect can come too early, so send it again once ready
                if t.contains("\"notifications/initialized\"")
                    && let Some(sel) = &sh.lock().unwrap().selection {
                        let note = json!({"jsonrpc": "2.0", "method": "selection_changed", "params": selection_json(sel)}).to_string();
                        if ws.send(Message::text(note)).is_err() {
                            return;
                        }
                    }
                if let Some(reply) = handle(&t, &sh, &cmds)
                    && ws.send(Message::text(reply)).is_err() {
                        return;
                    }
            }
            Ok(Message::Close(c)) => {
                log("close", &format!("{c:?}"));
                return;
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                let _ = ws.flush();
            }
            Err(e) => {
                log("error", &e.to_string());
                return;
            }
        }
    }
}

fn text(v: Value) -> Value {
    json!({"content": [{"type": "text", "text": v.to_string()}]})
}

fn tool(name: &str, desc: &str, props: Value, required: &[&str]) -> Value {
    json!({"name": name, "description": desc, "inputSchema": {"type": "object", "properties": props, "required": required}})
}

/// With KELP_IDE_LOG set, every message goes to that file, to debug.
fn log(dir: &str, msg: &str) {
    if let Ok(p) = std::env::var("KELP_IDE_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "{dir} {msg}");
        }
    }
}

fn handle(msg: &str, sh: &Arc<Mutex<Shared>>, cmds: &Sender<Command>) -> Option<String> {
    log("<", msg);
    let reply = handle_inner(msg, sh, cmds);
    if let Some(r) = &reply {
        log(">", r);
    }
    reply
}

fn handle_inner(msg: &str, sh: &Arc<Mutex<Shared>>, cmds: &Sender<Command>) -> Option<String> {
    let req: Value = serde_json::from_str(msg).ok()?;
    let id = req.get("id")?.clone();
    let method = req["method"].as_str().unwrap_or("");
    let params = &req["params"];
    let result = match method {
        "initialize" => json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-03-26"),
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "kelp", "version": env!("CARGO_PKG_VERSION")},
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": [
            tool("getCurrentSelection", "What is selected in kelp, or the line under the cursor", json!({}), &[]),
            tool("getLatestSelection", "The last selection in kelp", json!({}), &[]),
            tool("getOpenEditors", "The file open in kelp's editor", json!({}), &[]),
            tool("getWorkspaceFolders", "The repository open in kelp", json!({}), &[]),
            tool("getDiagnostics", "Problems in files; kelp reports none", json!({"uri": {"type": "string"}}), &[]),
            tool("checkDocumentDirty", "Whether a file has unsaved changes in kelp", json!({"filePath": {"type": "string"}}), &["filePath"]),
            tool("openFile", "Open a file in kelp's editor", json!({"filePath": {"type": "string"}, "startText": {"type": "string"}}), &["filePath"]),
        ]}),
        "prompts/list" => json!({"prompts": []}),
        "resources/list" => json!({"resources": []}),
        "tools/call" => {
            let args = &params["arguments"];
            let s = sh.lock().unwrap();
            match params["name"].as_str().unwrap_or("") {
                "getCurrentSelection" | "getLatestSelection" => match &s.selection {
                    Some(sel) => {
                        let mut v = selection_json(sel);
                        v["success"] = json!(true);
                        text(v)
                    }
                    None => text(json!({"success": false, "message": "No active editor found"})),
                },
                "getOpenEditors" => {
                    let tabs: Vec<Value> = s
                        .open
                        .iter()
                        .map(|(p, dirty)| {
                            let label = p.rsplit('/').next().unwrap_or(p);
                            json!({"uri": file_url(p), "isActive": true, "label": label, "languageId": "", "isDirty": dirty})
                        })
                        .collect();
                    text(json!({"tabs": tabs}))
                }
                "getWorkspaceFolders" => {
                    let name = s.root.rsplit('/').next().unwrap_or("");
                    text(json!({"success": true, "folders": [{"name": name, "uri": file_url(&s.root), "path": s.root}], "rootPath": s.root}))
                }
                "getDiagnostics" => text(json!([])),
                "checkDocumentDirty" => {
                    let p = args["filePath"].as_str().unwrap_or("");
                    match &s.open {
                        Some((o, d)) if o == p => text(json!({"success": true, "filePath": p, "isDirty": d, "isUntitled": false})),
                        _ => text(json!({"success": false, "message": format!("Document not open: {p}")})),
                    }
                }
                "openFile" => {
                    let p = args["filePath"].as_str().unwrap_or("");
                    let path = if p.starts_with('/') { PathBuf::from(p) } else { PathBuf::from(&s.root).join(p) };
                    // without this the editor shows an empty new file and the agent is told it opened
                    if !path.is_file() {
                        let content = json!([{"type": "text", "text": format!("No file at {}", path.display())}]);
                        return Some(json!({"jsonrpc": "2.0", "id": id, "result": {"content": content, "isError": true}}).to_string());
                    }
                    // startText picks the line to open at
                    let line = args["startText"]
                        .as_str()
                        .filter(|t| !t.is_empty())
                        .and_then(|t| std::fs::read_to_string(&path).ok().and_then(|c| c.find(t).map(|i| c[..i].lines().count().max(1))))
                        .unwrap_or(1);
                    let _ = cmds.send(Command::Open(path.clone(), line));
                    json!({"content": [{"type": "text", "text": format!("Opened file: {}", path.display())}]})
                }
                other => {
                    return Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("kelp has no tool {other}")}}).to_string())
                }
            }
        }
        _ => return Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("Unknown method {method}")}}).to_string()),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn restart_reuses_port_and_token() {
        let _lock = crate::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = std::env::temp_dir().join(format!("kelp-ide-test-{}", std::process::id()));
        unsafe { std::env::set_var("HOME", &home) };
        // a saved file with something else in it is started over, not a crash
        std::fs::create_dir_all(home.join(".cache/kelp")).unwrap();
        std::fs::write(home.join(".cache/kelp/ide.json"), "[1]").unwrap();
        let (l, t) = super::listen("/repo").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let (l2, t2) = super::listen("/repo").unwrap();
        assert_eq!((port, t), (l2.local_addr().unwrap().port(), t2));
        let _ = std::fs::remove_dir_all(home);
    }
}
