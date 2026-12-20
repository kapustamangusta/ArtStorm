use super::*;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Branch {
    pub name: String,
    pub remote: bool,
    pub tip: String,
    pub upstream: Option<(String, String)>,
    pub tracking: String,
}

#[derive(Default, Eq, PartialEq)]
pub struct Info {
    pub repository: PathBuf,
    pub current: String,
    pub branches: Vec<Branch>,
    pub remotes: Vec<String>,
    pub merging: bool,
    pub conflicts: bool,
    head: Vec<u8>,
    merge_head: Vec<u8>,
    endpoints: Vec<u8>,
}

pub fn load(root: &Path) -> Result<Info> {
    let status = status(root)?;
    let output = command(root)
        .args([
            "for-each-ref",
            "--sort=refname",
            concat!(
                "--format=%(refname)%00%(objectname)%00%(upstream:remotename)%00",
                "%(upstream:remoteref)%00%(symref)%00%(upstream:track,nobracket)"
            ),
            "refs/heads",
            "refs/remotes",
        ])
        .output()?;
    check(&output, false)?;
    let mut branches = Vec::new();
    for row in std::str::from_utf8(&output.stdout)?.lines() {
        let fields: Vec<_> = row.split('\0').collect();
        if fields.len() != 6 || !fields[4].is_empty() {
            continue;
        }
        let (name, remote) = if let Some(name) = fields[0].strip_prefix("refs/heads/") {
            (name, false)
        } else if let Some(name) = fields[0].strip_prefix("refs/remotes/") {
            (name, true)
        } else {
            continue;
        };
        branches.push(Branch {
            name: name.into(),
            remote,
            tip: fields[1].into(),
            upstream: fields[3]
                .strip_prefix("refs/heads/")
                .map(|name| (fields[2].into(), name.into())),
            tracking: fields[5].into(),
        });
    }
    let output = command(root).args(["remote", "-v"]).output()?;
    check(&output, false)?;
    let mut remotes = Vec::new();
    for line in output.stdout.split(|&b| b == b'\n') {
        if let Some(end) = line.iter().position(|&b| b == b'\t') {
            let name = std::str::from_utf8(&line[..end])?.to_owned();
            if !remotes.contains(&name) {
                remotes.push(name)
            }
        }
    }
    Ok(Info {
        merging: status.merging(),
        repository: status.repository,
        conflicts: status.conflicts,
        current: status.branch,
        branches,
        remotes,
        head: status.head,
        merge_head: status.merge_head,
        endpoints: output.stdout,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Create,
    Switch,
    Rename,
    Delete,
    Merge,
    Abort,
    Fetch,
    Push,
    Pull,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Create => "Создать и перейти",
            Self::Switch => "Переключиться",
            Self::Rename => "Переименовать",
            Self::Delete => "Удалить ветку",
            Self::Merge => "Слить",
            Self::Abort => "Отменить слияние",
            Self::Fetch => "Fetch",
            Self::Push => "Push",
            Self::Pull => "Pull",
        }
    }

    pub fn writes_files(self) -> bool {
        matches!(
            self,
            Self::Switch | Self::Create | Self::Merge | Self::Abort | Self::Pull
        )
    }
}

pub struct Plan {
    pub kind: Kind,
    pub detail: String,
    args: Vec<String>,
    name: Option<String>,
}

impl Info {
    pub fn active(&self) -> Option<&Branch> {
        self.branches
            .iter()
            .find(|b| !b.remote && b.name == self.current)
    }

    pub fn default_remote(&self) -> usize {
        let name = self
            .active()
            .and_then(|b| b.upstream.as_ref())
            .map_or("origin", |u| u.0.as_str());
        self.remotes.iter().position(|r| r == name).unwrap_or(0)
    }

    pub fn destination(&self, remote: &str) -> &str {
        self.active()
            .and_then(|b| b.upstream.as_ref())
            .filter(|u| u.0 == remote)
            .map_or(&self.current, |u| u.1.as_str())
    }

    pub fn plan(&self, kind: Kind, selected: usize, input: &str, remote: usize) -> Result<Plan> {
        use Kind::*;
        if (self.merging || self.conflicts) && !matches!(kind, Abort | Fetch) {
            bail!("Завершите слияние или разрешите конфликты");
        }
        let current = self.current.as_str();
        let mut name = None;
        let mut args = Vec::<&str>::new();
        let mut tail = Vec::<String>::new();
        let detail = match kind {
            Create => {
                if self.head.starts_with(b"(initial)") {
                    bail!("Создайте первый коммит")
                }
                name = Some(input.to_owned());
                args.extend(["switch", "--no-overwrite-ignore", "-c", input, "HEAD"]);
                format!("Создать ветку {input} от {current} и переключиться на неё")
            }
            Abort => {
                if !self.merging {
                    bail!("Нет незавершённого слияния")
                }
                args.extend(["merge", "--abort"]);
                format!(
                    "Отменить слияние в {current}. Правки, внесённые при разрешении конфликтов, могут быть потеряны."
                )
            }
            Switch | Delete | Rename | Merge => {
                let b = self.branches.get(selected).context("Выберите ветку")?;
                let branch = b.name.as_str();
                if !b.remote && branch == current && kind != Rename {
                    bail!("Это текущая ветка")
                }
                if b.remote && matches!(kind, Delete | Rename) {
                    bail!("Выберите локальную ветку")
                }
                match kind {
                    Switch if b.remote => {
                        let local = self
                            .remotes
                            .iter()
                            .filter_map(|r| branch.strip_prefix(r)?.strip_prefix('/'))
                            .min_by_key(|s| s.len())
                            .context("Не найден источник ветки")?;
                        name = Some(local.to_owned());
                        args.extend([
                            "switch",
                            "--no-overwrite-ignore",
                            "--track",
                            "-c",
                            local,
                            "--",
                        ]);
                        tail.push(format!("refs/remotes/{branch}"));
                        format!(
                            "Создать локальную {local} с отслеживанием {branch} и перейти в неё"
                        )
                    }
                    Switch => {
                        args.extend([
                            "switch",
                            "--no-guess",
                            "--no-overwrite-ignore",
                            "--",
                            branch,
                        ]);
                        format!("Перейти из {current} в {branch}")
                    }
                    Rename => {
                        name = Some(input.to_owned());
                        args.extend(["branch", "-m", "--", branch, input]);
                        format!("Переименовать локальную ветку {branch} в {input}")
                    }
                    Delete => {
                        args.extend(["branch", "-d", "--", branch]);
                        format!(
                            "Удалить локальную ветку {branch} ({}) без принудительного удаления",
                            &b.tip[..8]
                        )
                    }
                    Merge => {
                        if self.active().is_none() {
                            bail!("Переключитесь на локальную ветку")
                        }
                        args.extend(merge_args());
                        let ns = if b.remote { "remotes" } else { "heads" };
                        tail.push(format!("refs/{ns}/{branch}"));
                        format!(
                            "Слить {branch} в {current}. При расхождении Git создаст коммит слияния."
                        )
                    }
                    _ => unreachable!(),
                }
            }
            Fetch | Push | Pull => {
                let remote = self
                    .remotes
                    .get(remote)
                    .context("Нет удалённого репозитория")?;
                if remote.starts_with('-') || remote.contains(':') || remote == "." {
                    bail!("Недопустимое имя удалённого репозитория")
                }
                let target = self.destination(remote);
                if kind != Fetch && self.active().is_none() {
                    bail!("Нужна локальная ветка с коммитом")
                }
                match kind {
                    Fetch => {
                        args.extend(["fetch", "--no-recurse-submodules", "--", remote]);
                        format!("Обновить ссылки {remote}")
                    }
                    Push => {
                        args.extend([
                            "push",
                            "--porcelain",
                            "--no-force",
                            "--no-follow-tags",
                            "--recurse-submodules=no",
                        ]);
                        if self.active().is_some_and(|b| b.upstream.is_none()) {
                            args.push("--set-upstream")
                        }
                        args.extend(["--", remote]);
                        tail.push(format!("refs/heads/{current}:refs/heads/{target}"));
                        format!(
                            "Отправить {current} ({}) → {remote}/{target}",
                            &self.active().unwrap().tip[..8]
                        )
                    }
                    Pull => {
                        args.extend([
                            "fetch",
                            "--no-recurse-submodules",
                            "--no-tags",
                            "--",
                            remote,
                        ]);
                        tail.push(format!("refs/heads/{target}"));
                        format!(
                            "Получить {remote}/{target} → {current} и выполнить слияние без rebase"
                        )
                    }
                    _ => unreachable!(),
                }
            }
        };
        if let Some(n) = &name
            && (n.is_empty()
                || n.starts_with('-')
                || n.contains("@{")
                || n.contains(['\n', '\r', '\0']))
        {
            bail!("Введите корректное имя ветки")
        }
        Ok(Plan {
            kind,
            detail,
            name,
            args: args.into_iter().map(str::to_owned).chain(tail).collect(),
        })
    }
}

fn merge_args() -> [&'static str; 6] {
    [
        "merge",
        "--ff",
        "--no-edit",
        "--no-autostash",
        "--no-overwrite-ignore",
        "--",
    ]
}

fn clean(root: &Path) -> Result<()> {
    let out = command(root)
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=no",
            "--ignore-submodules=none",
        ])
        .output()?;
    check(&out, false)?;
    if !out.stdout.is_empty() {
        bail!("Перед слиянием закоммитьте изменения отслеживаемых файлов и индекса")
    }
    Ok(())
}

pub fn execute(root: &Path, preview: &Info, plan: &Plan) -> Result<String> {
    if let Some(name) = &plan.name {
        check(
            &command(root)
                .args(["check-ref-format", "--branch", name])
                .output()?,
            false,
        )?;
    }
    if &load(root)? != preview {
        bail!("Состояние веток изменилось. Проверьте обновлённый список")
    }
    if matches!(plan.kind, Kind::Merge | Kind::Pull) {
        clean(root)?
    }
    let out = command(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(&plan.args)
        .output()?;
    check(&out, false)?;
    let mut output = output_text(&out);
    if plan.kind == Kind::Pull {
        // Pin the fetched commit before rechecking the worktree. Another
        // fetch can replace FETCH_HEAD while status is being collected.
        let fetched = command(root)
            .args(["rev-parse", "--verify", "FETCH_HEAD^{commit}"])
            .output()?;
        check(&fetched, false)?;
        let tip = std::str::from_utf8(&fetched.stdout)?.trim();
        let current = status(root)?;
        if current.head != preview.head || current.branch != preview.current || current.merging() {
            bail!("Текущая ветка изменилась во время Fetch. Слияние отменено");
        }
        clean(root)?;
        let merge = command(root).args(merge_args()).arg(tip).output()?;
        check(&merge, false)?;
        output.push_str(&format!("\n{}", output_text(&merge)));
    }
    Ok(output)
}
