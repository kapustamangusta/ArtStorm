use std::{
    io::{self, Read, Write},
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use gpui::{AsyncWindowContext, Context, PromptButton, PromptLevel, WeakEntity, Window};
use semver::Version;
use serde::Deserialize;

use crate::ArtStorm;

#[cfg(windows)]
mod windows;

const REPOSITORY: &str = "kapustamangusta/ArtStorm";

#[derive(Clone, Copy)]
enum Package {
    Windows,
    Ubuntu,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    state: String,
    size: u64,
    #[cfg(windows)]
    digest: Option<String>,
}

struct Update {
    version: Version,
    #[cfg(target_os = "linux")]
    release_url: String,
    #[cfg(windows)]
    download_url: String,
    #[cfg(windows)]
    asset: Asset,
}

fn newer_release(json: &[u8], installed: &Version, package: Package) -> Result<Option<Update>> {
    let release: Release = serde_json::from_slice(json)?;
    let tag = &release.tag_name;
    let Ok(version) = Version::parse(tag.strip_prefix('v').unwrap_or(tag)) else {
        return Ok(None);
    };
    if release.draft
        || release.prerelease
        || !version.pre.is_empty()
        || !version.cmp_precedence(installed).is_gt()
    {
        return Ok(None);
    }

    let name = match package {
        Package::Windows => format!("ArtStorm-{version}-x64-setup.exe"),
        Package::Ubuntu => format!("artstorm_{version}_amd64.deb"),
    };
    let Some(asset) = release
        .assets
        .into_iter()
        .find(|asset| asset.state == "uploaded" && asset.size != 0 && asset.name == name)
    else {
        return Ok(None);
    };
    #[cfg(not(windows))]
    drop(asset);
    Ok(Some(Update {
        version,
        #[cfg(target_os = "linux")]
        release_url: format!("https://github.com/{REPOSITORY}/releases/tag/{tag}"),
        #[cfg(windows)]
        download_url: format!("https://github.com/{REPOSITORY}/releases/download/{tag}/{name}"),
        #[cfg(windows)]
        asset,
    }))
}

fn check() -> Result<Option<Update>> {
    let mut json = Vec::new();
    fetch(
        &format!("https://api.github.com/repos/{REPOSITORY}/releases/latest"),
        "application/vnd.github+json",
        "8",
        1024 * 1024,
        &mut json,
    )?;
    let installed = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let package = if cfg!(windows) {
        Package::Windows
    } else {
        Package::Ubuntu
    };
    newer_release(&json, &installed, package)
}

pub(crate) fn system_curl() -> Result<Command> {
    #[cfg(windows)]
    let command = {
        use std::{os::windows::process::CommandExt, path::PathBuf};

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let system_root = std::env::var_os("SystemRoot").context("папка Windows недоступна")?;
        let mut command = Command::new(PathBuf::from(system_root).join("System32/curl.exe"));
        command.creation_flags(CREATE_NO_WINDOW);
        command
    };
    #[cfg(target_os = "linux")]
    let command = Command::new("/usr/bin/curl");
    Ok(command)
}

fn fetch(
    url: &str,
    accept: &str,
    timeout: &str,
    limit: u64,
    output: &mut impl Write,
) -> Result<u64> {
    let mut child = system_curl()?
        .args([
            "--disable",
            "--fail",
            "--silent",
            "--location",
            "--max-redirs",
            "3",
            "--globoff",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "4",
            "--max-time",
            timeout,
            "--max-filesize",
            &limit.to_string(),
            "--user-agent",
            concat!("ArtStorm/", env!("CARGO_PKG_VERSION")),
            "--header",
            &format!("Accept: {accept}"),
            "--url",
            url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("не удалось запустить curl")?;
    let mut stdout = child.stdout.take().unwrap().take(limit + 1);
    let copied = io::copy(&mut stdout, output);
    drop(stdout);
    if copied.as_ref().map_or(true, |&count| count > limit) {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let count = copied?;
    if count > limit || status.code() == Some(63) {
        bail!("превышен допустимый размер загрузки");
    }
    if !status.success() {
        bail!("ошибка скачивания (curl: {status})");
    }
    Ok(count)
}

async fn wait_for_dialog(view: &WeakEntity<ArtStorm>, cx: &mut AsyncWindowContext) -> bool {
    while let Ok(ready) = view.update_in(cx, |view, window, _| {
        !view.closing && !window.has_active_prompt() && view.buffers.iter().all(|tab| !tab.saving)
    }) {
        if ready {
            return true;
        }
        cx.background_executor()
            .timer(Duration::from_millis(250))
            .await;
    }
    false
}

impl ArtStorm {
    pub(crate) fn check_for_update(&self, window: &Window, cx: &mut Context<Self>) {
        let check = cx.background_executor().spawn(async { check() });
        cx.spawn_in(window, async move |view, cx| {
            let Ok(Some(update)) = check.await else {
                return;
            };
            if !wait_for_dialog(&view, cx).await {
                return;
            }
            let detail = if cfg!(windows) {
                "ArtStorm скачает и проверит установщик."
            } else {
                "Откроется страница выпуска с пакетом .deb."
            };
            let Ok(answer) = view.update_in(cx, |_, window, cx| {
                window.prompt(
                    PromptLevel::Info,
                    &format!("Доступен ArtStorm {}", update.version),
                    Some(detail),
                    &[PromptButton::cancel("Позже"), PromptButton::new("Обновить")],
                    cx,
                )
            }) else {
                return;
            };
            if answer.await == Ok(1) {
                let _ = view.update_in(cx, |view, window, cx| {
                    #[cfg(windows)]
                    view.download_update(update, window, cx);
                    #[cfg(target_os = "linux")]
                    {
                        let _ = (view, window);
                        cx.open_url(&update.release_url);
                    }
                });
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn offers_only_a_newer_stable_release_with_an_uploaded_package() {
        let mut release = json!({
            "tag_name": "v0.10.0",
            "draft": false,
            "prerelease": false,
            "assets": [{
                "name": "ArtStorm-0.10.0-x64-setup.exe",
                "state": "uploaded",
                "size": 123
            }]
        });
        let installed = Version::new(0, 9, 0);
        let select = |release: &serde_json::Value| {
            newer_release(
                &serde_json::to_vec(release).unwrap(),
                &installed,
                Package::Windows,
            )
            .unwrap()
        };
        assert_eq!(select(&release).unwrap().version, Version::new(0, 10, 0));
        assert!(
            newer_release(
                &serde_json::to_vec(&release).unwrap(),
                &installed,
                Package::Ubuntu
            )
            .unwrap()
            .is_none()
        );
        for (field, value) in [
            ("tag_name", json!("0.9.0")),
            ("tag_name", json!("0.8.0")),
            ("tag_name", json!("v0.10.0-rc.1")),
            ("tag_name", json!("invalid")),
            ("draft", json!(true)),
            ("prerelease", json!(true)),
        ] {
            let mut ineligible = release.clone();
            ineligible[field] = value;
            assert!(select(&ineligible).is_none());
        }
        release["assets"][0]["state"] = json!("new");
        assert!(select(&release).is_none());

        release["assets"][0]["state"] = json!("uploaded");
        release["assets"][0]["name"] = json!("artstorm_0.10.0_amd64.deb");
        assert!(
            newer_release(
                &serde_json::to_vec(&release).unwrap(),
                &installed,
                Package::Ubuntu
            )
            .unwrap()
            .is_some()
        );
    }
}
