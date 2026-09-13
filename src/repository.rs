use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use anyhow::{Context, Result, ensure};

pub(crate) struct RepositoryClient {
    path: PathBuf,
}

impl RepositoryClient {
    pub(crate) fn try_new(url: &str) -> Result<Self> {
        Self::try_new_at(url, PathBuf::from("data/repository"))
    }

    fn try_new_at(url: &str, path: PathBuf) -> Result<Self> {
        ensure!(!url.trim().is_empty(), "адрес репозитория не задан");

        if path.exists() {
            ensure!(
                path.join(".git").exists(),
                "{} существует, но не является Git-копией",
                path.display()
            );

            let origin = run_git(
                Command::new("git")
                    .arg("-C")
                    .arg(&path)
                    .args(["remote", "get-url", "origin"]),
                "проверка origin",
            )?;

            ensure!(
                String::from_utf8(origin.stdout)?.trim() == url,
                "origin локальной копии не совпадает с DAILIES_REPO_URL"
            );
        } else {
            let parent = path
                .parent()
                .context("у пути локальной копии нет родительской папки")?;
            fs::create_dir_all(parent).context("не удалось создать папку для репозитория")?;
            run_git(
                Command::new("git")
                    .args(["clone", "--"])
                    .arg(url)
                    .arg(&path),
                "клонирование",
            )?;
        }

        Ok(Self { path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn pull(&self) -> Result<()> {
        run_git(
            Command::new("git")
                .arg("-C")
                .arg(&self.path)
                .args(["pull", "--ff-only"]),
            "обновление",
        )?;
        Ok(())
    }
}

fn run_git(command: &mut Command, action: &str) -> Result<Output> {
    let output = command
        .output()
        .with_context(|| format!("не удалось запустить git: {action}"))?;
    ensure!(
        output.status.success(),
        "git: {action} завершилось с кодом {}",
        output.status
    );
    Ok(output)
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    use anyhow::Result;

    use super::RepositoryClient;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Result<Self> {
            let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
            let path = std::env::temp_dir().join(format!(
                "task-notifier-repository-{}-{stamp}",
                std::process::id()
            ));
            fs::create_dir(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn clones_reuses_and_pulls_local_repository() -> Result<()> {
        let dir = TestDir::new()?;
        let path = dir.0.join("repository");
        let url = env!("CARGO_MANIFEST_DIR");

        let repository = RepositoryClient::try_new_at(url, path.clone())?;
        assert_eq!(repository.path(), path);
        assert!(repository.path().join(".git").exists());
        repository.pull()?;

        let reused = RepositoryClient::try_new_at(url, path.clone())?;
        assert_eq!(reused.path(), path);
        assert!(RepositoryClient::try_new_at("different-origin", path).is_err());
        Ok(())
    }

    #[test]
    fn rejects_occupied_non_repository_path() -> Result<()> {
        let dir = TestDir::new()?;
        let path = dir.0.join("repository");
        fs::create_dir(&path)?;

        let error = RepositoryClient::try_new_at("some-origin", path).err();
        assert!(error.is_some_and(|error| error.to_string().contains("не является Git-копией")));
        Ok(())
    }
}
