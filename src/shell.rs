use std::{
    fs::{DirBuilder, OpenOptions, Permissions},
    io::{self, Read as _, Write as _},
    os::unix::{
        ffi::OsStrExt as _,
        fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _},
    },
    path::{Path, PathBuf},
    pin::Pin,
    rc::Rc,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

use nanocode_bytes::Bytes;
use nanocode_process_contracts::{
    ExecCommand, ExecCommandResult, ForegroundCommand, ForegroundExecutor, ForegroundOutput,
    ProcessFuture, ShellExecutor, WriteStdin, effective_token_limit, redact_and_limit,
};
use nanocode_python::{Budget, Command as Python};
use nanocode_shell::{
    Commands, Failure, Fetch, FileSystem, HostInfo, Identity, Kind, Limits, Machine, NoCommands,
    Remove, Reply, Request, Response, Stat, Write,
};
use nanocode_workspace::{Command, Config, Ended, Limit, Platform, Workspace};
use serde::{Deserialize, Serialize};

use crate::files::local;

const PYTHON: &str = "/usr/local/lib/python3.14";
const PROGRAMS: [&str; 5] = ["/bin", "/sbin", "/usr/bin", "/usr/sbin", "/usr/local/bin"];
const COMMAND_MEMORY: u64 = 256 << 20;
const FILE_BYTES: u64 = 256 << 20;
const OUTPUT: u64 = 1_000_000;
const OPERATIONS: u64 = 1_000_000;
const SLICE: u32 = 4096;
const WORKSPACE_TIMEOUT_MS: u64 = 600_000;
const STOPPED: &str = "the simulated shell stopped";

#[derive(Debug, Deserialize, Serialize)]
pub struct Ran {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub truncated: bool,
}

pub struct Shell {
    cwd: PathBuf,
    python: PathBuf,
    workspace: OnceLock<Result<Workspace, String>>,
    stopped: AtomicBool,
}

impl Shell {
    pub fn new(cwd: PathBuf, cache: PathBuf) -> Self {
        Self {
            python: cache.with_file_name("python"),
            cwd,
            workspace: OnceLock::new(),
            stopped: AtomicBool::new(false),
        }
    }

    pub async fn run(
        &self,
        script: &str,
        cwd: Option<&Path>,
        stdin: Option<&str>,
        timeout_ms: Option<u64>,
    ) -> Result<Ran, String> {
        if self.stopped.load(Ordering::Relaxed) {
            return Err(STOPPED.to_owned());
        }
        let workspace = self
            .workspace
            .get_or_init(|| start(&self.cwd, &self.python))
            .as_ref()
            .map_err(Clone::clone)?;
        let finished = workspace
            .run(Command {
                script: script.to_owned(),
                cwd: cwd
                    .unwrap_or(self.cwd.as_path())
                    .as_os_str()
                    .as_bytes()
                    .to_vec(),
                env: Vec::new(),
                stdin: stdin.map(|stdin| stdin.as_bytes().to_vec()),
                timeout: Some(Duration::from_millis(
                    timeout_ms.unwrap_or(WORKSPACE_TIMEOUT_MS),
                )),
            })
            .await?;
        let ran = finished.ran;
        let mut stderr = String::from_utf8_lossy(&ran.stderr).into_owned();
        let exit_code = match ran.ended {
            Ended::Exited(status) if finished.timed_out => {
                let _ = status;
                stderr.push_str("bash: the command timed out\n");
                124
            }
            Ended::Exited(status) => status,
            Ended::Cancelled => 130,
            Ended::Refused(limit) => {
                stderr.push_str(match limit {
                    Limit::Fuel => "bash: the script ran more commands than this shell allows\n",
                    Limit::Memory => "bash: the script held more memory than this shell allows\n",
                    Limit::Missing => "bash: the script needs a program this shell does not have\n",
                    Limit::Operations => {
                        "bash: the script touched more files than this shell allows\n"
                    }
                });
                126
            }
            Ended::Unanswered(what) => {
                stderr.push_str(&format!("bash: {what} is not available in this shell\n"));
                126
            }
        };
        Ok(Ran {
            stdout: String::from_utf8_lossy(&ran.stdout).into_owned(),
            stderr,
            exit_code,
            truncated: ran.truncated,
        })
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

fn start(cwd: &Path, python: &Path) -> Result<Workspace, String> {
    let container = std::env::temp_dir().parent().map(Path::to_path_buf);
    let home = if cfg!(target_os = "ios") {
        container
    } else {
        std::env::var_os("HOME").map(PathBuf::from)
    }
    .unwrap_or_else(|| cwd.to_path_buf());
    let root = Arc::new(python.to_path_buf());
    let network = tokio::runtime::Handle::try_current().ok();
    Workspace::start(Config {
        files: Arc::new(move || -> Rc<dyn FileSystem> { Rc::new(Disk(Arc::clone(&root))) }),
        machine: Arc::new(|| -> Rc<dyn Machine> { Rc::new(Platform) }),
        fetch: network.map(|handle| -> nanocode_workspace::Make<dyn Fetch> {
            Arc::new(move || -> Rc<dyn Fetch> { Rc::new(Network(handle.clone())) })
        }),
        credentials: None,
        identity: Identity {
            info: HostInfo::default(),
            pid: 1,
            user: b"user".to_vec(),
            group: b"user".to_vec(),
            home: home.as_os_str().as_bytes().to_vec(),
        },
        limits: Limits {
            fuel: u64::MAX,
            output: OUTPUT,
            file: FILE_BYTES,
            operations: OPERATIONS,
            depth: nanocode_shell::DEFAULT_DEPTH,
            memory: COMMAND_MEMORY,
        },
        commands: Arc::new(|| -> Rc<dyn Commands> {
            Rc::new(Python::new(
                Budget {
                    steps: u64::MAX,
                    time: Duration::MAX,
                    memory: None,
                    sleep: Duration::MAX,
                    depth: usize::MAX,
                },
                Rc::new(NoCommands),
            ))
        }),
        env: vec![(b"HOME".to_vec(), home.as_os_str().as_bytes().to_vec())],
        without: Vec::new(),
        strict: false,
        git: true,
        slice: SLICE,
    })
    .map_err(|error| format!("the simulated shell did not start: {error}"))
}

struct Disk(Arc<PathBuf>);

impl Disk {
    fn hidden(path: &[u8]) -> bool {
        PROGRAMS.iter().any(|dir| {
            path.strip_prefix(dir.as_bytes())
                .is_some_and(|rest| rest.starts_with(b"/"))
        })
    }

    fn real(&self, path: &[u8]) -> PathBuf {
        let path = Path::new(std::ffi::OsStr::from_bytes(path));
        match path.strip_prefix(PYTHON) {
            Ok(rest) if rest.as_os_str().is_empty() => self.0.to_path_buf(),
            Ok(rest) => self.0.join(rest),
            Err(_) => local(path),
        }
    }
}

fn stat_of(metadata: &std::fs::Metadata) -> Stat {
    let kind = if metadata.is_symlink() {
        Kind::Symlink
    } else if metadata.is_dir() {
        Kind::Dir
    } else {
        Kind::File
    };
    let mtime_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| {
            i64::try_from(since.as_nanos()).unwrap_or(i64::MAX)
        });
    Stat {
        kind,
        size: metadata.len(),
        mode: metadata.mode() & 0o7777,
        mtime_ns,
    }
}

impl FileSystem for Disk {
    fn stat(&self, path: &[u8], follow: bool) -> Reply<Stat> {
        if Self::hidden(path) {
            return Reply::Now(Err(io::ErrorKind::NotFound.into()));
        }
        let real = self.real(path);
        let metadata = if follow {
            std::fs::metadata(real)
        } else {
            std::fs::symlink_metadata(real)
        };
        Reply::Now(metadata.map(|metadata| stat_of(&metadata)))
    }

    fn read(&self, path: &[u8], limit: u64) -> Reply<Bytes> {
        if Self::hidden(path) {
            return Reply::Now(Err(io::ErrorKind::NotFound.into()));
        }
        let read = || -> io::Result<Bytes> {
            let file = std::fs::File::open(self.real(path))?;
            let mut data = Vec::new();
            file.take(limit.saturating_add(1)).read_to_end(&mut data)?;
            if data.len() as u64 > limit {
                return Err(io::Error::new(
                    io::ErrorKind::FileTooLarge,
                    "file too large",
                ));
            }
            Ok(Bytes::from(data))
        };
        Reply::Now(read())
    }

    fn write(&self, path: &[u8], data: &[u8], how: Write) -> Reply<()> {
        let mut options = OpenOptions::new();
        match how {
            Write::Replace => options.write(true).create(true).truncate(true),
            Write::Append => options.append(true).create(true),
            Write::New => options.write(true).create_new(true),
        };
        Reply::Now(
            options
                .open(self.real(path))
                .and_then(|mut file| file.write_all(data)),
        )
    }

    fn list(&self, path: &[u8]) -> Reply<Vec<Vec<u8>>> {
        if PROGRAMS.iter().any(|dir| dir.as_bytes() == path) || Self::hidden(path) {
            return Reply::Now(Ok(Vec::new()));
        }
        let list = || -> io::Result<Vec<Vec<u8>>> {
            let mut names = std::fs::read_dir(self.real(path))?
                .map(|entry| entry.map(|entry| entry.file_name().as_bytes().to_vec()))
                .collect::<io::Result<Vec<_>>>()?;
            names.sort();
            Ok(names)
        };
        Reply::Now(list())
    }

    fn mkdir(&self, path: &[u8], mode: u32) -> Reply<()> {
        Reply::Now(DirBuilder::new().mode(mode).create(self.real(path)))
    }

    fn remove(&self, path: &[u8], what: Remove) -> Reply<()> {
        let real = self.real(path);
        Reply::Now(match what {
            Remove::File => std::fs::remove_file(real),
            Remove::Dir => std::fs::remove_dir(real),
        })
    }

    fn rename(&self, from: &[u8], to: &[u8]) -> Reply<()> {
        Reply::Now(std::fs::rename(self.real(from), self.real(to)))
    }

    fn symlink(&self, target: &[u8], link: &[u8]) -> Reply<()> {
        Reply::Now(std::os::unix::fs::symlink(
            Path::new(std::ffi::OsStr::from_bytes(target)),
            self.real(link),
        ))
    }

    fn read_link(&self, path: &[u8]) -> Reply<Vec<u8>> {
        Reply::Now(
            std::fs::read_link(self.real(path))
                .map(|target| target.as_os_str().as_bytes().to_vec()),
        )
    }

    fn hard_link(&self, existing: &[u8], link: &[u8]) -> Reply<()> {
        Reply::Now(std::fs::hard_link(self.real(existing), self.real(link)))
    }

    fn set_mode(&self, path: &[u8], mode: u32) -> Reply<()> {
        Reply::Now(std::fs::set_permissions(
            self.real(path),
            Permissions::from_mode(mode),
        ))
    }

    fn set_mtime(&self, path: &[u8], mtime_ns: i64) -> Reply<()> {
        let set = || -> io::Result<()> {
            let at = UNIX_EPOCH + Duration::from_nanos(u64::try_from(mtime_ns).unwrap_or_default());
            OpenOptions::new()
                .write(true)
                .open(self.real(path))?
                .set_modified(at)
        };
        Reply::Now(set())
    }
}

struct Network(tokio::runtime::Handle);

impl Fetch for Network {
    fn fetch(
        &self,
        request: Request,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<Response, Failure>>>> {
        let running = self.0.spawn(fetch(request));
        Box::pin(async move {
            running
                .await
                .unwrap_or_else(|error| Err(Failure::Other(error.to_string())))
        })
    }
}

fn chain(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

fn failure(error: &reqwest::Error) -> Failure {
    if error.is_timeout() {
        Failure::Timeout
    } else if error.is_redirect() {
        Failure::Redirects
    } else if error.is_connect() {
        Failure::Connect
    } else {
        Failure::Other(chain(error))
    }
}

async fn fetch(request: Request) -> Result<Response, Failure> {
    let followed = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&followed);
    let most = request.follow;
    let policy = reqwest::redirect::Policy::custom(move |attempt| match most {
        Some(most) if counted.load(Ordering::Relaxed) < most => {
            counted.fetch_add(1, Ordering::Relaxed);
            attempt.follow()
        }
        Some(_) => attempt.error("too many redirects"),
        None => attempt.stop(),
    });
    let mut builder = reqwest::Client::builder()
        .redirect(policy)
        .connect_timeout(Duration::from_secs(30));
    if let Some(timeout) = request.timeout {
        builder = builder.timeout(timeout);
    }
    let client = builder.build().map_err(|error| failure(&error))?;
    let method = reqwest::Method::from_bytes(request.method.as_bytes())
        .map_err(|error| Failure::Other(error.to_string()))?;
    let mut sending = client.request(method, request.url.as_str());
    for (name, value) in &request.headers {
        sending = sending.header(name.as_str(), value.as_str());
    }
    if !request.body.is_empty() {
        sending = sending.body(request.body.to_vec());
    }
    let response = sending.send().await.map_err(|error| failure(&error))?;
    let status = response.status();
    let protocol = format!("{:?}", response.version());
    let url = response.url().to_string();
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            )
        })
        .collect();
    let body = response.bytes().await.map_err(|error| failure(&error))?;
    if body.len() as u64 > request.limit {
        return Err(Failure::TooLarge);
    }
    Ok(Response {
        protocol,
        status: status.as_u16(),
        reason: status.canonical_reason().unwrap_or_default().to_owned(),
        headers,
        body: Bytes::from(body.to_vec()),
        url,
        redirects: followed.load(Ordering::Relaxed),
    })
}

pub struct Simulated(pub Arc<Shell>);

impl ForegroundExecutor for Simulated {
    fn execute<'a>(
        &'a self,
        command: ForegroundCommand<'a>,
    ) -> ProcessFuture<'a, Result<ForegroundOutput, String>> {
        Box::pin(async move {
            let timeout = u64::try_from(command.timeout.as_millis()).unwrap_or(u64::MAX);
            let ran = self
                .0
                .run(
                    command.command,
                    Some(command.workspace),
                    None,
                    Some(timeout),
                )
                .await?;
            let (stdout, stdout_cut) = redact_and_limit(ran.stdout, &[], command.max_stdout);
            let (stderr, stderr_cut) = redact_and_limit(ran.stderr, &[], command.max_stderr);
            Ok(ForegroundOutput {
                stdout,
                stderr,
                exit_code: ran.exit_code,
                truncated: ran.truncated || stdout_cut || stderr_cut,
            })
        })
    }
}

impl ShellExecutor for Simulated {
    fn execute<'a>(
        &'a self,
        command: ExecCommand,
        workspace: &'a Path,
    ) -> ProcessFuture<'a, ExecCommandResult> {
        Box::pin(async move {
            let started = Instant::now();
            let cwd = command.workdir.as_deref().map_or_else(
                || workspace.to_path_buf(),
                |workdir| workspace.join(workdir),
            );
            match self.0.run(&command.script, Some(&cwd), None, None).await {
                Ok(ran) => {
                    let mut output = ran.stdout;
                    output.push_str(&ran.stderr);
                    let original = output.len().saturating_add(3) / 4;
                    let (output, _) = redact_and_limit(
                        output,
                        &[],
                        effective_token_limit(command.max_output_tokens),
                    );
                    ExecCommandResult {
                        error: None,
                        chunk_id: None,
                        wall_time_seconds: started.elapsed().as_secs_f64(),
                        exit_code: Some(ran.exit_code),
                        session_id: None,
                        original_token_count: Some(original),
                        output,
                        time_left_seconds: None,
                    }
                }
                Err(error) => ExecCommandResult::failed(started.elapsed(), error),
            }
        })
    }

    fn write_stdin(&self, request: WriteStdin) -> ProcessFuture<'_, ExecCommandResult> {
        Box::pin(async move {
            ExecCommandResult::failed(
                Duration::ZERO,
                format!(
                    "session {} is not running: this host's commands finish before exec_command returns",
                    request.session_id
                ),
            )
        })
    }

    fn terminate_all(&self) -> ProcessFuture<'_, ()> {
        Box::pin(async {})
    }
}
