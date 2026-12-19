use std::{
    env,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

use anyhow::{Context as _, Result};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};

use crate::npm::Script;

#[cfg(windows)]
mod windows;

#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) const INITIAL_SIZE: PtySize = PtySize {
    rows: 14,
    cols: 80,
    pixel_width: 0,
    pixel_height: 0,
};

pub(super) struct Screen {
    pub parser: vt100::Parser<Responses>,
    pub status: Status,
}

pub(super) enum Status {
    Starting,
    Running,
    Stopping,
    Done(String, bool),
}

#[derive(Default)]
pub(super) struct Responses(Vec<u8>);

impl vt100::Callbacks for Responses {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        intermediate: Option<u8>,
        _: Option<u8>,
        params: &[&[u16]],
        action: char,
    ) {
        // ConPTY requests the cursor position before it displays the shell.
        if intermediate.is_none() && action == 'n' && params == [&[6][..]] {
            let (row, col) = screen.cursor_position();
            let _ = write!(self.0, "\x1b[{};{}R", row + 1, col + 1);
        }
    }
}

pub(super) struct Session {
    pub screen: Arc<Mutex<Screen>>,
    commands: mpsc::Sender<Command>,
}

enum Command {
    Input(Vec<u8>),
    Resize(PtySize),
    Stop,
    Restart,
}

pub(super) enum Launch {
    Shell(PathBuf),
    Npm(Script),
}

impl Launch {
    fn script(&self) -> Option<&Script> {
        match self {
            Self::Shell(_) => None,
            Self::Npm(script) => Some(script),
        }
    }

    fn status(&self, result: Result<Outcome>) -> String {
        match (self, result) {
            (Self::Shell(_), Ok(Outcome::Exited(status))) => {
                format!("Оболочка завершилась ({status})")
            }
            (Self::Npm(_), Ok(Outcome::Exited(status))) => {
                crate::runs::exit_message(status.exit_code(), status.success())
            }
            (_, Ok(Outcome::Stopped)) => "Скрипт остановлен".into(),
            (_, Ok(Outcome::Closed)) => "Терминал закрыт".into(),
            (Self::Npm(script), Err(error)) => {
                format!(
                    "Не удалось выполнить npm run {} · {} · {error:#}",
                    script.name, script.package
                )
            }
            (Self::Shell(_), Err(error)) => format!("Ошибка терминала: {error:#}"),
            (_, Ok(Outcome::Restart)) => unreachable!(),
        }
    }
}

enum Outcome {
    Exited(portable_pty::ExitStatus),
    Stopped,
    Closed,
    Restart,
}

fn parser(size: PtySize) -> vt100::Parser<Responses> {
    vt100::Parser::new_with_callbacks(size.rows, size.cols, 2000, Responses::default())
}

impl Session {
    #[cfg(test)]
    pub fn spawn(launch: Launch, updates: async_channel::Sender<()>) -> io::Result<Self> {
        Self::spawn_tracked(launch, updates, async_channel::bounded(1).0)
    }

    pub fn spawn_tracked(
        launch: Launch,
        updates: async_channel::Sender<()>,
        worker: async_channel::Sender<()>,
    ) -> io::Result<Self> {
        let screen = Arc::new(Mutex::new(Screen {
            parser: parser(INITIAL_SIZE),
            status: Status::Starting,
        }));
        let (commands, receiver) = mpsc::channel();
        let worker_screen = screen.clone();
        thread::Builder::new()
            .name("terminal-session".into())
            .spawn(move || {
                work(launch, receiver, worker_screen, updates);
                drop(worker);
            })?;
        Ok(Self { screen, commands })
    }

    pub fn write(&self, bytes: Vec<u8>) {
        self.screen
            .lock()
            .unwrap()
            .parser
            .screen_mut()
            .set_scrollback(0);
        let _ = self.commands.send(Command::Input(bytes));
    }

    pub fn resize(&self, size: PtySize) {
        let _ = self.commands.send(Command::Resize(size));
    }

    pub fn stop_script(&self) {
        let _ = self.commands.send(Command::Stop);
    }

    pub fn restart_script(&self) {
        let _ = self.commands.send(Command::Restart);
    }
}

fn work(
    launch: Launch,
    commands: mpsc::Receiver<Command>,
    screen: Arc<Mutex<Screen>>,
    updates: async_channel::Sender<()>,
) {
    let mut size = INITIAL_SIZE;
    loop {
        {
            let mut state = screen.lock().unwrap();
            state.parser = parser(size);
            state.status = Status::Starting;
        }
        let _ = updates.try_send(());
        let result = match run(&launch, &mut size, &commands, &screen, &updates) {
            Ok(Outcome::Restart) => continue,
            Ok(Outcome::Closed) => return,
            result => result,
        };
        let error = result.is_err();
        let failed = error || matches!(&result, Ok(Outcome::Exited(status)) if !status.success());
        let message = launch.status(result);
        {
            let mut state = screen.lock().unwrap();
            if error && launch.script().is_some() {
                let line = format!("\r\n{message}\r\n");
                state.parser.process(line.as_bytes());
            }
            state.status = Status::Done(message, failed);
        }
        let _ = updates.try_send(());
        if matches!(launch, Launch::Shell(_)) {
            return;
        }
        loop {
            match commands.recv() {
                Ok(Command::Restart) => break,
                Ok(Command::Resize(new_size)) => {
                    size = new_size;
                    screen
                        .lock()
                        .unwrap()
                        .parser
                        .screen_mut()
                        .set_size(size.rows, size.cols);
                    let _ = updates.try_send(());
                }
                Ok(Command::Input(_) | Command::Stop) => {}
                Err(_) => return,
            }
        }
    }
}

fn shell(root: &Path) -> CommandBuilder {
    #[cfg(windows)]
    let executable = env::var_os("COMSPEC")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("SystemRoot").unwrap_or("C:\\Windows".into()))
                .join("System32/cmd.exe")
                .into_os_string()
        });
    #[cfg(unix)]
    let executable = env::var_os("SHELL")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/bin/bash".into());
    let mut command = CommandBuilder::new(executable);
    command.cwd(root);
    command.env("TERM", "xterm");
    command
}

fn run(
    launch: &Launch,
    size: &mut PtySize,
    commands: &mpsc::Receiver<Command>,
    screen: &Arc<Mutex<Screen>>,
    updates: &async_channel::Sender<()>,
) -> Result<Outcome> {
    let script = launch.script();
    #[cfg(windows)]
    let mut job = None;
    let command = match launch {
        Launch::Shell(root) => shell(root),
        Launch::Npm(script) => {
            anyhow::ensure!(
                script.directory.join("package.json").is_file(),
                "package.json отсутствует в {}",
                script.directory.display()
            );
            #[cfg(windows)]
            let mut command = {
                let (prepared, command) = windows::npm_command(script)?;
                job = Some(prepared);
                command
            };
            #[cfg(unix)]
            let mut command = {
                let mut command = CommandBuilder::new("npm");
                command.args(script.npm_args());
                command
            };
            command.cwd(&script.directory);
            command.env("TERM", "xterm");
            for (name, value) in script.environment.resolve()? {
                command.env(name, value);
            }
            command
        }
    };
    let pair = native_pty_system().openpty(*size)?;
    let mut reader = pair.master.try_clone_reader()?;
    let writer = Arc::new(Mutex::new(pair.master.take_writer()?));
    let reply_writer = Arc::downgrade(&writer);
    #[cfg(unix)]
    let fd = pair.master.as_raw_fd().context("дескриптор PTY")?;
    #[cfg(unix)]
    let (closing, reader_closing) = {
        let closing = Arc::new(AtomicBool::new(false));
        (closing.clone(), closing)
    };
    let reader_screen = screen.clone();
    let reader_updates = updates.clone();
    let output = thread::Builder::new()
        .name("terminal-output".into())
        .spawn(move || {
            let mut bytes = [0; 8192];
            #[cfg(unix)]
            let mut final_reads = 8;
            loop {
                #[cfg(unix)]
                {
                    let closing = reader_closing.load(Ordering::Relaxed);
                    if closing {
                        if final_reads == 0 {
                            break;
                        }
                        final_reads -= 1;
                    }
                    let mut descriptor = libc::pollfd {
                        fd,
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // The session keeps the master descriptor open until this thread joins.
                    let ready =
                        unsafe { libc::poll(&mut descriptor, 1, if closing { 0 } else { 100 }) };
                    if ready == 0 && closing {
                        break;
                    }
                    if ready == 0 {
                        continue;
                    }
                    if ready < 0 {
                        let error = io::Error::last_os_error();
                        if error.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        return Err(error);
                    }
                }
                match reader.read(&mut bytes) {
                    Ok(0) => break,
                    Ok(count) => {
                        let reply = {
                            let mut state = reader_screen.lock().unwrap();
                            state.parser.process(&bytes[..count]);
                            std::mem::take(&mut state.parser.callbacks_mut().0)
                        };
                        if !reply.is_empty()
                            && let Some(writer) = reply_writer.upgrade()
                        {
                            writer.lock().unwrap().write_all(&reply)?;
                        }
                        let _ = reader_updates.try_send(());
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        })?;

    let child = pair.slave.spawn_command(command).with_context(|| {
        if script.is_some() {
            "запуск npm. Проверьте, что npm доступен в PATH"
        } else {
            "запуск оболочки"
        }
    });
    drop(pair.slave);

    let result = child.and_then(|mut child| {
        let result = (|| {
            #[cfg(windows)]
            if let Some(job) = &job {
                job.start(child.as_raw_handle().context("дескриптор процесса npm")?)?;
            }
            screen.lock().unwrap().status = Status::Running;
            let _ = updates.try_send(());
            loop {
                if let Some(status) = child.try_wait()? {
                    return Ok(Outcome::Exited(status));
                }
                match commands.recv_timeout(Duration::from_millis(100)) {
                    Ok(Command::Input(bytes)) => writer.lock().unwrap().write_all(&bytes)?,
                    Ok(Command::Resize(new_size)) => {
                        *size = new_size;
                        screen
                            .lock()
                            .unwrap()
                            .parser
                            .screen_mut()
                            .set_size(size.rows, size.cols);
                        pair.master.resize(*size)?;
                        let _ = updates.try_send(());
                    }
                    Ok(Command::Restart) => return Ok(Outcome::Restart),
                    Ok(Command::Stop) => return Ok(Outcome::Stopped),
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(Outcome::Closed),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
        })();
        let exited = matches!(result, Ok(Outcome::Exited(_)));
        if script.is_some() {
            if !exited {
                screen.lock().unwrap().status = Status::Stopping;
                let _ = updates.try_send(());
            }
            #[cfg(unix)]
            if let Some(pid) = child.process_id() {
                // portable-pty starts the command as the leader of its own process group.
                unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
            }
            #[cfg(windows)]
            drop(job.take());
        }
        if !exited {
            #[cfg(unix)]
            if script.is_none()
                && let Some(group) = pair.master.process_group_leader()
            {
                // The foreground job has its own process group when the shell uses job control.
                unsafe { libc::kill(-group, libc::SIGHUP) };
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        result
    });

    #[cfg(unix)]
    {
        closing.store(true, Ordering::Relaxed);
        let _ = output.join();
    }
    drop(writer);
    drop(pair.master);
    #[cfg(windows)]
    // ConPTY emits final output while its handle is being closed.
    let _ = output.join();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, net::TcpStream, time::Instant};

    fn wait_for<T>(
        session: &Session,
        operation: &str,
        mut condition: impl FnMut() -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(result) = condition() {
                return result;
            }
            if Instant::now() >= deadline {
                let output = session.screen.lock().unwrap().parser.screen().contents();
                panic!("{operation} timed out:\n{output}");
            }
            thread::sleep(Duration::from_millis(40));
        }
    }

    #[test]
    #[ignore = "requires Node.js and npm on PATH"]
    fn npm_dev_runs_in_project_and_ctrl_c_stops_it() {
        let project = tempfile::Builder::new()
            .prefix("artstorm terminal ")
            .tempdir()
            .unwrap();
        fs::write(
            project.path().join("package.json"),
            r#"{"scripts":{"dev":"node dev.cjs"}}"#,
        )
        .unwrap();
        fs::write(
            project.path().join("dev.cjs"),
            r#"const server = require('node:net').createServer(socket => socket.end());
server.listen(0, '127.0.0.1', () => {
    require('node:fs').writeFileSync('port', String(server.address().port));
    console.log('ARTSTORM_DEV_READY');
});"#,
        )
        .unwrap();

        let (sender, _updates) = async_channel::bounded(1);
        let session = Session::spawn(Launch::Shell(project.path().to_path_buf()), sender).unwrap();
        session.write(b"npm run dev\r".to_vec());
        let address = wait_for(&session, "npm startup", || {
            let screen = session.screen.lock().unwrap();
            if let Status::Done(message, _) = &screen.status {
                panic!("{message}");
            }
            let output = screen.parser.screen().contents();
            if output.contains("ARTSTORM_DEV_READY") {
                let port = fs::read_to_string(project.path().join("port"))
                    .ok()?
                    .parse::<u16>()
                    .ok()?;
                return Some(("127.0.0.1", port));
            }
            None
        });
        assert!(TcpStream::connect(address).is_ok());
        session.write(vec![3]);
        wait_for(&session, "Ctrl+C", || {
            TcpStream::connect(address).is_err().then_some(())
        });
    }

    #[test]
    #[ignore = "requires Node.js and npm on PATH"]
    fn managed_npm_uses_the_nested_package_and_reports_the_exit_code() {
        let project = tempfile::tempdir().unwrap();
        let package = project
            .path()
            .join("packages")
            .join("приложение с пробелами");
        fs::create_dir_all(&package).unwrap();
        fs::write(
            project.path().join("package.json"),
            r#"{"scripts":{"build":"echo WRONG_PACKAGE"}}"#,
        )
        .unwrap();
        fs::write(
            package.join("package.json"),
            r#"{"scripts":{"build & check %done%":"node check.cjs"}}"#,
        )
        .unwrap();
        fs::write(
            package.join("check.cjs"),
            "require('node:fs').writeFileSync('ran-here', JSON.stringify(process.argv.slice(2))); console.log('BUILD_EXIT'); process.exitCode = 7;",
        )
        .unwrap();
        let (sender, _updates) = async_channel::bounded(1);
        let session = Session::spawn(
            Launch::Npm(Script {
                environment: Default::default(),
                name: "build & check %done%".into(),
                directory: package.clone(),
                package: "nested app".into(),
                args: vec!["--mode".into(), "с пробелом".into()],
            }),
            sender,
        )
        .unwrap();
        wait_for(&session, "npm exit", || {
            let state = session.screen.lock().unwrap();
            if let Status::Done(message, _) = &state.status {
                assert!(
                    message.ends_with("код 7"),
                    "{message}\n{}",
                    state.parser.screen().contents()
                );
                assert!(state.parser.screen().contents().contains("BUILD_EXIT"));
                return Some(());
            }
            None
        });
        assert_eq!(
            fs::read_to_string(package.join("ran-here")).unwrap(),
            r#"["--mode","с пробелом"]"#
        );
    }

    #[test]
    #[ignore = "requires Node.js and npm on PATH"]
    fn managed_npm_parallel_sessions_keep_output_and_lifetimes_separate() {
        let project = tempfile::tempdir().unwrap();
        fs::write(
            project.path().join("package.json"),
            r#"{"scripts":{"dev":"node server.cjs"}}"#,
        )
        .unwrap();
        fs::write(
            project.path().join("server.cjs"),
            r#"
const name = process.argv[2];
const server = require('node:net').createServer(socket => socket.end());
server.listen(0, '127.0.0.1', () => {
    require('node:fs').writeFileSync(name, String(server.address().port));
    console.log("READY_" + name);
});"#,
        )
        .unwrap();
        let launch = |name: &str| {
            let (sender, _) = async_channel::bounded(1);
            Session::spawn(
                Launch::Npm(Script {
                    environment: Default::default(),
                    name: "dev".into(),
                    directory: project.path().to_path_buf(),
                    package: ".".into(),
                    args: vec![name.into()],
                }),
                sender,
            )
            .unwrap()
        };
        let ready = |session: &Session, name: &str, other: &str| {
            wait_for(session, "isolated output", || {
                let state = session.screen.lock().unwrap();
                if let Status::Done(message, _) = &state.status {
                    panic!("{message}");
                }
                let output = state.parser.screen().contents();
                assert!(!output.contains(&format!("READY_{other}")));
                if !output.contains(&format!("READY_{name}")) {
                    return None;
                }
                let port = fs::read_to_string(project.path().join(name))
                    .ok()?
                    .parse::<u16>()
                    .ok()?;
                Some(("127.0.0.1", port))
            })
        };
        let web = launch("web");
        let api = launch("api");
        let web_addr = ready(&web, "web", "api");
        let api_addr = ready(&api, "api", "web");
        assert_ne!(web_addr, api_addr);
        web.stop_script();
        wait_for(&web, "web stopped", || {
            matches!(web.screen.lock().unwrap().status, Status::Done(_, false)).then_some(())
        });
        assert!(TcpStream::connect(web_addr).is_err());
        assert!(TcpStream::connect(api_addr).is_ok());
        web.restart_script();
        wait_for(&web, "web restarting", || {
            matches!(web.screen.lock().unwrap().status, Status::Running).then_some(())
        });
        assert!(TcpStream::connect(ready(&web, "web", "api")).is_ok());
        assert_eq!(api_addr, ready(&api, "api", "web"));
        assert!(TcpStream::connect(api_addr).is_ok());
    }

    #[test]
    #[ignore = "requires Node.js and npm on PATH"]
    fn managed_npm_stops_children_and_restarts_on_the_same_port() {
        let project = tempfile::tempdir().unwrap();
        fs::write(
            project.path().join("package.json"),
            r#"{"scripts":{"dev":"node dev.cjs"}}"#,
        )
        .unwrap();
        fs::write(
            project.path().join("dev.cjs"),
            r#"const fs = require('node:fs');
const file = 'server.json';
const last = fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, 'utf8')) : {port: 0, run: 0};
const server = require('node:net').createServer(socket => socket.end());
server.listen(last.port, '127.0.0.1', () => {
    const port = server.address().port;
    const run = last.run + 1;
    fs.writeFileSync(file, JSON.stringify({port, run}));
    console.log('READY_' + run);
});"#,
        )
        .unwrap();
        let (sender, _updates) = async_channel::bounded(1);
        let session = Session::spawn(
            Launch::Npm(Script {
                environment: Default::default(),
                name: "dev".into(),
                directory: project.path().to_owned(),
                package: ".".into(),
                args: Vec::new(),
            }),
            sender,
        )
        .unwrap();
        let ready = |run| {
            wait_for(&session, "dev server startup", || {
                let state = session.screen.lock().unwrap();
                if let Status::Done(message, _) = &state.status
                    && message != "Скрипт остановлен"
                {
                    panic!("{message}\n{}", state.parser.screen().contents());
                }
                if !state
                    .parser
                    .screen()
                    .contents()
                    .contains(&format!("READY_{run}"))
                {
                    return None;
                }
                let info: serde_json::Value =
                    serde_json::from_slice(&fs::read(project.path().join("server.json")).ok()?)
                        .ok()?;
                Some(("127.0.0.1", info["port"].as_u64()? as u16))
            })
        };
        let address = ready(1);
        assert!(TcpStream::connect(address).is_ok());
        session.restart_script();
        assert_eq!(ready(2), address);
        session.stop_script();
        wait_for(&session, "npm stop", || {
            matches!(&session.screen.lock().unwrap().status, Status::Done(message, _)
                if message == "Скрипт остановлен")
            .then_some(())
        });
        assert!(TcpStream::connect(address).is_err());
        session.restart_script();
        assert_eq!(ready(3), address);
        drop(session);
        let deadline = Instant::now() + Duration::from_secs(5);
        while TcpStream::connect(address).is_ok() {
            assert!(
                Instant::now() < deadline,
                "server survived closing the terminal"
            );
            thread::sleep(Duration::from_millis(40));
        }
    }
}
