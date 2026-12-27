use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle, sleep},
    time::{Duration, Instant},
};

use tempfile::TempDir;

pub const BASE: &str = "https://media.example.com";
pub const PDF: &[u8] = b"%PDF-1.7 some text";
/// Secrets of the config, given as variables.
pub const SECRETS: [(&str, &str); 3] = [
    ("MASTER_KEY", "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE="),
    ("APP_SECRET", "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI="),
    (
        "OTHER_SECRET",
        "AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM=",
    ),
];
pub const S3_KEYS: [&str; 2] = ["VISIBLEID", "visible-secret"];
const LIMIT: Duration = Duration::from_secs(30);

/// `family` is encrypted and has no tenants. `my-bucket` is not, and has them.
/// The key `app-1` may do everything, `other-1` only write to `family`.
pub const CONFIG: &str = r#"
server:
  listen: 127.0.0.1:0
  public_url: { base: https://media.example.com }
storages:
  main: { type: fs, path: "${STORAGE}" }
encryption:
  active_key: 1
  keys: [{ id: 1, key: "${MASTER_KEY}" }]
issuers:
  app:
    keys: [{ id: app-1, secret: "${APP_SECRET}" }]
    allow:
      - { bucket: family, no_tenant: true, any_param: true, ops: [read, read_url, write, write_many] }
      - { bucket: my-bucket, no_tenant: true, tenants: [users, public], any_param: true, ops: [read, read_url, write, write_many] }
  other:
    keys: [{ id: other-1, secret: "${OTHER_SECRET}" }]
    allow: [{ bucket: family, no_tenant: true, ops: [write] }]
buckets:
  family:
    storage: main
    encryption: true
    files: { enabled: true, unknown: allow }
    images:
      enabled: true
      serve_orig: true
      variants:
        preview: { width: 64, height: 64, fit: inside, mode: lazy, formats: { "*": [jpeg] } }
  my-bucket:
    storage: main
    files: { enabled: true, unknown: allow }
    tenants:
      users:
        parameter: { name: user_id, pattern: "[0-9]{1,20}" }
        ttl: 90d
      public: { access: public }
"#;

/// Both files of the root spec, section 2.
pub fn examples() -> [String; 2] {
    let spec = concat!(env!("CARGO_MANIFEST_DIR"), "/../../SPEC.md");
    let spec = fs::read_to_string(spec).unwrap();
    let mut blocks = spec.split("```yaml\n").skip(1);
    [(); 2].map(|()| {
        let block = blocks.next().unwrap();
        block.split_once("```").unwrap().0.into()
    })
}

pub struct Env {
    pub dir: TempDir,
    vars: Vec<(String, String)>,
}

pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Env {
    pub fn new() -> Self {
        Self::with(CONFIG)
    }

    pub fn with(config: &str) -> Self {
        let dir = TempDir::new().unwrap();
        fs::create_dir(dir.path().join("storage")).unwrap();
        fs::write(dir.path().join("moxyd.yaml"), config).unwrap();
        let storage = dir.path().join("storage").to_str().unwrap().to_owned();
        let mut env = Self {
            dir,
            vars: vec![("STORAGE".into(), storage)],
        };
        for (name, value) in SECRETS {
            env.set(name, value);
        }
        env
    }

    pub fn set(&mut self, name: &str, value: &str) {
        self.vars.push((name.into(), value.into()));
    }

    pub fn unset_all(&mut self) {
        self.vars.clear();
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Runs in the folder with `moxyd.yaml`, and with no other variables.
    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_moxyd"));
        command
            .args(args)
            .current_dir(self.dir.path())
            .env_clear()
            .envs(self.vars.iter().cloned())
            .stdin(Stdio::null());
        command
    }

    pub fn run(&self, args: &[&str]) -> Output {
        let output = self.command(args).output().unwrap();
        Output {
            code: output.status.code().unwrap(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }

    /// The result of a command that succeeds. One line.
    pub fn result(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert_eq!((output.code, &*output.stderr), (0, ""), "{args:?}");
        let line = output.stdout.strip_suffix('\n').unwrap();
        assert!(!line.contains('\n'), "{line}");
        line.into()
    }

    /// The result of a command of `token`, signed by `app-1`.
    pub fn token(&self, args: &[&str]) -> String {
        self.result(&[&["token"], args, &["--key", "app-1"]].concat())
    }

    /// The error of a command that has no result.
    pub fn error(&self, code: i32, args: &[&str]) -> String {
        let output = self.run(args);
        assert_eq!(output.code, code, "{args:?} {}", output.stderr);
        assert_eq!(output.stdout, "", "{args:?}");
        assert!(output.stderr.contains("error: "), "{}", output.stderr);
        output.stderr
    }

    pub fn start(&self) -> Process {
        Process::new(self.command(&["serve"]))
    }

    /// Waits until it is ready.
    pub fn serve(&self) -> Server {
        let process = self.start();
        let line = process.wait_for("moxyd is ready");
        let line: serde_json::Value = serde_json::from_str(&line).unwrap();
        Server {
            address: line["address"].as_str().unwrap().parse().unwrap(),
            process,
        }
    }
}

/// A running `serve`. Killed on drop.
pub struct Process {
    child: Child,
    /// Lines of stdout and stderr.
    lines: Arc<Mutex<Vec<String>>>,
    readers: Vec<JoinHandle<()>>,
}

impl Process {
    fn new(mut command: Command) -> Self {
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let collect = |source: Box<dyn Read + Send>| {
            let lines = lines.clone();
            thread::spawn(move || {
                for line in BufReader::new(source).lines() {
                    lines.lock().unwrap().push(line.unwrap());
                }
            })
        };
        let readers = vec![
            collect(Box::new(child.stdout.take().unwrap())),
            collect(Box::new(child.stderr.take().unwrap())),
        ];
        Self {
            child,
            lines,
            readers,
        }
    }

    pub fn output(&self) -> String {
        self.lines.lock().unwrap().join("\n")
    }

    /// Returns the first line with this text.
    pub fn wait_for(&self, text: &str) -> String {
        let begin = Instant::now();
        while begin.elapsed() < LIMIT {
            let lines = self.lines.lock().unwrap();
            if let Some(line) = lines.iter().find(|line| line.contains(text)) {
                return line.clone();
            }
            drop(lines);
            sleep(Duration::from_millis(10));
        }
        panic!("no {text:?} in:\n{}", self.output());
    }

    pub fn signal(&self, name: &str) {
        let id = self.child.id().to_string();
        let status = Command::new("kill").args(["-s", name, &id]).status();
        assert!(status.unwrap().success());
    }

    pub fn try_wait(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().unwrap()
    }

    /// The exit code and the whole output.
    pub fn wait(mut self) -> (i32, String) {
        let begin = Instant::now();
        let status = loop {
            if let Some(status) = self.try_wait() {
                break status;
            }
            assert!(begin.elapsed() < LIMIT, "still running:\n{}", self.output());
            sleep(Duration::from_millis(10));
        };
        for reader in self.readers.drain(..) {
            reader.join().unwrap();
        }
        (status.code().expect("killed by a signal"), self.output())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Server {
    pub address: SocketAddr,
    pub process: Process,
}

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Server {
    pub fn connect(&self) -> TcpStream {
        let stream = TcpStream::connect(self.address).unwrap();
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        stream
    }

    /// `url` is one for clients, or only a path.
    pub fn request(&self, method: &str, url: &str, headers: &str, body: &[u8]) -> Response {
        let mut stream = self.connect();
        stream
            .write_all(head(method, url, headers, body.len()).as_bytes())
            .unwrap();
        stream.write_all(body).unwrap();
        response(stream)
    }

    pub fn get(&self, url: &str, headers: &str) -> Response {
        self.request("GET", url, headers, b"")
    }

    /// Returns the answer as JSON.
    pub fn upload(&self, url: &str, body: &[u8]) -> serde_json::Value {
        let response = self.request("POST", url, "", body);
        assert_eq!(response.status, 201);
        serde_json::from_slice(&response.body).unwrap()
    }

    /// Sends SIGTERM, and returns the exit code and the whole output.
    pub fn stop(self) -> (i32, String) {
        self.process.signal("TERM");
        self.process.wait()
    }
}

/// `headers` end with a line break, if there are any.
pub fn head(method: &str, url: &str, headers: &str, size: usize) -> String {
    let path = url.strip_prefix(BASE).unwrap_or(url);
    format!(
        "{method} {path} HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\
         Content-Length: {size}\r\n{headers}\r\n"
    )
}

pub fn response(mut stream: TcpStream) -> Response {
    let mut data = Vec::new();
    stream.read_to_end(&mut data).unwrap();
    let end = data
        .windows(4)
        .position(|part| part == b"\r\n\r\n")
        .unwrap();
    let head = str::from_utf8(&data[..end]).unwrap();
    Response {
        status: head.split(' ').nth(1).unwrap().parse().unwrap(),
        body: data[end + 4..].into(),
    }
}

/// Files below `dir` with their content, sorted.
pub fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files = Vec::new();
    let mut dirs = vec![dir.to_owned()];
    while let Some(next) = dirs.pop() {
        for entry in fs::read_dir(next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            let name = path.strip_prefix(dir).unwrap().to_str().unwrap().into();
            files.push((name, fs::read(&path).unwrap()));
        }
    }
    files.sort();
    files
}

pub fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// Accepts connections, but never answers. Tells when the first one is there.
pub fn silent_server() -> (SocketAddr, std::sync::mpsc::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, connected) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut streams = Vec::new();
        for stream in listener.incoming() {
            streams.push(stream);
            let _ = sender.send(());
        }
    });
    (address, connected)
}

/// The storage is on S3 at this address.
pub fn s3_config(address: SocketAddr) -> String {
    let [id, secret] = S3_KEYS;
    let s3 = format!(
        "{{ type: s3, endpoint: \"http://{address}\", bucket: b, access_key: {id}, secret_key: {secret} }}"
    );
    let config = CONFIG.replace(r#"{ type: fs, path: "${STORAGE}" }"#, &s3);
    assert_ne!(config, CONFIG);
    config
}
