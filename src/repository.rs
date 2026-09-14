use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};

const GIT_TIMEOUT: Duration = Duration::from_secs(180);
const CHECK_INTERVAL: Duration = Duration::from_millis(100);
const STDERR_CAPTURE_LIMIT: usize = 64 * 1024;
const STDERR_MESSAGE_LIMIT: usize = 3000;

pub(crate) struct RepositoryClient {
    path: PathBuf,
}

impl RepositoryClient {
    pub(crate) fn try_new(url: &str) -> Result<Self> {
        Self::try_new_at(url, PathBuf::from("data/repository"))
    }

    #[cfg(test)]
    pub(crate) fn try_new_for_test(url: &str, path: PathBuf) -> Result<Self> {
        Self::try_new_at(url, path)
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
                    .args(["remote", "get-url", "origin"])
                    .stdout(Stdio::piped()),
                "проверка origin",
            )?;

            ensure!(
                String::from_utf8(origin)?.trim() == url,
                "origin локальной копии не совпадает с DAILIES_REPO_URL"
            );
        } else {
            let parent = path
                .parent()
                .context("у пути локальной копии нет родительской папки")?;
            fs::create_dir_all(parent).context("не удалось создать папку для репозитория")?;
            run_git_with_timeout(
                Command::new("git")
                    .args(["clone", "--"])
                    .arg(url)
                    .arg(&path)
                    .stdout(Stdio::null()),
                "клонирование",
                GIT_TIMEOUT,
                Some(url),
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
                .args(["pull", "--ff-only"])
                .stdout(Stdio::null()),
            "обновление",
        )?;
        Ok(())
    }
}

fn run_git(command: &mut Command, action: &str) -> Result<Vec<u8>> {
    run_git_with_timeout(command, action, GIT_TIMEOUT, None)
}

fn run_git_with_timeout(
    command: &mut Command,
    action: &str,
    timeout: Duration,
    redact_url: Option<&str>,
) -> Result<Vec<u8>> {
    let mut child = command
        .stderr(if redact_url.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .spawn()
        .with_context(|| format!("не удалось запустить git: {action}"))?;
    let stderr_reader = child.stderr.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut captured = Vec::new();
            let mut overflow = false;
            let mut buffer = [0_u8; 4096];
            while let Ok(size) = pipe.read(&mut buffer) {
                if size == 0 {
                    break;
                }
                if overflow {
                    continue;
                }
                if captured.len() + size > STDERR_CAPTURE_LIMIT {
                    captured.clear();
                    overflow = true;
                } else {
                    captured.extend_from_slice(&buffer[..size]);
                }
            }
            (captured, overflow)
        })
    });
    let started = Instant::now();
    loop {
        if let Some(status) = child
            .try_wait()
            .with_context(|| format!("не удалось дождаться git: {action}"))?
        {
            let (stderr, overflow) = stderr_reader
                .map(|reader| reader.join().unwrap_or_default())
                .unwrap_or_default();
            if !status.success() {
                let detail = if overflow {
                    "stderr Git слишком длинный; подробности опущены".to_owned()
                } else {
                    let detail = String::from_utf8_lossy(&stderr);
                    let redacted = match redact_url {
                        Some(url) => detail.replace(url, "<DAILIES_REPO_URL>"),
                        None => detail.to_string(),
                    };
                    redacted.trim().chars().take(STDERR_MESSAGE_LIMIT).collect()
                };
                if detail.is_empty() {
                    bail!("git: {action} завершилось с кодом {status}");
                }
                bail!("git: {action} завершилось с кодом {status}: {detail}");
            }
            let mut stdout = Vec::new();
            if let Some(mut pipe) = child.stdout.take() {
                pipe.read_to_end(&mut stdout)
                    .with_context(|| format!("не удалось прочитать вывод git: {action}"))?;
            }
            return Ok(stdout);
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "git: {action} превысило таймаут в {} секунд",
                timeout.as_secs()
            );
        }
        thread::sleep(CHECK_INTERVAL.min(timeout.saturating_sub(started.elapsed())));
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        process::Command,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    use anyhow::Result;

    use super::{RepositoryClient, run_git, run_git_with_timeout};
    use crate::{
        daily::{DailySnapshot, DailyTime},
        state::AppState,
    };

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

    #[test]
    fn clone_error_keeps_git_reason_without_exposing_repository_url() -> Result<()> {
        let dir = TestDir::new()?;
        let url = dir.0.join("credential-secret-repository");
        let url = url.to_string_lossy().into_owned();
        let error = RepositoryClient::try_new_at(&url, dir.0.join("repository"))
            .err()
            .expect("несуществующий репозиторий должен вызвать ошибку");
        let message = error.to_string();

        assert!(
            message.contains("клонирование завершилось с кодом"),
            "{message}"
        );
        assert!(message.contains("fatal:"), "{message}");
        assert!(message.contains("<DAILIES_REPO_URL>"), "{message}");
        assert!(!message.contains("credential-secret"), "{message}");
        Ok(())
    }

    #[test]
    fn failed_pull_keeps_todays_local_reminders_available() -> Result<()> {
        let dir = TestDir::new()?;
        let path = dir.0.join("repository");
        let repository = RepositoryClient::try_new_at(env!("CARGO_MANIFEST_DIR"), path.clone())?;
        let dailies_dir = path.join("dailies");
        fs::create_dir(&dailies_dir)?;
        fs::write(
            dailies_dir.join("2026-09-14.md"),
            "📝 Main tasks:\n- [ ] Первая (9:20)\n- [ ] Вторая (9:21)\n- [ ] Третья (9:22)\n",
        )?;
        run_git(
            Command::new("git")
                .arg("-C")
                .arg(&path)
                .args(["remote", "set-url", "origin"])
                .arg(dir.0.join("unavailable"))
                .stdout(std::process::Stdio::null()),
            "тестовая смена origin",
        )?;

        let mut state = AppState::try_new(
            repository,
            PathBuf::from("dailies"),
            dir.0.join("delivery.state"),
        )?;
        let date = "2026-09-14".parse()?;
        assert!(state.sync(date).is_err());
        assert!(!state.last_pull_succeeded());
        state.reload_local(date)?;
        let DailySnapshot::Loaded { dailies, .. } = state.snapshot() else {
            panic!("локальный дейлик должен остаться доступным");
        };
        assert_eq!(dailies.due_by(DailyTime::try_new(9, 23)?).len(), 3);

        run_git(
            Command::new("git")
                .arg("-C")
                .arg(&path)
                .args(["remote", "set-url", "origin", env!("CARGO_MANIFEST_DIR")])
                .stdout(std::process::Stdio::null()),
            "восстановление origin в тесте",
        )?;
        fs::write(
            dailies_dir.join("2026-09-14.md"),
            "📝 Main tasks:\n- [ ] Ошибка (24:00)\n",
        )?;
        assert!(state.sync(date).is_err());
        assert!(state.last_pull_succeeded());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn stops_command_after_timeout() {
        let started = Instant::now();
        let error = run_git_with_timeout(
            Command::new("sleep").arg("2"),
            "тест таймаута",
            Duration::from_millis(50),
            None,
        )
        .unwrap_err();

        assert!(error.to_string().contains("превысило таймаут"));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
