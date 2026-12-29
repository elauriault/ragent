use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{self, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::time;

const IMAGE: &str = "ragent-python:1";
const NOBODY: &str = "65534:65534";
const TIME_LIMIT: Duration = Duration::from_secs(60);
/// How much longer to wait for the container to stop by itself. Together with the time limit,
/// this must stay below the time that ragent waits for a tool.
const GRACE: Duration = Duration::from_secs(20);
const MAX_OUTPUT_BYTES: usize = 20_000;

// Exit codes: of `docker run` when it could not start the container, of `timeout` when the
// time was up, and of a program that was killed.
const NOT_STARTED: i32 = 125;
const TIME_UP: i32 = 124;
const KILLED: i32 = 137;

#[derive(Debug, Error)]
pub enum SandboxError {
    #[error("cannot run Docker: {0}")]
    Docker(#[from] io::Error),
    #[error("the sandbox did not start: {0}")]
    NotStarted(String),
}

/// A folder that programs can read but not change.
pub struct Folder {
    path: PathBuf,
    owner: String,
}

impl Folder {
    pub fn open(path: &Path) -> io::Result<Self> {
        let path = path.canonicalize()?;
        let metadata = path.metadata()?;
        if !metadata.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(Self {
            path,
            owner: format!("{}:{}", metadata.uid(), metadata.gid()),
        })
    }
}

/// Runs each program in a new container, which is removed afterwards.
pub struct Sandbox {
    docker: PathBuf,
    folder: Option<Folder>,
    time_limit: Duration,
    grace: Duration,
}

enum End {
    Exited(ExitStatus),
    TooMuchOutput,
}

impl Sandbox {
    pub fn new(folder: Option<Folder>) -> Self {
        Self {
            docker: "docker".into(),
            folder,
            time_limit: TIME_LIMIT,
            grace: GRACE,
        }
    }

    pub fn description(&self) -> String {
        let files = match self.folder {
            Some(_) => {
                " The user's files are in /files, which is the current directory and read-only."
            }
            None => "",
        };
        format!(
            "Run a Python program and return what it prints. Every run starts afresh, without \
             network access, and may take {} seconds. Besides the standard library, it has \
             pandas, openpyxl, pypdf, python-docx, python-pptx, pillow and sympy. It can write \
             temporary files in /tmp.{files}",
            self.time_limit.as_secs()
        )
    }

    /// Returns what the program printed, with a note if it did not end well.
    pub async fn run(&self, code: &str) -> Result<String, SandboxError> {
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        let run = RUNS.fetch_add(1, Ordering::Relaxed);
        let name = format!("ragent-python-{}-{run}", process::id());

        let started = Instant::now();
        let mut container = self.start(&name)?;
        let mut output = Vec::new();
        let finished = time::timeout(
            self.time_limit + self.grace,
            exchange(&mut container, code, &mut output),
        )
        .await;
        let note = match finished {
            Ok(end) => match end? {
                End::Exited(status) => match status.code() {
                    Some(0) if output.is_empty() => Some("the program printed nothing".to_string()),
                    Some(0) => None,
                    Some(NOT_STARTED) if output.is_empty() => {
                        return Err(SandboxError::NotStarted(complaint(&mut container).await?));
                    }
                    Some(TIME_UP) => Some(self.time_is_up()),
                    // A program that ignores the request to stop is killed.
                    Some(KILLED) if started.elapsed() >= self.time_limit => Some(self.time_is_up()),
                    Some(KILLED) => {
                        Some("the program was killed, probably for using too much memory".into())
                    }
                    _ => Some(format!("the program failed: {status}")),
                },
                End::TooMuchOutput => {
                    self.kill(&name).await?;
                    output.truncate(MAX_OUTPUT_BYTES);
                    Some(format!(
                        "the program was stopped, because it printed more than {MAX_OUTPUT_BYTES} bytes"
                    ))
                }
            },
            Err(_) => {
                self.kill(&name).await?;
                Some(self.time_is_up())
            }
        };
        let mut text = String::from_utf8_lossy(&output).into_owned();
        if let Some(note) = note {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&format!("[{note}]"));
        }
        Ok(text)
    }

    fn start(&self, name: &str) -> io::Result<Child> {
        // The limit also holds inside, so that the container ends even if this server is gone.
        let limited = format!(
            "exec timeout --kill-after=1 {} python -u - 2>&1",
            self.time_limit.as_secs()
        );
        let mut command = Command::new(&self.docker);
        command
            .args(["run", "--rm", "--interactive", "--name", name])
            .args(["--pull", "never", "--log-driver", "none"])
            .args([
                "--network",
                "none",
                "--read-only",
                "--tmpfs",
                "/tmp:size=64m",
            ])
            .args(["--memory", "512m", "--memory-swap", "512m"])
            .args(["--cpus", "1", "--pids-limit", "64"])
            .args(["--cap-drop", "ALL", "--security-opt", "no-new-privileges"])
            .kill_on_drop(true);
        match &self.folder {
            Some(folder) => {
                let source = folder.path.display();
                let mount = format!("type=bind,source={source},target=/files,readonly");
                command.args(["--mount", &mount, "--workdir", "/files"]);
                // Others may not be allowed to read the files.
                command.args(["--user", &folder.owner]);
            }
            None => {
                command.args(["--user", NOBODY]);
            }
        }
        command
            .args([IMAGE, "sh", "-c", &limited])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    }

    /// Stopping the `docker run` command would leave the container running.
    async fn kill(&self, name: &str) -> io::Result<()> {
        Command::new(&self.docker)
            .args(["kill", name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await?;
        Ok(())
    }

    fn time_is_up(&self) -> String {
        let seconds = self.time_limit.as_secs();
        format!("the program was stopped, because it took more than {seconds} seconds")
    }
}

async fn exchange(container: &mut Child, code: &str, output: &mut Vec<u8>) -> io::Result<End> {
    let (Some(mut stdin), Some(stdout)) = (container.stdin.take(), container.stdout.take()) else {
        return Err(io::Error::other("the container has no input or output"));
    };
    let send = async move {
        // A container that did not start takes no input, and its exit code says so.
        let _ = stdin.write_all(code.as_bytes()).await;
    };
    let mut limited = stdout.take(MAX_OUTPUT_BYTES as u64 + 1);
    let (_, received) = tokio::join!(send, limited.read_to_end(output));
    received?;
    if output.len() > MAX_OUTPUT_BYTES {
        return Ok(End::TooMuchOutput);
    }
    Ok(End::Exited(container.wait().await?))
}

/// What Docker itself had to say, since the program's own errors are part of its output.
async fn complaint(container: &mut Child) -> io::Result<String> {
    let mut text = String::new();
    if let Some(mut stderr) = container.stderr.take() {
        stderr.read_to_string(&mut text).await?;
    }
    Ok(text.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sandbox whose programs are shell scripts, run by a stand-in for Docker.
    fn sandbox() -> Sandbox {
        Sandbox {
            docker: concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_docker.sh").into(),
            folder: None,
            time_limit: Duration::from_secs(1),
            grace: Duration::ZERO,
        }
    }

    fn was_killed(output: &str) -> bool {
        let name = output.lines().next().unwrap();
        let marker = Path::new("/tmp").join(format!("{name}.killed"));
        std::fs::remove_file(marker).is_ok()
    }

    const PRINT_NAME: &str = "echo $DOCKER_ARGS | grep -o 'ragent-python-[0-9]*-[0-9]*'\n";

    #[tokio::test]
    async fn returns_what_the_program_prints() {
        assert_eq!(sandbox().run("echo hello").await.unwrap(), "hello\n");
    }

    #[tokio::test]
    async fn says_when_the_program_printed_nothing() {
        let output = sandbox().run("true").await.unwrap();

        assert_eq!(output, "[the program printed nothing]");
    }

    #[tokio::test]
    async fn says_that_the_program_failed_after_what_it_printed() {
        let output = sandbox().run("printf oops; exit 1").await.unwrap();

        assert_eq!(output, "oops\n[the program failed: exit status: 1]");
    }

    #[tokio::test]
    async fn kills_a_container_that_does_not_stop_in_time() {
        let code = format!("{PRINT_NAME}exec sleep 30");

        let output = sandbox().run(&code).await.unwrap();

        assert!(output.contains("more than 1 seconds"), "{output}");
        assert!(was_killed(&output));
    }

    #[tokio::test]
    async fn blames_the_time_limit_when_the_program_had_to_be_killed() {
        let sandbox = Sandbox {
            grace: Duration::from_secs(5),
            ..sandbox()
        };

        let late = sandbox.run("sleep 1.1; exit 137").await.unwrap();
        let early = sandbox.run("exit 137").await.unwrap();

        assert!(late.contains("more than 1 seconds"), "{late}");
        assert!(early.contains("too much memory"), "{early}");
    }

    #[tokio::test]
    async fn kills_a_container_that_prints_too_much() {
        let code = format!("{PRINT_NAME}exec yes");

        let output = sandbox().run(&code).await.unwrap();

        assert!(output.contains("more than 20000 bytes"), "{output}");
        assert!(output.len() < MAX_OUTPUT_BYTES + 100);
        assert!(was_killed(&output));
    }

    #[tokio::test]
    async fn reports_why_the_container_did_not_start() {
        let code = "echo 'no such image' >&2; exit 125";

        let error = sandbox().run(code).await.unwrap_err();

        assert_eq!(
            error.to_string(),
            "the sandbox did not start: no such image"
        );
    }

    #[tokio::test]
    async fn shows_the_program_one_folder_that_it_cannot_change() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("prompts");
        let sandbox = Sandbox {
            folder: Some(Folder::open(&folder).unwrap()),
            ..sandbox()
        };

        let arguments = sandbox.run("echo $DOCKER_ARGS").await.unwrap();

        let mount = format!(
            "--mount type=bind,source={},target=/files,readonly --workdir /files",
            folder.display()
        );
        assert!(arguments.contains(&mount), "{arguments}");
        assert!(sandbox.description().contains("/files"));
    }

    #[tokio::test]
    async fn shows_the_program_no_folder_unless_told_to() {
        let arguments = sandbox().run("echo $DOCKER_ARGS").await.unwrap();

        assert!(!arguments.contains("--mount"), "{arguments}");
        assert!(!sandbox().description().contains("/files"));
    }

    #[test]
    fn refuses_something_that_is_not_a_folder() {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");

        assert!(Folder::open(&file).is_err());
        assert!(Folder::open(Path::new("/no/such/folder")).is_err());
    }

    #[tokio::test]
    async fn isolates_the_program() {
        let arguments = sandbox().run("echo $DOCKER_ARGS").await.unwrap();

        for expected in [
            "--network none",
            "--read-only",
            "--memory 512m",
            "--pids-limit 64",
            "--cap-drop ALL",
            "--security-opt no-new-privileges",
            "--user 65534:65534",
        ] {
            assert!(arguments.contains(expected), "{expected}: {arguments}");
        }
    }
}
