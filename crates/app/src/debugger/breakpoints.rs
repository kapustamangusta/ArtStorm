use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path},
};

use anyhow::{Context as _, Result, ensure};
use gpui::{Context, Task};

use super::{Breakpoint, Debugger, supports_breakpoint};
use crate::{ArtStorm, settings::state_dir};

const FILE: &str = "breakpoints.json";
const MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct Breakpoints {
    points: BTreeSet<Breakpoint>,
    pending: Option<Task<()>>,
    pub error: Option<String>,
}

impl Breakpoints {
    pub fn load() -> Self {
        let mut store = Self::default();
        match state_dir().and_then(|dir| read(&dir)) {
            Ok(points) => store.points = points,
            Err(error) => {
                store.error = Some(format!("Не удалось загрузить точки останова. {error:#}"))
            }
        }
        store
    }

    pub fn marker(&self, path: &Path, line: usize, debugger: &Debugger) -> Option<bool> {
        let point = Breakpoint {
            path: path.into(),
            line,
        };
        self.points.contains(&point).then(|| {
            debugger
                .session
                .as_ref()
                .and_then(|session| session.root.as_deref())
                .is_none_or(|root| !path.starts_with(root))
                || debugger.verified.contains(&point)
        })
    }

    pub(super) fn for_root(&self, root: &Path) -> Vec<Breakpoint> {
        self.points
            .iter()
            .filter(|point| point.path.starts_with(root))
            .cloned()
            .collect()
    }

    pub(super) fn toggle(&mut self, point: Breakpoint, cx: &mut Context<ArtStorm>) {
        let enabled = !self.points.remove(&point);
        if enabled {
            self.points.insert(point.clone());
        }

        // Keep writes ordered even if the user toggles one line several times
        // or changes projects while the first write is still in flight.
        let previous = self.pending.take();
        let (send, receive) = async_channel::bounded(1);
        self.pending = Some(cx.background_executor().spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            let result = state_dir().and_then(|dir| update(&dir, point, enabled));
            let _ = send.try_send(result);
        }));
        cx.spawn(async move |view, cx| {
            if let Ok(Err(error)) = receive.recv().await {
                let _ = view.update(cx, |view, cx| {
                    let message = format!("Не удалось сохранить точку останова. {error:#}");
                    view.breakpoints.error = Some(message.clone());
                    view.report(message, cx);
                });
            }
        })
        .detach();
    }

    pub fn flush(&mut self, cx: &Context<ArtStorm>) {
        if let Some(task) = self.pending.take() {
            cx.foreground_executor().block_on(task);
        }
    }
}

fn read(dir: &Path) -> Result<BTreeSet<Breakpoint>> {
    let path = dir.join(FILE);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error).with_context(|| path.display().to_string()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_BYTES,
        "Файл {} превышает 4 МиБ",
        path.display()
    );
    let points: BTreeSet<Breakpoint> =
        serde_json::from_slice(&bytes).with_context(|| path.display().to_string())?;
    for point in &points {
        ensure!(
            point.path.is_absolute()
                && !point.path.components().any(|c| c == Component::ParentDir)
                && supports_breakpoint(&point.path)
                && (1..=i32::MAX as usize).contains(&point.line),
            "Недопустимая точка останова в {}",
            path.display()
        );
    }
    Ok(points)
}

fn update(dir: &Path, point: Breakpoint, enabled: bool) -> Result<()> {
    fs::create_dir_all(dir)?;
    // Merge just this change with other ArtStorm instances. Lock a stable
    // sibling because each successful save replaces the data file.
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("breakpoints.lock"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => return Err(error.into()),
        }
    }
    let mut points = read(dir)?;
    if enabled {
        points.insert(point);
    } else {
        points.remove(&point);
    }
    let bytes = serde_json::to_vec_pretty(&points)?;
    ensure!(
        bytes.len() <= MAX_BYTES,
        "Файл точек останова превышает 4 МиБ"
    );
    let mut staged = tempfile::NamedTempFile::new_in(dir)?;
    staged.write_all(&bytes)?;
    staged.as_file().sync_all()?;
    staged.persist(dir.join(FILE))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_only_the_launched_project_and_remembers_removal() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("state");
        let project = temp.path().join("проект с пробелами");
        let other = temp.path().join("проект с пробелами-2");
        let first = Breakpoint {
            path: project.join("src/index.ts"),
            line: 4,
        };
        let second = Breakpoint {
            path: other.join("src/index.ts"),
            line: 4,
        };
        assert!(read(&dir)?.is_empty());
        update(&dir, first.clone(), true)?;
        update(&dir, second.clone(), true)?;
        update(&dir, first.clone(), true)?;
        let restored = Breakpoints {
            points: read(&dir)?,
            ..Default::default()
        };
        assert_eq!(restored.for_root(&project), [first.clone()]);
        assert_eq!(restored.for_root(&other), [second.clone()]);
        assert_eq!(
            restored.marker(&first.path, 4, &Debugger::default()),
            Some(true)
        );
        update(&dir, first, false)?;
        assert_eq!(read(&dir)?, BTreeSet::from([second.clone()]));
        update(&dir, second, false)?;
        assert!(read(&dir)?.is_empty());
        Ok(())
    }

    #[test]
    fn concurrent_instances_merge_changes_instead_of_replacing_the_whole_set() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        std::thread::scope(|scope| {
            for line in 1..=4 {
                scope.spawn(move || {
                    update(
                        dir,
                        Breakpoint {
                            path: dir.join("server.mjs"),
                            line,
                        },
                        true,
                    )
                    .unwrap();
                });
            }
        });
        assert_eq!(read(dir)?.len(), 4);
        Ok(())
    }

    #[test]
    fn invalid_state_is_reported_and_left_intact() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let point = Breakpoint {
            path: dir.join("app.js"),
            line: 1,
        };
        for bytes in [
            b"{".to_vec(),
            br#"[{"path":"relative.js","line":2}]"#.to_vec(),
            serde_json::to_vec(&[Breakpoint {
                line: 0,
                ..point.clone()
            }])?,
            serde_json::to_vec(&[Breakpoint {
                path: dir.join("../app.js"),
                line: 2,
            }])?,
        ] {
            fs::write(dir.join(FILE), &bytes)?;
            assert!(read(dir).is_err());
            assert!(update(dir, point.clone(), true).is_err());
            assert_eq!(fs::read(dir.join(FILE))?, bytes);
        }
        Ok(())
    }
}
