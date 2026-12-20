use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context as _, Result, bail};
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Framework {
    Vitest,
    Jest,
}

impl Framework {
    pub fn label(self) -> &'static str {
        match self {
            Self::Vitest => "Vitest",
            Self::Jest => "Jest",
        }
    }

    fn entry(self) -> &'static str {
        match self {
            Self::Vitest => "node_modules/vitest/vitest.mjs",
            Self::Jest => "node_modules/jest/bin/jest.js",
        }
    }

    pub fn configure(self, command: &mut Command, report: &Path, file: Option<&Path>) {
        match self {
            Self::Vitest => {
                command
                    .args([
                        "run",
                        "--reporter=default",
                        "--reporter=json",
                        "--outputFile.json",
                    ])
                    .arg(report)
                    .args(["--includeTaskLocation", "--no-color", "--no-watch"]);
                if let Some(file) = file {
                    command.arg(file.to_string_lossy().replace('\\', "/"));
                }
            }
            Self::Jest => {
                command.args(["--json", "--outputFile"]).arg(report).args([
                    "--testLocationInResults",
                    "--no-color",
                    "--ci",
                    "--watch=false",
                    "--watchAll=false",
                ]);
                if let Some(file) = file {
                    command.arg("--runTestsByPath").arg(file);
                }
            }
        }
    }

    pub fn configure_coverage(self, command: &mut Command, output: &Path) {
        // Vitest cleans its reports directory before running. Always use a
        // private directory, separate from the test JSON and project output.
        match self {
            Self::Vitest => command.args([
                "--coverage.enabled",
                "--coverage.reporter=lcovonly",
                "--coverage.reportOnFailure",
                "--coverage.reportsDirectory",
            ]),
            Self::Jest => command.args([
                "--coverage",
                "--coverageReporters=lcovonly",
                "--coverageDirectory",
            ]),
        }
        .arg(output);
    }
}

pub(super) struct Runner {
    pub framework: Framework,
    pub path: PathBuf,
}

impl Runner {
    pub fn find(root: &Path, package: &Path, requested: Option<Framework>) -> Result<Self> {
        let directories = || {
            package
                .ancestors()
                .take_while(|path| path.starts_with(root))
        };
        let locate = |framework: Framework| {
            directories()
                .map(|dir| dir.join(framework.entry()))
                .find(|path| path.is_file())
                .map(|path| Self { framework, path })
        };

        // A package can declare Jest while its binary is hoisted to a workspace
        // root which also contains Vitest. Prefer the package's own intent.
        if let Some(framework) = requested.or_else(|| preference(package)) {
            return locate(framework).with_context(|| format!(
                "{} не найден для {}. Установите зависимости или выберите другой инструмент в панели тестов.",
                framework.label(), package.display()));
        }
        for directory in directories() {
            for framework in [Framework::Vitest, Framework::Jest] {
                let path = directory.join(framework.entry());
                if path.is_file() {
                    return Ok(Self { framework, path });
                }
            }
        }
        bail!(
            "Не найден локальный Vitest или Jest для {}. Установите зависимости проекта.",
            package.display()
        )
    }
}

fn preference(package: &Path) -> Option<Framework> {
    let manifest = fs::read(package.join("package.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or_default();
    // Read the script only as a hint. Never execute it or pass it to a shell.
    if let Some(script) = manifest["scripts"]["test"].as_str() {
        for token in script.split_whitespace() {
            match token.trim_matches(['\'', '"']).rsplit(['/', '\\']).next()? {
                "vitest" | "vitest.cmd" | "vitest.mjs" => return Some(Framework::Vitest),
                "jest" | "jest.cmd" => return Some(Framework::Jest),
                _ => {}
            }
        }
    }
    let only = |vitest, jest| match (vitest, jest) {
        (true, false) => Some(Framework::Vitest),
        (false, true) => Some(Framework::Jest),
        _ => None,
    };
    let config = |name| {
        ["ts", "js", "mjs", "cjs", "mts", "cts", "json"]
            .iter()
            .any(|ext| package.join(format!("{name}.config.{ext}")).is_file())
    };
    let dependency = |name: &str| {
        ["devDependencies", "dependencies", "optionalDependencies"]
            .iter()
            .any(|section| manifest[*section].get(name).is_some())
    };
    only(
        config("vitest"),
        config("jest") || manifest["jest"].is_object(),
    )
    .or_else(|| only(dependency("vitest"), dependency("jest")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn install(package: &Path, framework: Framework) -> Result<()> {
        let path = package.join(framework.entry());
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, "")?;
        Ok(())
    }

    #[test]
    fn auto_respects_nested_package_with_hoisted_runners_and_manual_override() -> Result<()> {
        let project = tempfile::tempdir()?;
        let root = project.path();
        let package = root.join("packages/shop");
        fs::create_dir_all(&package)?;
        install(root, Framework::Vitest)?;
        install(root, Framework::Jest)?;
        let manifest = package.join("package.json");
        fs::write(&manifest, r#"{"devDependencies":{"jest":"^30"}}"#)?;
        let run = Runner::find(root, &package, None)?;
        assert_eq!(run.framework, Framework::Jest);
        assert_eq!(run.path, root.join("node_modules/jest/bin/jest.js"));
        assert_eq!(
            Runner::find(root, &package, Some(Framework::Vitest))?.framework,
            Framework::Vitest
        );
        fs::write(&manifest, r#"{"scripts":{"test":"vitest run"},"jest":{}}"#)?;
        assert_eq!(
            Runner::find(root, &package, None)?.framework,
            Framework::Vitest
        );
        fs::write(
            &manifest,
            r#"{"scripts":{"test":"cross-env CI=true jest --verbose"},"devDependencies":{"vitest":"^3"}}"#,
        )?;
        assert_eq!(
            Runner::find(root, &package, None)?.framework,
            Framework::Jest
        );
        fs::write(&manifest, "{}")?;
        fs::write(package.join("jest.config.cjs"), "")?;
        assert_eq!(
            Runner::find(root, &package, None)?.framework,
            Framework::Jest
        );
        Ok(())
    }

    #[test]
    fn does_not_escape_project_or_substitute_an_unrequested_runner() -> Result<()> {
        let project = tempfile::tempdir()?;
        let root = project.path().join("app");
        install(project.path(), Framework::Jest)?;
        install(&root, Framework::Vitest)?;
        assert!(Runner::find(&root, &root, Some(Framework::Jest)).is_err());
        assert_eq!(
            Runner::find(&root, &root, None)?.framework,
            Framework::Vitest
        );
        fs::write(root.join("package.json"), r#"{"scripts":{"test":"jest"}}"#)?;
        assert!(Runner::find(&root, &root, None).is_err());
        Ok(())
    }

    #[test]
    fn jest_uses_literal_file_paths_and_its_own_json_flags() {
        let mut command = Command::new("node");
        Framework::Jest.configure(
            &mut command,
            Path::new("my report.json"),
            Some(Path::new("tests/[id] check.ts")),
        );
        let args = command
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect::<Vec<_>>();
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--outputFile", "my report.json"])
        );
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--runTestsByPath", "tests/[id] check.ts"])
        );
        assert!(args.contains(&"--json") && args.contains(&"--testLocationInResults"));
        assert!(!args.contains(&"--reporter=json"));
    }
}
