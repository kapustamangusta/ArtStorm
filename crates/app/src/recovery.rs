use std::{
    borrow::Cow,
    collections::HashSet,
    env,
    fs::{self, File, TryLockError},
    io::{self, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use editor_core::Snapshot;
use editor_language::Language;
use editor_workspace::OpenFile;
use gpui::{Context, Window};
use serde::{Deserialize, Serialize};

use crate::ArtStorm;

const CHECKPOINT_INTERVAL: Duration = Duration::from_millis(300);
const SESSION_PREFIX: &str = "session-v1-";
const LOCK: &str = "lock";
const STAGING_PREFIX: &str = ".staging-";

#[derive(Default)]
pub(crate) struct Recovery {
    session: Option<Arc<Session>>,
    next_entry: u64,
    pending: HashSet<u64>,
    flushing: bool,
    pub error: Option<String>,
}

struct Session {
    dir: PathBuf,
    lock: Option<File>,
}

impl Session {
    fn create(root: &Path) -> Result<Arc<Self>> {
        let dir = tempfile::Builder::new()
            .prefix(SESSION_PREFIX)
            .tempdir_in(root)?;
        let lock = File::create_new(dir.path().join(LOCK))?;
        lock.try_lock()?;
        Ok(Arc::new(Self {
            dir: dir.keep(),
            lock: Some(lock),
        }))
    }

    fn claim(dir: PathBuf) -> Result<Option<Arc<Self>>> {
        let lock = match fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join(LOCK))
        {
            Ok(lock) => lock,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        match lock.try_lock() {
            Ok(()) => Ok(Some(Arc::new(Self {
                dir,
                lock: Some(lock),
            }))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    fn entry(self: &Arc<Self>, path: PathBuf) -> Arc<Entry> {
        Arc::new(Entry {
            session: self.clone(),
            path,
            removed: Mutex::new(false),
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Keep the lock held until the directory stops being discoverable.
        if let Ok(files) = fs::read_dir(&self.dir)
            && files
                .into_iter()
                .all(|file| file.is_ok_and(|file| file.file_name() == LOCK))
            && fs::remove_file(self.dir.join(LOCK)).is_ok()
        {
            drop(self.lock.take());
            let _ = fs::remove_dir(&self.dir);
        }
    }
}

pub(crate) struct Entry {
    session: Arc<Session>,
    path: PathBuf,
    removed: Mutex<bool>,
}

impl Entry {
    fn write(&self, path: &Path, base: &[u8], snapshot: Snapshot) -> Result<()> {
        let mut staged = tempfile::Builder::new()
            .prefix(STAGING_PREFIX)
            .tempfile_in(&self.session.dir)?;
        let mut writer = BufWriter::new(staged.as_file_mut());
        serde_json::to_writer(
            &mut writer,
            &Draft {
                path: encode_path(path),
                base: Cow::Borrowed(std::str::from_utf8(base)?),
                text: Cow::Owned(snapshot.text()),
            },
        )?;
        writer.flush()?;
        drop(writer);
        staged.as_file().sync_all()?;

        // Serialize only the replacement with removal. Disk writes stay off the UI thread.
        if !*self.removed.lock().unwrap() {
            staged.persist(&self.path)?;
        }
        Ok(())
    }

    fn remove(&self) -> Result<()> {
        let mut removed = self.removed.lock().unwrap();
        match fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(|| self.path.display().to_string()),
        }
        *removed = true;
        Ok(())
    }

    fn load(&self) -> Result<Option<OpenFile>> {
        let draft: Draft<'_> = serde_json::from_reader(BufReader::new(File::open(&self.path)?))?;
        let path = decode_path(draft.path);
        ensure!(path.is_absolute(), "Ожидался абсолютный путь к файлу");
        OpenFile::recover(path, draft.base.as_bytes().into(), &draft.text)
    }
}

#[cfg(windows)]
type NativePath = Vec<u16>;
#[cfg(unix)]
type NativePath = Vec<u8>;

#[cfg(windows)]
fn encode_path(path: &Path) -> NativePath {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().collect()
}

#[cfg(unix)]
fn encode_path(path: &Path) -> NativePath {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(windows)]
fn decode_path(path: NativePath) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    std::ffi::OsString::from_wide(&path).into()
}

#[cfg(unix)]
fn decode_path(path: NativePath) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    std::ffi::OsString::from_vec(path).into()
}

#[derive(Serialize, Deserialize)]
struct Draft<'a> {
    path: NativePath,
    base: Cow<'a, str>,
    text: Cow<'a, str>,
}

fn state_dir() -> Result<PathBuf> {
    let absolute = |name| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let dir = if cfg!(windows) {
        absolute("LOCALAPPDATA").map(|dir| dir.join("ArtStorm"))
    } else {
        absolute("XDG_STATE_HOME")
            .or_else(|| absolute("HOME").map(|home| home.join(".local/state")))
            .map(|dir| dir.join("artstorm"))
    };
    Ok(dir
        .context("Не удалось определить папку состояния ArtStorm")?
        .join("recovery"))
}

struct Startup {
    session: Arc<Session>,
    drafts: Vec<Recovered>,
    errors: Vec<String>,
}

struct Recovered {
    file: OpenFile,
    entry: Arc<Entry>,
    language: Option<Language>,
    root: Option<PathBuf>,
    modified: Option<std::time::SystemTime>,
}

struct Checkpoint {
    entry: Arc<Entry>,
    path: PathBuf,
    base: Arc<[u8]>,
    snapshot: Snapshot,
}

impl Startup {
    fn load(root: &Path) -> Result<Self> {
        let mut dir = fs::DirBuilder::new();
        dir.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
        dir.create(root)?;
        let registration = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join(LOCK))?;
        registration.lock()?;
        let mut startup = Self {
            session: Session::create(root)?,
            drafts: Vec::new(),
            errors: Vec::new(),
        };
        let mut claimed = Vec::new();
        for dir in fs::read_dir(root)? {
            let result = dir.map_err(anyhow::Error::from).and_then(|dir| {
                if dir.path() != startup.session.dir
                    && dir.file_type()?.is_dir()
                    && dir
                        .file_name()
                        .to_string_lossy()
                        .starts_with(SESSION_PREFIX)
                    && let Some(session) = Session::claim(dir.path())?
                {
                    claimed.push(session);
                }
                Ok(())
            });
            if let Err(error) = result {
                startup.errors.push(format!("{error:#}"));
            }
        }
        drop(registration);
        for session in claimed {
            if let Err(error) = startup.read_session(&session) {
                startup.errors.push(format!("{error:#}"));
            }
        }
        startup
            .drafts
            .sort_by_key(|draft| std::cmp::Reverse(draft.modified));
        Ok(startup)
    }

    fn read_session(&mut self, session: &Arc<Session>) -> Result<()> {
        for file in fs::read_dir(&session.dir)? {
            let result = file.map_err(anyhow::Error::from).and_then(|file| {
                if !file.file_type()?.is_file() {
                    return Ok(());
                }
                let name = file.file_name();
                let name = name.to_string_lossy();
                if name.starts_with(STAGING_PREFIX) {
                    return Ok(fs::remove_file(file.path())?);
                }
                if name
                    .strip_suffix(".json")
                    .is_some_and(|id| id.parse::<u64>().is_ok())
                {
                    let entry = session.entry(file.path());
                    match entry
                        .load()
                        .with_context(|| entry.path.display().to_string())?
                    {
                        Some(file) => {
                            let language = Language::from_path(&file.path);
                            let root =
                                language.and_then(|language| language.project_root(&file.path));
                            let modified = fs::metadata(&entry.path)
                                .and_then(|meta| meta.modified())
                                .ok();
                            self.drafts.push(Recovered {
                                file,
                                entry,
                                language,
                                root,
                                modified,
                            });
                        }
                        None => entry.remove()?,
                    }
                }
                Ok(())
            });
            if let Err(error) = result {
                self.errors.push(format!("{error:#}"));
            }
        }
        Ok(())
    }
}

impl ArtStorm {
    pub(crate) fn start_recovery(
        &mut self,
        initial: Option<PathBuf>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let task = cx
            .background_executor()
            .spawn(async { Startup::load(&state_dir()?) });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, window, cx| {
                match result {
                    Ok(startup) => view.restore_drafts(startup, window, cx),
                    Err(error) => view.recovery.error = Some(format!("{error:#}")),
                }
                if let Some(path) = initial {
                    view.open_initial(path, window, cx);
                }
                #[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
                view.check_for_update(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn restore_drafts(&mut self, startup: Startup, window: &Window, cx: &mut Context<Self>) {
        self.recovery.session = Some(startup.session);
        let mut errors = startup.errors;
        let mut restored = 0;
        let pane = self.active_pane;
        for Recovered {
            file,
            entry,
            language,
            root,
            ..
        } in startup.drafts
        {
            if self.buffers.iter().any(|tab| tab.file.path == file.path) {
                errors.push(format!(
                    "Для {} осталась ещё одна копия. Она будет доступна при следующем запуске.",
                    file.path.display()
                ));
                continue;
            }
            let id = self.add_buffer(file, language, root, pane);
            self.buffer_mut(id).unwrap().recovery = Some(entry);
            self.show_tab(pane, id, window, cx);
            self.open_language_document(id, window, cx);
            self.schedule_analysis(id, window, cx);
            restored += 1;
        }
        if restored > 0 {
            self.report(format!("Восстановлено вкладок: {restored}"), cx);
        }
        if !errors.is_empty() {
            self.recovery.error = Some(errors.join("\n\n"));
        }
        self.flush_recovery(window, cx);
    }

    pub(crate) fn checkpoint(&mut self, id: u64, window: &Window, cx: &mut Context<Self>) {
        let Some(tab) = self.buffer(id) else { return };
        if tab.file.recovery_snapshot().is_some() {
            self.recovery.pending.insert(id);
            self.flush_recovery(window, cx);
        } else {
            self.remove_checkpoint(id, cx);
        }
    }

    pub(crate) fn remove_checkpoint(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        self.recovery.pending.remove(&id);
        if let Some(tab) = self.buffer_mut(id)
            && let Some(entry) = &tab.recovery
        {
            if let Err(error) = entry.remove() {
                self.recovery.error = Some(format!("{error:#}"));
                self.report("Не удалось удалить копию для восстановления", cx);
                return false;
            }
            tab.recovery = None;
        }
        true
    }

    fn flush_recovery(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.recovery.flushing || self.recovery.pending.is_empty() {
            return;
        }
        let Some(session) = self.recovery.session.clone() else {
            return;
        };
        self.recovery.flushing = true;
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |view, cx| {
            executor.timer(CHECKPOINT_INTERVAL).await;
            let Ok(jobs) = view.update_in(cx, |view, _, _| view.recovery_jobs(&session)) else {
                return;
            };
            let errors = executor
                .spawn(async move {
                    jobs.into_iter()
                        .filter_map(
                            |Checkpoint {
                                 entry,
                                 path,
                                 base,
                                 snapshot,
                             }| {
                                entry
                                    .write(&path, &base, snapshot)
                                    .err()
                                    .map(|error| format!("{} · {error:#}", path.display()))
                            },
                        )
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.recovery.flushing = false;
                if !errors.is_empty() {
                    view.recovery.error = Some(errors.join("\n\n"));
                    cx.notify();
                }
                view.flush_recovery(window, cx);
            });
        })
        .detach();
    }

    fn recovery_jobs(&mut self, session: &Arc<Session>) -> Vec<Checkpoint> {
        let pending = std::mem::take(&mut self.recovery.pending);
        let mut jobs = Vec::new();
        for tab in self
            .buffers
            .iter_mut()
            .filter(|tab| pending.contains(&tab.id))
        {
            if let Some((base, snapshot)) = tab.file.recovery_snapshot() {
                let entry = tab.recovery.get_or_insert_with(|| {
                    self.recovery.next_entry += 1;
                    session.entry(
                        session
                            .dir
                            .join(format!("{}.json", self.recovery.next_entry)),
                    )
                });
                jobs.push(Checkpoint {
                    entry: entry.clone(),
                    path: tab.file.path.clone(),
                    base,
                    snapshot,
                });
            }
        }
        jobs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use editor_workspace::SaveOutcome;

    fn write_draft(session: &Arc<Session>, id: u64, file: &OpenFile) -> Result<Arc<Entry>> {
        let entry = session.entry(session.dir.join(format!("{id}.json")));
        let (base, snapshot) = file.recovery_snapshot().unwrap();
        entry.write(&file.path, &base, snapshot)?;
        Ok(entry)
    }

    #[test]
    fn restores_latest_committed_text_from_abandoned_sessions() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("recovery");
        let path = temp.path().join("пример.txt");
        fs::write(&path, "\u{feff}исходный\r\n")?;
        let mut file = OpenFile::load(&path)?;
        let running = Startup::load(&root)?;
        file.document.replace(0..0, "первая\n");
        let entry = write_draft(&running.session, 1, &file)?;
        file.document.replace(0..0, "🦀\n");
        file.document
            .update_composition(0..0, "предпросмотр IME", None);
        let (base, snapshot) = file.recovery_snapshot().unwrap();
        entry.write(&file.path, &base, snapshot)?;

        assert!(Startup::load(&root)?.drafts.is_empty());
        drop(entry);
        drop(running);

        let mut restarted = Startup::load(&root)?;
        assert!(restarted.errors.is_empty());
        assert_eq!(restarted.drafts.len(), 1);
        let Recovered {
            mut file, entry, ..
        } = restarted.drafts.pop().unwrap();
        assert!(file.dirty());
        assert_eq!(file.document.snapshot().text(), "🦀\nпервая\nисходный\n");
        assert_eq!(fs::read_to_string(&path)?, "\u{feff}исходный\r\n");
        assert!(matches!(file.save_job().run()?, SaveOutcome::Saved(_)));
        assert_eq!(
            fs::read_to_string(&path)?,
            "\u{feff}🦀\r\nпервая\r\nисходный\r\n"
        );

        // Simulate interruption between writing the source file and deleting the draft.
        let draft_path = entry.path.clone();
        drop(entry);
        drop(restarted);
        assert!(Startup::load(&root)?.drafts.is_empty());
        assert!(!draft_path.exists());
        assert!(!draft_path.parent().unwrap().exists());
        Ok(())
    }

    #[test]
    fn corrupt_drafts_do_not_prevent_recovery_and_disk_conflicts_are_preserved() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("recovery");
        let changed = temp.path().join("changed.txt");
        let deleted = temp.path().join("deleted.txt");
        let running = Startup::load(&root)?;
        fs::write(running.session.dir.join("0.json"), "{truncated")?;
        for (index, path) in [&changed, &deleted].into_iter().enumerate() {
            fs::write(path, "old")?;
            let mut file = OpenFile::load(path)?;
            file.document.replace(0..3, "draft");
            write_draft(&running.session, index as u64 + 1, &file)?;
        }
        fs::write(&changed, "external")?;
        fs::remove_file(&deleted)?;
        drop(running);

        let restarted = Startup::load(&root)?;
        assert_eq!(restarted.errors.len(), 1);
        assert_eq!(restarted.drafts.len(), 2);
        for Recovered { mut file, .. } in restarted.drafts {
            assert_eq!(file.document.snapshot().text(), "draft");
            let SaveOutcome::Conflict(bytes) = file.save_job().run()? else {
                panic!("recovered file must retain its original save baseline");
            };
            if file.path == editor_workspace::dunce_path(&changed)? {
                assert_eq!(bytes.as_deref(), Some(b"external".as_slice()));
            } else {
                assert!(bytes.is_none());
            }
        }
        assert_eq!(fs::read_to_string(&changed)?, "external");
        assert!(!deleted.exists());
        Ok(())
    }

    #[test]
    fn discarded_checkpoint_cannot_be_recreated_by_a_queued_write() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("recovery");
        let path = temp.path().join("discard.txt");
        fs::write(&path, "original")?;
        let mut file = OpenFile::load(&path)?;
        file.document.replace(0..0, "dirty ");
        let running = Startup::load(&root)?;
        let entry = write_draft(&running.session, 1, &file)?;
        let (base, queued) = file.recovery_snapshot().unwrap();
        entry.remove()?;
        entry.write(&file.path, &base, queued)?;
        assert!(!entry.path.exists());
        drop(entry);
        drop(running);
        assert!(Startup::load(&root)?.drafts.is_empty());
        Ok(())
    }
}
