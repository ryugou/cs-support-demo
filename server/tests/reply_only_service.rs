//! Starts the real `cs-support-mcp` binary on `config.marty.toml` in reply-only mode, without
//! any OAuth, public-domain or admin settings, and checks which routes it serves.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const PROJECT_ID: &str = "7c1e9a52-3d4b-4f6a-8e2c-5b9d0a1f3e47";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

/// A copy of `config.marty.toml` that listens on a free local port and writes its audit log
/// under a fresh directory, with the window's data files given by absolute path.
struct WindowConfig {
    dir: PathBuf,
    path: PathBuf,
    port: u16,
}

impl WindowConfig {
    fn new(name: &str) -> Self {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let dir = std::env::temp_dir().join(format!(
            "reply-only-{name}-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create the test directory");
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("reserve a local port")
            .port();
        let data = manifest.join("data/marty");
        let body = std::fs::read_to_string(manifest.join("config.marty.toml"))
            .expect("read config.marty.toml")
            .replace(
                "bind_addr = \"0.0.0.0:8080\"",
                &format!("bind_addr = \"127.0.0.1:{port}\""),
            )
            .replace(
                "/data/audit/marty/audit.jsonl",
                &dir.join("audit.jsonl").to_string_lossy(),
            )
            .replace(
                "/data/audit/marty/search-improvement-queue.jsonl",
                &dir.join("queue.jsonl").to_string_lossy(),
            )
            .replace("data/marty", &data.to_string_lossy());
        let path = dir.join("config.marty.toml");
        std::fs::write(&path, body).expect("write the test config");
        Self { dir, path, port }
    }

    /// The service command with only the settings a reply-only window needs.
    fn command(&self, extra_args: &[&str], access_token: Option<&str>) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cs-support-mcp"));
        command
            .env_clear()
            .current_dir(&self.dir)
            .arg("--config")
            .arg(&self.path)
            .args(extra_args)
            .env("CS_SUPPORT_PROJECT_ID", PROJECT_ID)
            .env("VEGAPUNK_ENDPOINT", "http://127.0.0.1:9")
            .env("VEGAPUNK_BEARER_TOKEN", "business-credential")
            .env("CS_SUPPORT_LLM_API_KEY", "test-llm-key")
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some(token) = access_token {
            command.env("CS_SUPPORT_ACCESS_VEGAPUNK_BEARER_TOKEN", token);
        }
        command
    }
}

impl Drop for WindowConfig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Service(Child);

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Sends one HTTP/1.1 request and returns the status code, or `None` when nothing listens yet.
fn status(port: u16, method: &str, path: &str, headers: &[(&str, &str)]) -> Option<u16> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\
         Content-Type: application/json\r\nContent-Length: 2\r\n"
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n{}");
    stream.write_all(request.as_bytes()).ok()?;
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    response.split_whitespace().nth(1)?.parse().ok()
}

/// Runs a command that must fail at startup and returns its stderr.
fn startup_error(mut command: Command) -> String {
    let output = command.output().expect("run cs-support-mcp");
    assert!(!output.status.success(), "the service must refuse to start");
    String::from_utf8_lossy(&output.stderr).to_string()
}

#[test]
fn the_window_starts_reply_only_without_oauth_settings_and_serves_only_reply_and_health() {
    let config = WindowConfig::new("serve");
    let mut service = Service(
        config
            .command(&["--reply-only"], Some("access-credential"))
            .spawn()
            .expect("start cs-support-mcp"),
    );
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    while status(config.port, "GET", "/livez", &[]).is_none() {
        if let Some(exit) = service.0.try_wait().expect("poll the service") {
            let mut stderr = String::new();
            let _ = service
                .0
                .stderr
                .take()
                .map(|mut e| e.read_to_string(&mut stderr));
            panic!("the service exited with {exit}: {stderr}");
        }
        assert!(Instant::now() < deadline, "the service did not start");
        std::thread::sleep(Duration::from_millis(100));
    }

    for path in ["/livez", "/healthz"] {
        assert_eq!(status(config.port, "GET", path, &[]), Some(200), "{path}");
    }
    let reply = format!("/{PROJECT_ID}/api/reply");
    assert_eq!(
        status(config.port, "POST", &reply, &[]),
        Some(401),
        "the reply API is mounted and still requires the agent's key"
    );
    for (method, path) in [
        ("POST", format!("/{PROJECT_ID}/mcp")),
        ("GET", "/admin".to_string()),
        ("GET", "/admin/api/cases".to_string()),
        ("GET", format!("/{PROJECT_ID}/admin/api/cases")),
        (
            "GET",
            format!("/.well-known/oauth-protected-resource/{PROJECT_ID}/mcp"),
        ),
        ("GET", "/oauth/authorize".to_string()),
        ("POST", "/oauth/register".to_string()),
    ] {
        assert_eq!(
            status(config.port, method, &path, &[]),
            Some(404),
            "{method} {path} must not be served in reply-only mode"
        );
    }
}

#[test]
fn the_full_service_still_requires_its_oauth_settings() {
    let config = WindowConfig::new("full");
    let stderr = startup_error(config.command(&[], Some("access-credential")));
    assert!(stderr.contains("CS_SUPPORT_PUBLIC_DOMAIN"), "{stderr}");
}

#[test]
fn the_reply_only_window_requires_a_separate_access_credential() {
    let config = WindowConfig::new("access");
    let missing = startup_error(config.command(&["--reply-only"], None));
    assert!(
        missing.contains("CS_SUPPORT_ACCESS_VEGAPUNK_BEARER_TOKEN"),
        "{missing}"
    );
    let shared = startup_error(config.command(&["--reply-only"], Some("business-credential")));
    assert!(
        shared.contains("must not be used for access checks"),
        "{shared}"
    );
}

#[test]
fn reply_only_refuses_stdio() {
    let config = WindowConfig::new("stdio");
    let stderr = startup_error(config.command(&["--reply-only", "--stdio"], Some("access")));
    assert!(stderr.contains("--stdio"), "{stderr}");
}
