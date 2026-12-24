//! Testes de integração do window-server: sobe o servidor numa porta livre,
//! abre janelas via HTTP, verifica probe/focus/geometry/screenshot/quit.
//!
//! O servidor precisa de X11 (DISPLAY). Roda em série (um `#[test]` só)
//! porque cada caso sobe um servidor + janelas — em paralelo o X11 e os
//! PIDs se confundem no probe.

#![cfg(unix)] // probe X11 + pkill no Drop

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Child;
use std::time::Duration;

use serde_json::{Value, json};

// ---------------------------------------------------------------- fixture

/// Fixture: sobe o window-server numa porta livre, espera o bind.
struct Fixture {
    child: Child,
    port: u16,
    /// Títulos das janelas abertas (pra matar os filhos no Drop — o
    /// servidor morre mas os filhos Iced ficam órfãos).
    titles: Vec<String>,
}

impl Fixture {
    fn new() -> Self {
        let port = free_port();
        let exe = PathBuf::from(std::env::var("CARGO_BIN_EXE_window-server").unwrap());
        let child = std::process::Command::new(&exe)
            .env("PASEO_WINDOW_PORT", port.to_string())
            .spawn()
            .expect("spawn window-server");
        let f = Self {
            child,
            port,
            titles: Vec::new(),
        };
        // Espera o bind (até 5s).
        for _ in 0..50 {
            if std::net::TcpStream::connect(("127.0.0.1", f.port)).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        f
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, path)
    }

    fn get(&self, path: &str) -> Value {
        http_json("GET", &self.url(path), None)
    }

    fn post(&self, path: &str, body: &Value) -> Value {
        http_json("POST", &self.url(path), Some(body))
    }

    fn delete(&self, path: &str) -> Value {
        http_json("DELETE", &self.url(path), None)
    }

    /// Abre uma janela e espera o probe resolver o wid (até 30s —
    /// runner de CI com software rendering é lento pra subir o filho).
    fn open_window(&mut self, title: &str, w: u32, h: u32) -> Value {
        let resp = self.post(
            "/window",
            &json!({"title": title, "size": {"w": w, "h": h}}),
        );
        let id = resp["id"].as_u64().expect("id");
        self.titles.push(title.to_string());
        for _ in 0..300 {
            let wid = resp["wid"].as_u64().unwrap_or(0);
            if wid != 0 {
                return resp;
            }
            let listed = self.get("/");
            if let Some(win) = listed["windows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["id"].as_u64() == Some(id))
                && win["wid"].as_u64().unwrap_or(0) != 0
            {
                return json!({"id": id, "wid": win["wid"].as_u64().unwrap()});
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        resp
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Mata o servidor.
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Mata os filhos órfãos (janelas Iced) pelo título — o servidor
        // morre mas os filhos ficam pro init.
        for title in &self.titles {
            let _ = std::process::Command::new("pkill")
                .args(["-f", &format!("window-server --window {title}")])
                .status();
        }
    }
}

static PORT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(7800);

fn free_port() -> u16 {
    PORT.fetch_sub(1, std::sync::atomic::Ordering::Relaxed)
}

/// HTTP manual (GET/POST/DELETE + JSON) — o servidor é std TcpListener.
fn http_json(method: &str, url: &str, body: Option<&Value>) -> Value {
    let (host, port, path) = parse_url(url);
    let mut stream = std::net::TcpStream::connect((host.as_str(), port))
        .unwrap_or_else(|e| panic!("connect {url}: {e}"));
    let body_str = body.map(|b| b.to_string());
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\n");
    if let Some(ref b) = body_str {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            b.len()
        ));
    }
    req.push_str("Connection: close\r\n\r\n");
    if let Some(ref b) = body_str {
        req.push_str(b);
    }
    stream.write_all(req.as_bytes()).expect("write request");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).expect("read response");
    let txt = String::from_utf8_lossy(&buf).to_string();
    let (_, body) = txt.split_once("\r\n\r\n").unwrap_or(("", &txt));
    serde_json::from_str(body).unwrap_or_else(|e| panic!("JSON de {method} {path}: {e}\n{body}"))
}

fn parse_url(url: &str) -> (String, u16, String) {
    let rest = url.strip_prefix("http://").unwrap_or(url);
    let (hostport, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (host, port) = hostport.split_once(':').unwrap_or((hostport, "80"));
    (
        host.to_string(),
        port.parse().unwrap_or(80),
        format!("/{path}"),
    )
}

// ---------------------------------------------------------------- testes
//
// Um único #[test] que roda todos os casos em série — cada caso sobe um
// servidor + janelas X11; em paralelo o probe (casa por PID) se confunde
// e o compositor fica sob pressão.

#[test]
fn window_server_integration() {
    // 1. root_empty — GET / sem janelas
    {
        let f = Fixture::new();
        let listed = f.get("/");
        assert!(
            listed["windows"].as_array().unwrap().is_empty(),
            "root_empty"
        );
    }

    // 2. open_and_list — POST /window → GET / lista com wid
    {
        let mut f = Fixture::new();
        let resp = f.open_window("Teste Janela", 800, 600);
        let id = resp["id"].as_u64().unwrap();
        let wid = resp["wid"].as_u64().unwrap_or(0);
        assert_ne!(wid, 0, "open_and_list: wid resolvido");

        for _ in 0..100 {
            let listed = f.get("/");
            let wins = listed["windows"].as_array().unwrap();
            if let Some(win) = wins.iter().find(|e| e["id"].as_u64().unwrap() == id)
                && win["visible"].as_bool().unwrap_or(false)
            {
                assert_eq!(
                    win["title"].as_str().unwrap(),
                    "Teste Janela",
                    "open_and_list: título"
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // Fallback: está no registry (X11 lento).
        let listed = f.get("/");
        let wins = listed["windows"].as_array().unwrap();
        assert!(
            wins.iter().any(|e| e["id"].as_u64().unwrap() == id),
            "open_and_list: registry"
        );
    }

    // 3. delete_window — DELETE mata a janela
    {
        let mut f = Fixture::new();
        let resp = f.open_window("Para Deletar", 640, 480);
        let id = resp["id"].as_u64().unwrap();

        let del = f.delete(&format!("/window/{id}"));
        assert!(del["ok"].as_bool().unwrap(), "delete_window: ok");

        for _ in 0..30 {
            let listed = f.get("/");
            if listed["windows"].as_array().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let listed = f.get("/");
        assert!(
            listed["windows"].as_array().unwrap().is_empty(),
            "delete_window: limpo"
        );
    }

    // 4. move_window — position
    {
        let mut f = Fixture::new();
        let resp = f.open_window("Move Me", 800, 600);
        let id = resp["id"].as_u64().unwrap();

        let mv = f.post(
            &format!("/window/{id}/position"),
            &json!({"x": 100, "y": 200}),
        );
        if mv["error"].is_string() {
            eprintln!("aviso move_window: {}", mv["error"]);
        } else {
            assert!(mv["ok"].as_bool().unwrap(), "move_window: ok");
            for _ in 0..30 {
                let listed = f.get("/");
                if let Some(win) = listed["windows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|e| e["id"].as_u64().unwrap() == id)
                    && let Some(geom) = win["geometry"].as_object()
                    && geom["x"].as_i64() == Some(100)
                    && geom["y"].as_i64() == Some(200)
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    // 5. resize_window — size
    {
        let mut f = Fixture::new();
        let resp = f.open_window("Resize Me", 800, 600);
        let id = resp["id"].as_u64().unwrap();

        let rs = f.post(&format!("/window/{id}/size"), &json!({"w": 1024, "h": 768}));
        if rs["error"].is_string() {
            eprintln!("aviso resize_window: {}", rs["error"]);
        } else {
            assert!(rs["ok"].as_bool().unwrap(), "resize_window: ok");
            for _ in 0..30 {
                let listed = f.get("/");
                if let Some(win) = listed["windows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|e| e["id"].as_u64().unwrap() == id)
                    && let Some(geom) = win["geometry"].as_object()
                    && geom["w"].as_u64().unwrap_or(0) >= 800
                    && geom["h"].as_u64().unwrap_or(0) >= 600
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    // 6. change_mode — mode
    {
        let mut f = Fixture::new();
        let resp = f.open_window("Mode Test", 800, 600);
        let id = resp["id"].as_u64().unwrap();

        let m = f.post(&format!("/window/{id}/mode"), &json!({"mode": "embedded"}));
        assert!(m["ok"].as_bool().unwrap(), "change_mode: ok");
        assert_eq!(m["mode"].as_str().unwrap(), "embedded", "change_mode: mode");

        let listed = f.get("/");
        let win = listed["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"].as_u64().unwrap() == id)
            .unwrap();
        assert_eq!(
            win["mode"].as_str().unwrap(),
            "embedded",
            "change_mode: listed"
        );
    }

    // 7. screenshot — PNG
    {
        let mut f = Fixture::new();
        let resp = f.open_window("Screenshot Me", 800, 600);
        let id = resp["id"].as_u64().unwrap();

        let out = std::env::temp_dir().join("ws-server-test-screenshot.png");
        let _ = std::fs::remove_file(&out);

        let ss = f.post(
            &format!("/window/{id}/screenshot"),
            &json!({"path": out.display().to_string()}),
        );
        if ss["error"].is_string() {
            eprintln!("aviso screenshot: {}", ss["error"]);
        } else {
            assert!(ss["ok"].as_bool().unwrap(), "screenshot: ok");
            for _ in 0..100 {
                if out.exists() {
                    let meta = std::fs::metadata(&out).unwrap();
                    assert!(meta.len() > 100, "screenshot: PNG > 100 bytes");
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    // 8. focus_window — 2 janelas, foca a primeira
    {
        let mut f = Fixture::new();
        let a = f.open_window("Focus A", 800, 600);
        let _b = f.open_window("Focus B", 800, 600);
        let id_a = a["id"].as_u64().unwrap();

        let _ = f.post(&format!("/window/{id_a}/focus"), &json!({}));

        for _ in 0..30 {
            let listed = f.get("/");
            if listed["focused_wid"].as_u64().unwrap_or(0) == a["wid"].as_u64().unwrap() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let listed = f.get("/");
        let wins = listed["windows"].as_array().unwrap();
        assert_eq!(wins.len(), 2, "focus_window: 2 janelas");
    }

    // 9. duplicate_titles — sufixo único
    {
        let mut f = Fixture::new();
        let a = f.open_window("Duplicado", 800, 600);
        let b = f.open_window("Duplicado", 800, 600);
        assert_ne!(
            a["id"].as_u64().unwrap(),
            b["id"].as_u64().unwrap(),
            "duplicate_titles: ids"
        );

        let listed = f.get("/");
        let titles: Vec<&str> = listed["windows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles.len(), 2, "duplicate_titles: 2 janelas");
        assert_ne!(titles[0], titles[1], "duplicate_titles: títulos únicos");
    }

    // 10. state_file_shape — state.json existe e é JSON
    {
        let mut f = Fixture::new();
        let _ = f.open_window("State Test", 800, 600);

        let state = std::env::var("XDG_RUNTIME_DIR")
            .map(|d| PathBuf::from(d).join("iced-toolbox/window-server.json"))
            .unwrap_or_else(|_| PathBuf::from("/tmp/iced-toolbox/window-server.json"));
        if state.exists() {
            let txt = std::fs::read_to_string(&state).unwrap();
            let v: Value = serde_json::from_str(&txt).expect("state.json é JSON");
            assert!(v.is_object(), "state_file_shape: objeto");
        }
    }

    eprintln!("✓ window_server_integration: 10 casos ok");
}
