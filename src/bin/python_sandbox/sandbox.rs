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
/// Enough for a few images, which `show_images.py` has made smaller.
const MAX_IMAGE_BYTES: u64 = 8_000_000;
/// Runs after the program, in the same container.
const SHOW_IMAGES: &str = include_str!("show_images.py");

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
    #[error("the image could not be opened: {0}")]
    NotShown(String),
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

/// What a program printed, and the images it saved to show them.
#[derive(Debug)]
pub struct Output {
    pub text: String,
    pub images: Vec<Image>,
}

#[derive(Debug)]
pub struct Image {
    pub media_type: String,
    /// In base64.
    pub data: String,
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
             temporary files in /tmp. To see an image, such as a picture, a chart or an enlarged \
             part of one, let the program save it as /tmp/show.png, or as /tmp/show1.png and so \
             on for up to 4 images.{files}",
            self.time_limit.as_secs()
        )
    }

    /// Returns what the program printed, with a note if it did not end well, and its images.
    pub async fn run(&self, code: &str) -> Result<Output, SandboxError> {
        // The limit also holds inside, so that the container ends even if this server is gone.
        // The images go to standard error, apart from what the program prints.
        let script = format!(
            "timeout --kill-after=1 {} python -u - 2>&1
            status=$?
            if ls /tmp/show* >/dev/null 2>&1; then
                timeout --kill-after=1 10 python -I -c \"$0\" >&2 2>/dev/null ||
                    echo 'problem:the images could not be read' >&2
            fi
            exit $status",
            self.time_limit.as_secs()
        );
        let name = new_name();
        let started = Instant::now();
        let mut container = self.start(&name, &script, self.folder.as_ref())?;
        let mut output = Vec::new();
        let mut shown = Vec::new();
        let finished = time::timeout(
            self.time_limit + self.grace,
            exchange(&mut container, code.as_bytes(), &mut output, &mut shown),
        )
        .await;
        let (images, mut notes) = read_shown(&shown);
        let note = match finished {
            Ok(end) => match end? {
                End::Exited(status) => match status.code() {
                    Some(0) if output.is_empty() && notes.is_empty() => {
                        Some("the program printed nothing".to_string())
                    }
                    Some(0) => None,
                    Some(NOT_STARTED) if output.is_empty() => {
                        let complaint = String::from_utf8_lossy(&shown).trim().to_string();
                        return Err(SandboxError::NotStarted(complaint));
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
        notes.extend(note);
        if !notes.is_empty() && !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        let notes: Vec<_> = notes.iter().map(|note| format!("[{note}]")).collect();
        text.push_str(&notes.join("\n"));
        Ok(Output { text, images })
    }

    /// Opens an image, which may be harmful, in a container of its own.
    pub async fn show(&self, image: &[u8]) -> Result<Image, SandboxError> {
        let script = format!(
            "cat > /tmp/show
            timeout --kill-after=1 {} python -I -c \"$0\" >&2 2>/dev/null ||
                echo 'problem:it takes too much time or memory' >&2",
            self.time_limit.as_secs()
        );
        let name = new_name();
        let mut container = self.start(&name, &script, None)?;
        let mut output = Vec::new();
        let mut shown = Vec::new();
        let finished = time::timeout(
            self.time_limit + self.grace,
            exchange(&mut container, image, &mut output, &mut shown),
        )
        .await;
        match finished {
            Ok(end) => match end? {
                End::Exited(status) if status.code() == Some(NOT_STARTED) => {
                    let complaint = String::from_utf8_lossy(&shown).trim().to_string();
                    return Err(SandboxError::NotStarted(complaint));
                }
                End::Exited(_) => {}
                End::TooMuchOutput => self.kill(&name).await?,
            },
            Err(_) => {
                self.kill(&name).await?;
                return Err(SandboxError::NotShown("it took too long".to_string()));
            }
        }
        let (images, notes) = read_shown(&shown);
        images.into_iter().next().ok_or_else(|| {
            let reason = match notes.is_empty() {
                true => "nothing came back".to_string(),
                false => notes.join(", "),
            };
            SandboxError::NotShown(reason)
        })
    }

    fn start(&self, name: &str, script: &str, folder: Option<&Folder>) -> io::Result<Child> {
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
        match folder {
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
            .args([IMAGE, "sh", "-c", script, SHOW_IMAGES])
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

fn new_name() -> String {
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let run = RUNS.fetch_add(1, Ordering::Relaxed);
    format!("ragent-python-{}-{run}", process::id())
}

/// Why the exchange with a container ended before the container did.
#[derive(Debug, Error)]
enum Halt {
    #[error("too much output")]
    TooMuchOutput,
    #[error(transparent)]
    Failed(#[from] io::Error),
}

async fn exchange(
    container: &mut Child,
    input: &[u8],
    output: &mut Vec<u8>,
    shown: &mut Vec<u8>,
) -> io::Result<End> {
    let (Some(mut stdin), Some(stdout), Some(stderr)) = (
        container.stdin.take(),
        container.stdout.take(),
        container.stderr.take(),
    ) else {
        return Err(io::Error::other("the container has no input or output"));
    };
    let send = async move {
        // A container that did not start takes no input, and its exit code says so.
        let _ = stdin.write_all(input).await;
        drop(stdin);
        Ok(())
    };
    let receive = async {
        let mut limited = stdout.take(MAX_OUTPUT_BYTES as u64 + 1);
        limited.read_to_end(output).await?;
        if output.len() > MAX_OUTPUT_BYTES {
            return Err(Halt::TooMuchOutput);
        }
        Ok(())
    };
    let receive_shown = async {
        let mut limited = stderr.take(MAX_IMAGE_BYTES);
        limited.read_to_end(shown).await?;
        // The container cannot end while it still has something to write.
        tokio::io::copy(&mut limited.into_inner(), &mut tokio::io::sink()).await?;
        Ok(())
    };
    match tokio::try_join!(send, receive, receive_shown) {
        Ok(_) => Ok(End::Exited(container.wait().await?)),
        Err(Halt::TooMuchOutput) => Ok(End::TooMuchOutput),
        Err(Halt::Failed(error)) => Err(error),
    }
}

/// Reads the lines printed by `show_images.py`. Others are from Docker itself.
fn read_shown(shown: &[u8]) -> (Vec<Image>, Vec<String>) {
    let mut images = Vec::new();
    let mut notes = Vec::new();
    let shown = String::from_utf8_lossy(shown);
    for line in shown.split_inclusive('\n') {
        // Without it, the rest of the line is missing.
        let Some(line) = line.strip_suffix('\n') else {
            break;
        };
        if let Some((media_type, data)) = line
            .strip_prefix("image:")
            .and_then(|image| image.split_once(':'))
        {
            images.push(Image {
                media_type: media_type.to_string(),
                data: data.to_string(),
            });
        } else if let Some(problem) = line.strip_prefix("problem:") {
            notes.push(problem.to_string());
        }
    }
    match images.len() {
        0 => {}
        1 => notes.push("1 image shown".to_string()),
        count => notes.push(format!("{count} images shown, in the order of their names")),
    }
    (images, notes)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A sandbox whose programs are shell scripts, run by a stand-in for Docker. An image is
    /// also run as a script.
    pub fn sandbox() -> Sandbox {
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
        let output = sandbox().run("echo hello").await.unwrap();

        assert_eq!(output.text, "hello\n");
        assert!(output.images.is_empty());
    }

    #[tokio::test]
    async fn says_when_the_program_printed_nothing() {
        let output = sandbox().run("true").await.unwrap().text;

        assert_eq!(output, "[the program printed nothing]");
    }

    #[tokio::test]
    async fn returns_the_images_the_program_saved() {
        let code = "
            echo 'WARNING: from Docker itself' >&2
            echo 'image:image/png:aGk=' >&2
            echo 'problem:cannot show b' >&2
            echo 'image:image/jpeg:aG8=' >&2";

        let output = sandbox().run(code).await.unwrap();

        assert_eq!(
            output.text,
            "[cannot show b]\n[2 images shown, in the order of their names]"
        );
        let images: Vec<_> = output
            .images
            .iter()
            .map(|image| (image.media_type.as_str(), image.data.as_str()))
            .collect();
        assert_eq!(images, [("image/png", "aGk="), ("image/jpeg", "aG8=")]);
    }

    #[tokio::test]
    async fn drops_an_image_that_did_not_arrive_whole() {
        let code = "printf 'image:image/png:' >&2; head -c 9000000 /dev/zero | tr '\\0' A >&2";

        let output = sandbox().run(code).await.unwrap();

        assert!(output.images.is_empty());
        assert_eq!(output.text, "[the program printed nothing]");
    }

    #[tokio::test]
    async fn says_that_the_program_failed_after_what_it_printed() {
        let output = sandbox().run("printf oops; exit 1").await.unwrap().text;

        assert_eq!(output, "oops\n[the program failed: exit status: 1]");
    }

    #[tokio::test]
    async fn kills_a_container_that_does_not_stop_in_time() {
        let code = format!("{PRINT_NAME}exec sleep 30");

        let output = sandbox().run(&code).await.unwrap().text;

        assert!(output.contains("more than 1 seconds"), "{output}");
        assert!(was_killed(&output));
    }

    #[tokio::test]
    async fn blames_the_time_limit_when_the_program_had_to_be_killed() {
        let sandbox = Sandbox {
            grace: Duration::from_secs(5),
            ..sandbox()
        };

        let late = sandbox.run("sleep 1.1; exit 137").await.unwrap().text;
        let early = sandbox.run("exit 137").await.unwrap().text;

        assert!(late.contains("more than 1 seconds"), "{late}");
        assert!(early.contains("too much memory"), "{early}");
    }

    #[tokio::test]
    async fn kills_a_container_that_prints_too_much() {
        let code = format!("{PRINT_NAME}exec yes");

        let output = sandbox().run(&code).await.unwrap().text;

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

        let arguments = sandbox.run("echo $DOCKER_ARGS").await.unwrap().text;

        let mount = format!(
            "--mount type=bind,source={},target=/files,readonly --workdir /files",
            folder.display()
        );
        assert!(arguments.contains(&mount), "{arguments}");
        assert!(sandbox.description().contains("/files"));
    }

    #[tokio::test]
    async fn shows_the_program_no_folder_unless_told_to() {
        let arguments = sandbox().run("echo $DOCKER_ARGS").await.unwrap().text;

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
    async fn opens_an_image() {
        let image = sandbox().show(b"echo image:image/png:aGk= >&2").await;

        let image = image.unwrap();
        assert_eq!(image.media_type, "image/png");
        assert_eq!(image.data, "aGk=");
    }

    #[tokio::test]
    async fn opens_an_image_without_network_or_the_users_files() {
        let sandbox = Sandbox {
            folder: Some(Folder::open(Path::new("/tmp")).unwrap()),
            ..sandbox()
        };

        let error = sandbox.show(b"echo problem:$DOCKER_ARGS >&2").await;

        let arguments = error.unwrap_err().to_string();
        assert!(arguments.contains("--network none"), "{arguments}");
        assert!(!arguments.contains("--mount"), "{arguments}");
    }

    #[tokio::test]
    async fn says_why_an_image_cannot_be_opened() {
        for (image, reason) in [
            ("echo 'problem:not an image' >&2", "not an image"),
            ("true", "nothing came back"),
            ("exec sleep 30", "it took too long"),
            ("exec yes", "nothing came back"),
        ] {
            let error = sandbox().show(image.as_bytes()).await.unwrap_err();

            assert_eq!(
                error.to_string(),
                format!("the image could not be opened: {reason}")
            );
        }
        let error = sandbox().show(b"echo no such image >&2; exit 125").await;
        assert_eq!(
            error.unwrap_err().to_string(),
            "the sandbox did not start: no such image"
        );
    }

    #[tokio::test]
    async fn isolates_the_program() {
        let arguments = sandbox().run("echo $DOCKER_ARGS").await.unwrap().text;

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
