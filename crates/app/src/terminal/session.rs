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
    Done(String),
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
}

impl Session {
    pub fn spawn(root: PathBuf, updates: async_channel::Sender<()>) -> io::Result<Self> {
        let screen = Arc::new(Mutex::new(Screen {
            parser: vt100::Parser::new_with_callbacks(
                INITIAL_SIZE.rows,
                INITIAL_SIZE.cols,
                2000,
                Responses::default(),
            ),
            status: Status::Starting,
        }));
        let (commands, receiver) = mpsc::channel();
        let worker_screen = screen.clone();
        thread::Builder::new()
            .name("terminal-session".into())
            .spawn(move || {
                let result = run(&root, &receiver, &worker_screen, &updates);
                worker_screen.lock().unwrap().status = Status::Done(match result {
                    Ok(Some(status)) => format!("Оболочка завершилась ({status})"),
                    Ok(None) => "Терминал закрыт".into(),
                    Err(error) => format!("Ошибка терминала: {error:#}"),
                });
                let _ = updates.try_send(());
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
    root: &Path,
    commands: &mpsc::Receiver<Command>,
    screen: &Arc<Mutex<Screen>>,
    updates: &async_channel::Sender<()>,
) -> Result<Option<portable_pty::ExitStatus>> {
    let pair = native_pty_system().openpty(INITIAL_SIZE)?;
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

    let child = pair
        .slave
        .spawn_command(shell(root))
        .context("запуск оболочки");
    drop(pair.slave);

    let result = child.and_then(|mut child| {
        screen.lock().unwrap().status = Status::Running;
        let _ = updates.try_send(());
        let result = (|| {
            loop {
                if let Some(status) = child.try_wait()? {
                    return Ok(Some(status));
                }
                match commands.recv_timeout(Duration::from_millis(100)) {
                    Ok(Command::Input(bytes)) => writer.lock().unwrap().write_all(&bytes)?,
                    Ok(Command::Resize(size)) => {
                        screen
                            .lock()
                            .unwrap()
                            .parser
                            .screen_mut()
                            .set_size(size.rows, size.cols);
                        pair.master.resize(size)?;
                        let _ = updates.try_send(());
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
        })();
        if !matches!(result, Ok(Some(_))) {
            #[cfg(unix)]
            if let Some(group) = pair.master.process_group_leader() {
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
        let session = Session::spawn(project.path().to_path_buf(), sender).unwrap();
        session.write(b"npm run dev\r".to_vec());
        let address = wait_for(&session, "npm startup", || {
            let screen = session.screen.lock().unwrap();
            if let Status::Done(message) = &screen.status {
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
}
