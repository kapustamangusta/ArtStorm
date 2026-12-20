use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use super::model::*;

pub fn repository(root: &Path) -> Result<String> {
    let mut git = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        git.creation_flags(0x0800_0000);
    }
    let output = git
        .current_dir(root)
        .args(["remote", "get-url", "origin"])
        .output()
        .context("Не удалось запустить Git")?;
    if !output.status.success() {
        bail!("Настройте origin для репозитория GitHub");
    }
    parse_remote(std::str::from_utf8(&output.stdout)?.trim())
}

fn parse_remote(url: &str) -> Result<String> {
    let path = [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
        "git://github.com/",
    ]
    .into_iter()
    .find_map(|prefix| url.strip_prefix(prefix))
    .context("Поддерживается origin на github.com по HTTPS или SSH")?
    .trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let valid = |part: &str| {
        !matches!(part, "" | "." | "..")
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c))
    };
    if !path
        .split_once('/')
        .is_some_and(|(owner, repo)| valid(owner) && valid(repo))
    {
        bail!("Некорректное имя репозитория GitHub")
    }
    Ok(path.into())
}

pub fn authenticated() -> bool {
    token().is_some()
}

fn token() -> Option<String> {
    ["GH_TOKEN", "GITHUB_TOKEN"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_graphic()))
}

pub trait Api {
    fn request(&self, path: &str, body: Option<Value>) -> Result<Vec<u8>>;

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        serde_json::from_slice(&self.request(path, None)?)
            .context("Не удалось прочитать ответ GitHub")
    }

    fn pages<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>> {
        let mut rows = vec![];
        for page in 1..=30 {
            let batch: Vec<T> = self.get(&format!("{path}?per_page=100&page={page}"))?;
            let done = batch.len() < 100;
            rows.extend(batch);
            if done {
                break;
            }
        }
        Ok(rows)
    }

    fn list(&self, closed: bool, page: usize) -> Result<Vec<Pull>> {
        let state = if closed { "closed" } else { "open" };
        self.get(&format!(
            "pulls?state={state}&sort=updated&direction=desc&per_page={PAGE_SIZE}&page={page}"
        ))
    }

    fn details(&self, number: u64) -> Result<Details> {
        let path = format!("pulls/{number}");
        let pr: Pull = self.get(&path)?;
        let files = self.pages(&format!("{path}/files"))?;
        let mut notes: Vec<Note> = self.pages(&format!("issues/{number}/comments"))?;
        let reviews: Vec<Note> = self.pages(&format!("{path}/reviews"))?;
        notes.extend(reviews.into_iter().filter(|n| {
            n.state.as_deref() != Some("PENDING")
                && (n.state.as_deref() != Some("COMMENTED")
                    || n.body.as_ref().is_some_and(|s| !s.is_empty()))
        }));
        notes.extend(self.pages::<Note>(&format!("{path}/comments"))?);
        let latest: Pull = self.get(&path)?;
        if latest.head.sha != pr.head.sha || latest.base.sha != pr.base.sha {
            bail!("Ветки изменились при загрузке. Обновите PR через F5")
        }
        Ok(Details::new(latest, files, notes))
    }

    fn publish(&self, pr: &Pull, target: &Target, text: &str) -> Result<()> {
        let number = pr.number;
        let (endpoint, body) = target.payload(number, text)?;
        if let Target::Line { head, base, .. } = target {
            let latest: Pull = self.get(&format!("pulls/{number}"))?;
            if *head != latest.head.sha || latest.base.sha != *base {
                bail!("Ветки изменились. Обновите PR и выберите строку заново")
            }
        }
        self.request(&endpoint, Some(body))?;
        Ok(())
    }
}

pub struct Github(pub String);

impl Api for Github {
    fn request(&self, path: &str, body: Option<Value>) -> Result<Vec<u8>> {
        // Only the validated owner/repo and locally constructed routes enter the URL.
        // Do not follow redirects or pass tokens and comment text in argv.
        let mut config = String::new();
        if let Some(token) = token() {
            config.push_str(&format!(
                "header = {}\n",
                serde_json::to_string(&format!("Authorization: Bearer {token}"))?
            ));
        } else if body.is_some() {
            bail!("Задайте GH_TOKEN или GITHUB_TOKEN и перезапустите ArtStorm")
        }
        if let Some(body) = body {
            config.push_str(&format!(
                "data-binary = {}\n",
                serde_json::to_string(&body.to_string())?
            ));
        }
        let mut curl = crate::update::system_curl()?;
        let mut child = curl
            .args([
                "--disable",
                "--silent",
                "--globoff",
                "--proto",
                "=https",
                "--connect-timeout",
                "6",
                "--max-time",
                "25",
                "--max-filesize",
                "16777216",
                "--user-agent",
                concat!("ArtStorm/", env!("CARGO_PKG_VERSION")),
                "--header",
                "Accept: application/vnd.github+json",
                "--header",
                "Content-Type: application/json",
                "--write-out",
                "\n%{http_code}",
                "--url",
                &format!("https://api.github.com/repos/{}/{path}", self.0),
                "--config",
                "-",
            ])
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("Не удалось запустить системный curl")?;
        let sent = child.stdin.take().unwrap().write_all(config.as_bytes());
        let mut out = child.wait_with_output()?;
        sent.context("Не удалось передать запрос curl")?;
        if !out.status.success() {
            bail!(
                "GitHub недоступен или ответ слишком велик (curl {}). Обновите через F5",
                out.status
            )
        }
        let end = out
            .stdout
            .iter()
            .rposition(|b| *b == b'\n')
            .context("Нет HTTP-статуса")?;
        match &out.stdout[end + 1..] {
            b"200" | b"201" => {}
            b"401" => bail!("GitHub отклонил токен. Проверьте GH_TOKEN или GITHUB_TOKEN"),
            b"403" | b"429" => {
                bail!("GitHub ограничил запросы. Проверьте права токена или повторите позже")
            }
            b"404" => bail!("GitHub не нашёл PR или репозиторий. Проверьте origin и права токена"),
            b"422" => bail!("GitHub отклонил комментарий. Обновите PR и проверьте строку"),
            code => bail!("GitHub вернул HTTP {}", String::from_utf8_lossy(code)),
        }
        out.stdout.truncate(end);
        Ok(out.stdout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_github_repositories_are_accepted() {
        for url in [
            "git@github.com:org/demo.git",
            "https://github.com/org/demo/",
            "ssh://git@github.com/org/demo.git",
        ] {
            assert_eq!(parse_remote(url).unwrap(), "org/demo");
        }
        for url in [
            "https://github.com.other/org/demo",
            "https://github.com/../demo",
            "git@github.com:org/demo?redirect",
            "https://github.com/org/demo/pulls",
        ] {
            assert!(parse_remote(url).is_err());
        }
    }
}
