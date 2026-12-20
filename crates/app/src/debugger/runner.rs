use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, ensure};
use editor_language::lsp;
use gpui::BackgroundExecutor;
use serde::{Deserialize, Serialize};

use super::{Breakpoint, Launch, Target};

const ATTACH: &str = include_str!("../../../../assets/node-attach.mjs");

const BOOTSTRAP: &str = include_str!("../../../../assets/node-debug.mjs");

#[derive(Serialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub(super) enum Action {
    Breakpoints { points: Vec<Breakpoint> },
    Variables { pause: u64, frame: usize },
    Pause,
    Continue,
    StepOver,
    StepInto,
    StepOut,
    Stop,
}

#[derive(Clone, Deserialize)]
pub(super) struct Frame {
    pub name: String,
    pub path: Option<PathBuf>,
    pub line: Option<usize>,
    pub column: Option<usize>,
}

#[derive(Deserialize)]
pub(super) struct Variable {
    pub name: String,
    pub value: String,
    pub scope: String,
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "camelCase")]
pub(super) enum Event {
    Ready,
    Verified {
        points: Vec<Breakpoint>,
    },
    Paused {
        pause: u64,
        frames: Vec<Frame>,
    },
    Resumed,
    Variables {
        pause: u64,
        frame: usize,
        items: Vec<Variable>,
    },
    Note {
        text: String,
    },
    #[serde(skip)]
    Output(String),
    #[serde(skip)]
    Finished {
        message: String,
        failed: bool,
    },
}

pub(super) async fn execute(
    target: Target,
    initial: Vec<Breakpoint>,
    commands: Receiver<Action>,
    events: async_channel::Sender<Event>,
    executor: BackgroundExecutor,
) {
    let result = run(&target, initial, commands, &events, executor).await;
    let failed = result.is_err();
    let message = result.unwrap_or_else(|error| format!("{error:#}"));
    let _ = events.send(Event::Finished { message, failed }).await;
}

fn launch_command(launch: &Launch, node: &std::ffi::OsStr, preload: &Path) -> Result<Command> {
    let entry = &launch.entry;
    let root = &launch.root;
    ensure!(
        entry.is_file(),
        "Не найден входной файл {}",
        entry.display()
    );
    let parent = entry.parent().context("У файла нет рабочей папки")?;
    let package = crate::project::node_package(root, parent);
    let cwd = launch.cwd.as_deref().unwrap_or(&package);
    ensure!(cwd.is_dir(), "Не найдена рабочая папка {}", cwd.display());
    let is_typescript = super::typescript(entry);
    let mapped = is_typescript
        && package
            .ancestors()
            .take_while(|path| path.starts_with(root))
            .any(|path| path.join("node_modules/tsx/package.json").is_file());
    let strip_types = if is_typescript && !mapped {
        ensure!(
            entry.extension().is_none_or(|ext| ext != "tsx"),
            "Для TSX нужен tsx в зависимостях пакета."
        );
        let version = command(node)
            .arg("--version")
            .output()
            .context("Не удалось запустить Node.js из PATH")?;
        let text = String::from_utf8_lossy(&version.stdout);
        let version = semver::Version::parse(text.trim().trim_start_matches('v'))
            .context("Не удалось определить версию Node.js")?;
        ensure!(
            (version.major, version.minor) >= (22, 6),
            "Для этого TypeScript-файла нужен Node.js 22.6+ или tsx в зависимостях пакета."
        );
        (version.major == 22 && version.minor < 18) || (version.major == 23 && version.minor < 6)
    } else {
        false
    };

    let mut child = command(node);
    child
        .arg("--import")
        .arg(lsp::file_uri(preload).context("Неверный путь к модулю отладки")?)
        .envs(launch.env.resolve()?)
        .env_remove("ARTSTORM_DEBUG_ATTACH")
        .env_remove("ARTSTORM_DEBUG_VITEST")
        .env(
            "ARTSTORM_DEBUG_MAPPED",
            if mapped || launch.test.is_some() {
                "1"
            } else {
                "0"
            },
        )
        .env_remove("ARTSTORM_DEBUG_GATE")
        .current_dir(cwd);
    if matches!(launch.test, Some((super::Framework::Vitest, _))) {
        child.env("ARTSTORM_DEBUG_VITEST", "runner");
    }
    if mapped {
        child.arg("--import");
        if cwd == package {
            child.arg("tsx");
        } else {
            // --import resolves bare modules from cwd. Resolve the loader in the
            // entry package even when the application runs in another directory.
            let loader = command(node)
                .current_dir(&package)
                .args([
                    "--input-type=module",
                    "--eval",
                    "console.log(import.meta.resolve('tsx'))",
                ])
                .output()
                .context("Не удалось найти загрузчик tsx")?;
            ensure!(
                loader.status.success(),
                "Не удалось найти tsx в {}",
                package.display()
            );
            child.arg(std::str::from_utf8(&loader.stdout)?.trim());
        }
    } else if strip_types {
        child.arg("--experimental-strip-types");
    }
    child.arg("--").arg(entry).args(&launch.args);
    Ok(child)
}

async fn run(
    target: &Target,
    initial: Vec<Breakpoint>,
    commands: Receiver<Action>,
    events: &async_channel::Sender<Event>,
    executor: BackgroundExecutor,
) -> Result<String> {
    let node = env::var_os("ARTSTORM_NODE").unwrap_or_else(|| {
        if cfg!(windows) {
            "node.exe".into()
        } else {
            "node".into()
        }
    });
    let attached = matches!(target, Target::Attach(_));
    let directory = tempfile::tempdir()?;
    let preload = directory.path().join("debug.mjs");
    let command_file = directory.path().join("commands.jsonl");
    let event_file = directory.path().join("events.jsonl");
    let log_file = directory.path().join("output.log");
    fs::write(&preload, BOOTSTRAP)?;
    let mut input = File::create(command_file)?;
    send(&mut input, &Action::Breakpoints { points: initial })?;
    let out = File::create(&log_file)?;
    let mut child = match target {
        Target::Launch(launch) => launch_command(launch, &node, &preload)?,
        Target::Attach(port) => {
            // The job owns only our Inspector client, never the existing process.
            fs::write(directory.path().join("attach.mjs"), ATTACH)?;
            let mut helper = command(&node);
            helper
                .args(["--no-warnings", "--experimental-websocket"])
                .arg(&preload)
                .env("ARTSTORM_DEBUG_ATTACH", port.to_string())
                .env_remove("NODE_OPTIONS")
                .env_remove("ARTSTORM_DEBUG_GATE");
            helper
        }
    };
    child
        .env("ARTSTORM_DEBUG_DIRECTORY", directory.path())
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out);
    #[cfg(windows)]
    let job = {
        let job = crate::process_job::ProcessJob::new()?;
        child.env("ARTSTORM_DEBUG_GATE", job.gate());
        job
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        child.process_group(0);
    }
    let mut process = Process {
        child: child
            .spawn()
            .context("Не удалось запустить Node.js из PATH")?,
        #[cfg(windows)]
        job: Some(job),
    };
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        process
            .job
            .as_ref()
            .unwrap()
            .start(process.child.as_raw_handle())?;
    }

    let mut event_offset = 0;
    let mut output_offset = 0;
    let started = Instant::now();
    let mut ready = false;
    let mut disconnecting = None;
    let stopped = if attached {
        "Отладчик отключён"
    } else {
        "Отладка остановлена"
    };
    loop {
        if events.is_closed() || disconnecting.is_some_and(|until| Instant::now() >= until) {
            return Ok(stopped.into());
        }
        while disconnecting.is_none() {
            match commands.try_recv() {
                Ok(Action::Stop) | Err(TryRecvError::Disconnected) => {
                    if !attached || !ready {
                        return Ok(stopped.into());
                    }
                    send(&mut input, &Action::Stop)?;
                    disconnecting = Some(Instant::now() + Duration::from_secs(2));
                }
                Ok(action) => send(&mut input, &action)?,
                Err(TryRecvError::Empty) => break,
            }
        }
        let status = process.child.try_wait()?;
        for event in read_events(&event_file, &mut event_offset)? {
            ready |= matches!(event, Event::Ready);
            let _ = events.send(event).await;
        }
        if let Some(text) = read_output(&log_file, &mut output_offset)? {
            let _ = events.send(Event::Output(text)).await;
        }
        if let Some(status) = status {
            if let Target::Attach(port) = target {
                return Ok(if disconnecting.is_some() {
                    stopped.into()
                } else if ready {
                    format!("Соединение с Node.js на порту {port} закрыто")
                } else {
                    anyhow::bail!(
                        "Не удалось подключиться к 127.0.0.1:{port}. Проверьте порт и --inspect"
                    )
                });
            }
            let message = status.code().map_or_else(
                || format!("Node.js завершился ({status})"),
                |code| crate::runs::exit_message(code, status.success()),
            );
            ensure!(status.success(), "{message}");
            return Ok(message);
        }
        ensure!(
            ready || started.elapsed() < Duration::from_secs(15),
            "Inspector не подключился за 15 секунд"
        );
        executor.timer(Duration::from_millis(40)).await;
    }
}

fn command(program: &std::ffi::OsStr) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn send(file: &mut File, action: &Action) -> Result<()> {
    let mut line = serde_json::to_vec(action)?;
    line.push(b'\n');
    file.write_all(&line)?;
    Ok(())
}

fn read_events(path: &Path, offset: &mut u64) -> Result<Vec<Event>> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    file.seek(SeekFrom::Start(*offset))?;
    let mut reader = BufReader::new(file);
    let mut events = Vec::new();
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 && line.ends_with(b"\n") {
        *offset += line.len() as u64;
        events.push(serde_json::from_slice(&line).context("Ответ Node.js Inspector")?);
        line.clear();
    }
    Ok(events)
}

fn read_output(path: &Path, offset: &mut u64) -> Result<Option<String>> {
    let mut file = OpenOptions::new().read(true).open(path)?;
    let length = file.metadata()?.len();
    let start = (*offset).max(length.saturating_sub(32 * 1024));
    if start == length {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(length - start).read_to_end(&mut bytes)?;
    *offset = start + bytes.len() as u64;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

struct Process {
    child: Child,
    #[cfg(windows)]
    job: Option<crate::process_job::ProcessJob>,
}

impl Drop for Process {
    fn drop(&mut self) {
        #[cfg(windows)]
        drop(self.job.take());
        #[cfg(unix)]
        unsafe {
            libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
