use std::{
    ffi::OsString,
    fs,
    io::{self, Read, Seek},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{self, Command},
};

use anyhow::{Context as _, Result, bail, ensure};
use editor_workspace::dunce_path;
use gpui::{Context, PromptButton, PromptLevel, Window};
use sha2::{Digest, Sha256};
use tempfile::TempPath;

use super::{Update, fetch, wait_for_dialog};
use crate::ArtStorm;

const MAX_INSTALLER_SIZE: u64 = 512 * 1024 * 1024;

struct Installer {
    file: TempPath,
    install_dir: PathBuf,
}

impl Installer {
    fn download(update: &Update) -> Result<Self> {
        let size = update.asset.size;
        ensure!(
            size <= MAX_INSTALLER_SIZE,
            "размер установщика превышает лимит"
        );
        let digest = update
            .asset
            .digest
            .as_deref()
            .and_then(|value| value.strip_prefix("sha256:"))
            .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .context("GitHub не опубликовал корректную контрольную сумму SHA-256")?;
        let mut file = tempfile::Builder::new()
            .prefix("ArtStorm-update-")
            .suffix(".exe")
            .tempfile()
            .context("не удалось создать временный файл")?;
        fetch(
            &update.download_url,
            "application/octet-stream",
            "300",
            size,
            file.as_file_mut(),
        )?;
        file.rewind()?;
        verify(file.as_file_mut(), size, digest)?;

        let executable = dunce_path(&std::env::current_exe()?)?;
        let install_dir = executable
            .parent()
            .context("не удалось определить папку ArtStorm")?
            .to_path_buf();
        Ok(Self {
            file: file.into_temp_path(),
            install_dir,
        })
    }

    fn launch(self) -> Result<()> {
        let file = self.file.keep()?;
        if let Err(error) = installer_command(&file, &self.install_dir, process::id()).spawn() {
            let _ = fs::remove_file(file);
            return Err(error).context("не удалось запустить мастер установки");
        }
        Ok(())
    }
}

fn verify(input: &mut impl Read, size: u64, digest: &str) -> Result<()> {
    let mut sha = Sha256::new();
    let count = io::copy(&mut input.take(size + 1), &mut sha)?;
    if count != size {
        bail!("размер установщика не совпадает с указанным на GitHub");
    }
    if !format!("{:x}", sha.finalize()).eq_ignore_ascii_case(digest) {
        bail!("контрольная сумма SHA-256 установщика не совпадает");
    }
    Ok(())
}

fn installer_command(file: &Path, install_dir: &Path, editor_pid: u32) -> Command {
    let mut destination = OsString::from("/D=");
    destination.push(install_dir);
    let mut command = Command::new(file);
    // NSIS takes the rest of the command line verbatim after /D=.
    command
        .arg(format!("/UPDATEPID={editor_pid}"))
        .raw_arg(destination);
    command
}

impl ArtStorm {
    pub(super) fn download_update(
        &mut self,
        update: Update,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.report(format!("Скачивание ArtStorm {}…", update.version), cx);
        let download = cx
            .background_executor()
            .spawn(async move { Installer::download(&update) });
        cx.spawn_in(window, async move |view, cx| {
            let result = download.await;
            if wait_for_dialog(&view, cx).await {
                let _ = view.update_in(cx, |view, window, cx| match result {
                    Ok(installer) => view.confirm_update(installer, window, cx),
                    Err(error) => view.update_error(&error, window, cx),
                });
            }
        })
        .detach();
    }

    fn confirm_update(
        &mut self,
        installer: Installer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_input_composition(window, cx);
        self.closing = true;
        self.report("Установщик проверен", cx);
        let answer = window.prompt(
            PromptLevel::Info,
            "Закрыть ArtStorm для установки?",
            Some("ArtStorm сохранит открытые файлы и закроется перед запуском мастера."),
            &[
                PromptButton::cancel("Отмена"),
                PromptButton::new("Сохранить и закрыть"),
            ],
            cx,
        );
        cx.spawn_in(window, async move |view, cx| {
            if answer.await != Ok(1) {
                let _ = view.update_in(cx, |view, _, cx| {
                    view.closing = false;
                    view.report("Установка отложена", cx);
                });
                return;
            }

            let Ok(dirty) = view.update_in(cx, |view, window, cx| {
                view.finish_input_composition(window, cx);
                view.buffers
                    .iter()
                    .filter(|tab| tab.file.dirty())
                    .map(|tab| tab.id)
                    .collect::<Vec<_>>()
            }) else {
                return;
            };
            for id in dirty {
                let Ok(task) =
                    view.update_in(cx, |view, window, cx| view.save_tab_task(id, window, cx))
                else {
                    return;
                };
                if let Some(task) = task
                    && !task.await
                {
                    let _ = view.update(cx, |view, _| view.closing = false);
                    return;
                }
            }

            let _ = view.update_in(cx, |view, window, cx| {
                view.closing = false;
                view.finish_input_composition(window, cx);
                if view
                    .buffers
                    .iter()
                    .any(|tab| tab.saving || tab.file.dirty())
                {
                    view.report("Установка отложена · есть несохранённые правки", cx);
                    return;
                }
                if view.remove_checkpoints(window, cx) {
                    match installer.launch() {
                        Ok(()) => window.remove_window(),
                        Err(error) => view.update_error(&error, window, cx),
                    }
                }
            });
        })
        .detach();
    }

    fn update_error(&mut self, error: &anyhow::Error, window: &mut Window, cx: &mut Context<Self>) {
        self.report("Не удалось обновить ArtStorm", cx);
        let answer = window.prompt(
            PromptLevel::Warning,
            "Не удалось обновить ArtStorm",
            Some(&format!("{error:#}")),
            &[PromptButton::ok("ОК")],
            cx,
        );
        cx.spawn_in(window, async move |_, _| {
            let _ = answer.await;
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_requires_matching_size_and_sha256() {
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify(&mut b"abc".as_slice(), 3, hash).is_ok());
        assert!(verify(&mut b"abc".as_slice(), 4, hash).is_err());
        assert!(verify(&mut b"abcd".as_slice(), 3, hash).is_err());
        assert!(verify(&mut b"abd".as_slice(), 3, hash).is_err());
    }
}
