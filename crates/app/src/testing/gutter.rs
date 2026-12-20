use std::{ops::Range, path::PathBuf};

use gpui::{Context, Pixels, Point, Window};

use super::{
    Framework,
    framework::Runner,
    runner::{Filter, Target},
};
use crate::{ArtStorm, menu::MenuItem, project::node_package};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Run,
    Coverage,
    Debug,
}

pub(crate) struct DebugTest {
    pub framework: Framework,
    pub entry: PathBuf,
    pub package: PathBuf,
    pub file: PathBuf,
    pub name: String,
    pub pattern: String,
}

impl DebugTest {
    pub fn args(&self) -> Vec<String> {
        let path = self.file.to_string_lossy();
        let mut args: Vec<String> = match self.framework {
            Framework::Jest => [
                "--runInBand",
                "--ci",
                "--watch=false",
                "--watchAll=false",
                "--runTestsByPath",
                &path,
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            Framework::Vitest => [
                "run",
                "--pool=forks",
                "--no-file-parallelism",
                "--maxWorkers=1",
                "--no-watch",
                &path.replace('\\', "/"),
            ]
            .into_iter()
            .map(String::from)
            .collect(),
        };
        // A pause inside an async test should not immediately time out on resume.
        args.extend([
            "--no-color".into(),
            "--testTimeout=2147483647".into(),
            "--testNamePattern".into(),
            self.pattern.clone(),
        ]);
        args
    }
}

impl ArtStorm {
    pub(crate) fn open_test_menu(
        &mut self,
        id: u64,
        version: u64,
        indices: Range<usize>,
        at: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self
            .buffer(id)
            .filter(|tab| tab.highlight_version == Some(version))
        else {
            return;
        };
        let groups = indices
            .filter_map(|index| {
                let call = tab.test_calls.get(index)?;
                let name = call.name.replace(['\r', '\n', '\t'], " ");
                Some(vec![
                    MenuItem::new(
                        format!("Запустить «{name}»"),
                        move |view, window, cx| {
                            view.test_from_editor(id, version, index, Action::Run, window, cx)
                        },
                    )
                    .enabled(self.tests.running.is_none()),
                    MenuItem::new(
                        format!("Запустить с покрытием «{name}»"),
                        move |view, window, cx| {
                            view.test_from_editor(id, version, index, Action::Coverage, window, cx)
                        },
                    )
                    .enabled(self.tests.running.is_none()),
                    MenuItem::new(
                        format!("Отладить «{name}»"),
                        move |view, window, cx| {
                            view.test_from_editor(id, version, index, Action::Debug, window, cx)
                        },
                    ),
                ])
            })
            .collect();
        self.show_context_menu(at, groups, cx);
    }

    fn test_from_editor(
        &mut self,
        id: u64,
        version: u64,
        index: usize,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let Some(tab) = self.buffer(id).filter(|tab| {
            tab.highlight_version == Some(version) && tab.file.document.version() == version
        }) else {
            return;
        };
        if tab.saving {
            self.report("Дождитесь сохранения теста", cx);
            return;
        }
        let file = tab.file.path.clone();
        let Some(filter) = Filter::from_call(&file, &tab.test_calls, index) else {
            self.report("В наборе не найдено тестов с постоянным именем", cx);
            return;
        };
        let name = tab.test_calls[index].name.clone();
        let preferred = self.tests.preferred;
        let save = self.save_tab_task(id, window, cx);
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |view, cx| {
            if let Some(task) = save
                && !task.await
            {
                return;
            }
            let project = root.clone();
            let source = file.clone();
            let (package, runner) = executor
                .spawn(async move {
                    let package = node_package(&project, source.parent().unwrap_or(&project));
                    let runner = (action == Action::Debug)
                        .then(|| Runner::find(&project, &package, preferred));
                    (package, runner)
                })
                .await;
            let _ = view.update_in(cx, |view, window, cx| {
                if view.root.as_ref() != Some(&root)
                    || !view.buffer(id).is_some_and(|tab| {
                        tab.file.document.version() == version
                            && tab.file.path == file
                            && !tab.file.dirty()
                    })
                {
                    return;
                }
                match runner {
                    None => view.start_tests(
                        super::Plan::Selection(Target::from_source(
                            package,
                            filter,
                            action == Action::Coverage,
                        )),
                        preferred,
                        window,
                        cx,
                    ),
                    Some(Err(error)) => view.report(format!("{error:#}"), cx),
                    Some(Ok(runner)) => {
                        let Some(pattern) = filter.pattern() else {
                            return;
                        };
                        view.debug_test(
                            root,
                            DebugTest {
                                framework: runner.framework,
                                entry: runner.path,
                                package,
                                file,
                                name,
                                pattern,
                            },
                            window,
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }
}
