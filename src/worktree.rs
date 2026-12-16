use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);
static MERGE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug)]
pub struct Worktree {
    pub repo: PathBuf,
    pub path: PathBuf,
    pub branch: String,
    base: String,
    attached: bool,
    merge: bool,
}

#[derive(Debug)]
pub struct CommitReport {
    pub branch: String,
    pub diff_stat: String,
}

impl CommitReport {
    pub fn render(&self) -> String {
        self.render_line(&format!(
            "branch {} (merge with `git merge {}`)",
            self.branch, self.branch
        ))
    }

    pub fn render_merged(&self, summary: &str) -> String {
        self.render_line(&format!("branch {} auto-merged: {summary}", self.branch))
    }

    fn render_line(&self, line: &str) -> String {
        let mut out = String::new();
        let stat = self.diff_stat.trim_end();
        if stat.is_empty() {
            out.push_str("no changes\n");
        } else {
            out.push_str(stat);
            out.push('\n');
        }
        out.push_str(line);
        out.push('\n');
        out
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("cannot run git: {err}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        Err(if stderr.is_empty() { stdout } else { stderr })
    }
}

fn worktrees_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("tking-agent").join("worktrees")
}

fn next_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let seq = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    format!("{}-{}-{}", std::process::id(), millis, seq)
}

impl Worktree {
    pub fn create(root: &Path) -> Result<Worktree, String> {
        Worktree::create_with(root, false)
    }

    pub fn create_with(root: &Path, merge: bool) -> Result<Worktree, String> {
        let repo = git(root, &["rev-parse", "--show-toplevel"])
            .map_err(|_| "isolate requires a git repository".to_owned())?;
        let repo = repo.trim();
        if repo.is_empty() {
            return Err("isolate requires a git repository".to_owned());
        }
        Worktree::create_in_with(Path::new(repo), merge)
    }

    pub fn create_in_with(repo: &Path, merge: bool) -> Result<Worktree, String> {
        if merge {
            ensure_merge_ready(repo)?;
        }
        let base = git(repo, &["rev-parse", "HEAD"])
            .map_err(|err| format!("isolate requires a commit in the repository: {err}"))?;
        let id = next_id();
        let branch = format!("tking-agent/{id}");
        let path = worktrees_dir().join(&id);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("cannot create worktree directory: {err}"))?;
        }
        let path_arg = path.to_string_lossy().into_owned();
        git(repo, &["worktree", "add", "-b", &branch, &path_arg, "HEAD"])
            .map_err(|err| format!("git worktree add failed: {err}"))?;
        Ok(Worktree {
            repo: repo.to_path_buf(),
            path,
            branch,
            base: base.trim().to_owned(),
            attached: true,
            merge,
        })
    }

    pub fn is_attached(&self) -> bool {
        self.attached
    }

    pub fn merge_requested(&self) -> bool {
        self.merge
    }

    pub fn merge_into_base(&mut self) -> Result<String, String> {
        if !self.merge {
            return Err("merge was not requested".to_owned());
        }
        let _guard = MERGE_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        ensure_merge_ready(&self.repo)?;
        let head = git(&self.repo, &["rev-parse", "HEAD"])?;
        let head = head.trim();
        if head != self.base {
            return Err(format!(
                "main repository HEAD moved since the worktree was created ({} -> {})",
                short_hash(&self.base),
                short_hash(head)
            ));
        }
        let target = git(&self.repo, &["rev-parse", "--abbrev-ref", "HEAD"])
            .ok()
            .filter(|name| !name.trim().is_empty() && name.trim() != "HEAD")
            .unwrap_or_else(|| "HEAD".to_owned());
        match git(
            &self.repo,
            &[
                "-c",
                "user.name=tking-agent",
                "-c",
                "user.email=tking-agent@localhost",
                "-c",
                "commit.gpgsign=false",
                "merge",
                "--no-edit",
                &self.branch,
            ],
        ) {
            Ok(output) => {
                let summary = output
                    .lines()
                    .next()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .unwrap_or("merged")
                    .to_owned();
                let note = match git(&self.repo, &["branch", "-d", &self.branch]) {
                    Ok(_) => String::new(),
                    Err(err) => format!("; branch {} kept ({err})", self.branch),
                };
                Ok(format!("merged into {target} ({summary}){note}"))
            }
            Err(err) => {
                if git(
                    &self.repo,
                    &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"],
                )
                .is_ok()
                    && let Err(abort_err) = git(&self.repo, &["merge", "--abort"])
                {
                    return Err(format!("{err}; merge --abort failed: {abort_err}"));
                }
                Err(err)
            }
        }
    }

    pub fn reattach(&mut self) -> Result<(), String> {
        if self.attached {
            return Ok(());
        }
        let path_arg = self.path.to_string_lossy().into_owned();
        git(&self.repo, &["worktree", "add", &path_arg, &self.branch])
            .map_err(|err| format!("git worktree add failed: {err}"))?;
        self.attached = true;
        Ok(())
    }

    pub fn commit(&self) -> Result<CommitReport, String> {
        if !self.attached {
            return Err("worktree is not attached".to_owned());
        }
        git(&self.path, &["add", "-A"])?;
        let status = git(&self.path, &["status", "--porcelain"])?;
        if !status.is_empty() {
            let message = format!("subagent work ({})", self.branch);
            git(
                &self.path,
                &[
                    "-c",
                    "user.name=tking-agent",
                    "-c",
                    "user.email=tking-agent@localhost",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "--no-verify",
                    "-m",
                    &message,
                ],
            )?;
        }
        let diff_stat = git(&self.path, &["diff", "--stat", &self.base, "HEAD"])?;
        Ok(CommitReport {
            branch: self.branch.clone(),
            diff_stat,
        })
    }

    pub fn detach(&mut self, keep_branch: bool) -> Result<(), String> {
        let mut error = None;
        if self.attached {
            let path_arg = self.path.to_string_lossy().into_owned();
            if git(&self.repo, &["worktree", "remove", "--force", &path_arg]).is_err() {
                let _ = std::fs::remove_dir_all(&self.path);
                let _ = git(&self.repo, &["worktree", "prune"]);
            }
            if self.path.exists() {
                return Err(format!("cannot remove worktree {}", self.path.display()));
            }
            self.attached = false;
        }
        if !keep_branch && git(&self.repo, &["branch", "-D", &self.branch]).is_err() {
            let branch_ref = format!("refs/heads/{}", self.branch);
            if git(&self.repo, &["rev-parse", "--verify", &branch_ref]).is_ok() {
                error.get_or_insert(format!("cannot delete branch {}", self.branch));
            }
        }
        match error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

fn ensure_merge_ready(repo: &Path) -> Result<(), String> {
    let status = git(repo, &["status", "--porcelain"])?;
    if !status.trim().is_empty() {
        return Err("merge requires a clean working tree in the main repository".to_owned());
    }
    Ok(())
}

fn short_hash(hash: &str) -> &str {
    &hash[..hash.len().min(7)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git_ok(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn temp_repo(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "tking-agent-worktree-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", "-q"]);
        std::fs::write(root.join("a.txt"), "base\n").unwrap();
        git_ok(&root, &["add", "-A"]);
        git_ok(
            &root,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@local",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        root
    }

    fn branch_exists(repo: &Path, branch: &str) -> bool {
        git(
            repo,
            &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
        )
        .is_ok()
    }

    #[test]
    fn create_fails_outside_a_git_repository() {
        let root =
            std::env::temp_dir().join(format!("tking-agent-worktree-nogit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let err = Worktree::create(&root).expect_err("must fail");
        assert!(err.contains("requires a git repository"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn worktree_lifecycle_commits_branch_and_removes_directory() {
        let repo = temp_repo("lifecycle");
        let mut worktree = Worktree::create(&repo).unwrap();
        assert!(worktree.path.is_dir());
        assert!(worktree.branch.starts_with("tking-agent/"));
        assert!(branch_exists(&repo, &worktree.branch));
        assert!(worktree.path.join("a.txt").is_file());

        std::fs::write(worktree.path.join("b.txt"), "subagent work\n").unwrap();
        let report = worktree.commit().unwrap();
        assert_eq!(report.branch, worktree.branch);
        assert!(report.diff_stat.contains("b.txt"), "{}", report.diff_stat);
        let rendered = report.render();
        assert!(rendered.contains(&worktree.branch), "{rendered}");
        assert!(rendered.contains("b.txt"), "{rendered}");
        assert!(
            rendered.lines().last().unwrap().contains(&worktree.branch),
            "{rendered}"
        );

        worktree.detach(true).unwrap();
        assert!(!worktree.path.exists());
        assert!(branch_exists(&repo, &worktree.branch));
        assert!(!repo.join("b.txt").exists(), "main tree stays untouched");
        let log = git(&repo, &["log", "--format=%s", "-1", &worktree.branch]).unwrap();
        assert!(log.contains(&worktree.branch), "{log}");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn worktree_detach_without_keep_deletes_branch() {
        let repo = temp_repo("delete");
        let mut worktree = Worktree::create(&repo).unwrap();
        std::fs::write(worktree.path.join("c.txt"), "lost\n").unwrap();
        worktree.detach(false).unwrap();
        assert!(!worktree.path.exists());
        assert!(!branch_exists(&repo, &worktree.branch));
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn worktree_reattach_restores_committed_files() {
        let repo = temp_repo("reattach");
        let mut worktree = Worktree::create(&repo).unwrap();
        std::fs::write(worktree.path.join("b.txt"), "kept\n").unwrap();
        worktree.commit().unwrap();
        worktree.detach(true).unwrap();
        assert!(!worktree.path.exists());
        worktree.reattach().unwrap();
        assert!(worktree.is_attached());
        assert_eq!(
            std::fs::read_to_string(worktree.path.join("b.txt"))
                .unwrap()
                .trim(),
            "kept"
        );
        worktree.detach(false).unwrap();
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn worktree_commit_failure_keeps_worktree_attached() {
        let repo = temp_repo("commit-fail");
        let mut worktree = Worktree::create(&repo).unwrap();
        std::fs::write(worktree.path.join("b.txt"), "work\n").unwrap();
        let git_dir =
            PathBuf::from(git(&worktree.path, &["rev-parse", "--absolute-git-dir"]).unwrap());
        std::fs::write(git_dir.join("index.lock"), "").unwrap();
        let err = worktree.commit().expect_err("commit must fail");
        assert!(err.contains("index.lock"), "{err}");
        assert!(worktree.is_attached());
        assert!(worktree.path.join("b.txt").is_file());
        std::fs::remove_file(git_dir.join("index.lock")).unwrap();
        worktree.detach(false).unwrap();
        assert!(!worktree.path.exists());
        assert!(!branch_exists(&repo, &worktree.branch));
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn worktree_merge_into_base_merges_and_deletes_branch() {
        let repo = temp_repo("merge-ok");
        let mut worktree = Worktree::create_with(&repo, true).unwrap();
        assert!(worktree.merge_requested());
        std::fs::write(worktree.path.join("b.txt"), "subagent\n").unwrap();
        worktree.commit().unwrap();
        worktree.detach(true).unwrap();
        let summary = worktree.merge_into_base().unwrap();
        assert!(summary.contains("merged into"), "{summary}");
        assert_eq!(
            std::fs::read_to_string(repo.join("b.txt")).unwrap().trim(),
            "subagent"
        );
        assert!(!branch_exists(&repo, &worktree.branch));
        let log = git(&repo, &["log", "--format=%s", "-1"]).unwrap();
        assert!(log.contains("subagent work"), "{log}");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn worktree_merge_refuses_dirty_main_tree_and_keeps_branch() {
        let repo = temp_repo("merge-dirty");
        let mut worktree = Worktree::create_with(&repo, true).unwrap();
        std::fs::write(worktree.path.join("b.txt"), "subagent\n").unwrap();
        worktree.commit().unwrap();
        worktree.detach(true).unwrap();
        std::fs::write(repo.join("a.txt"), "dirty\n").unwrap();
        let err = worktree.merge_into_base().expect_err("merge must fail");
        assert!(err.contains("clean working tree"), "{err}");
        assert!(branch_exists(&repo, &worktree.branch));
        assert!(!repo.join("b.txt").exists());
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "dirty\n"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn worktree_merge_refuses_moved_head_and_keeps_branch() {
        let repo = temp_repo("merge-moved");
        let mut worktree = Worktree::create_with(&repo, true).unwrap();
        std::fs::write(worktree.path.join("b.txt"), "subagent\n").unwrap();
        worktree.commit().unwrap();
        worktree.detach(true).unwrap();
        std::fs::write(repo.join("a.txt"), "main moved\n").unwrap();
        git_ok(&repo, &["add", "-A"]);
        git_ok(
            &repo,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@local",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "main moved",
            ],
        );
        let err = worktree.merge_into_base().expect_err("merge must fail");
        assert!(err.contains("HEAD moved"), "{err}");
        assert!(branch_exists(&repo, &worktree.branch));
        assert!(!repo.join("b.txt").exists());
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn worktree_merge_git_failure_keeps_branch_and_leaves_main_clean() {
        let repo = temp_repo("merge-fail");
        let mut worktree = Worktree::create_with(&repo, true).unwrap();
        std::fs::write(worktree.path.join("b.txt"), "subagent\n").unwrap();
        worktree.commit().unwrap();
        worktree.detach(true).unwrap();
        let git_dir = PathBuf::from(git(&repo, &["rev-parse", "--absolute-git-dir"]).unwrap());
        std::fs::write(git_dir.join("index.lock"), "").unwrap();
        let err = worktree.merge_into_base().expect_err("merge must fail");
        assert!(!err.is_empty(), "{err}");
        assert!(branch_exists(&repo, &worktree.branch));
        assert!(!repo.join("b.txt").exists());
        std::fs::remove_file(git_dir.join("index.lock")).unwrap();
        let status = git(&repo, &["status", "--porcelain"]).unwrap();
        assert!(status.is_empty(), "{status}");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn worktree_create_with_merge_requires_clean_main_tree() {
        let repo = temp_repo("merge-start-dirty");
        std::fs::write(repo.join("a.txt"), "dirty\n").unwrap();
        let err = Worktree::create_with(&repo, true).expect_err("must fail");
        assert!(err.contains("clean working tree"), "{err}");
        let branches = git(&repo, &["branch", "--list", "tking-agent/*"]).unwrap();
        assert!(branches.is_empty(), "{branches}");
        let worktrees = git(&repo, &["worktree", "list", "--porcelain"]).unwrap();
        assert_eq!(
            worktrees
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count(),
            1,
            "{worktrees}"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }
}
