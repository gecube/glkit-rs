//! The git side of a tool that reviews a merge request in its pipeline: which
//! commit to compare with, a checkout of it, the files the change touches.
//! The base comes from GitLab's predefined CI variables; git is run as a
//! command.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// A git command that failed, with what it said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// The base commit to compare with and what it is; `explicit` (a `--base`
/// flag) wins. A merged-results pipeline checks out the merge into the
/// target, so the base is the target head; a plain merge request pipeline
/// checks out the merge request head, so the base is the merge base: the
/// target head would credit the merge request with whatever the target did
/// since. `None` outside a merge request pipeline.
pub fn base(explicit: Option<&str>) -> Option<(String, String)> {
    base_with(explicit, env)
}

/// [`base`] with the variables `env` gives.
pub fn base_with(explicit: Option<&str>, env: impl Fn(&str) -> Option<String>) -> Option<(String, String)> {
    let get = |k: &str| env(k).unwrap_or_default();
    if let Some(sha) = explicit.filter(|s| !s.is_empty()) {
        return Some((sha.to_string(), "base".into()));
    }
    let target = get("CI_MERGE_REQUEST_TARGET_BRANCH_NAME");
    if get("CI_MERGE_REQUEST_EVENT_TYPE") == "merged_result" {
        let sha = get("CI_MERGE_REQUEST_TARGET_BRANCH_SHA");
        if !sha.is_empty() {
            return Some((sha, format!("target {target}")));
        }
    }
    let sha = get("CI_MERGE_REQUEST_DIFF_BASE_SHA");
    if !sha.is_empty() {
        return Some((sha, format!("merge base with {target}")));
    }
    None
}

/// What the job's checkout is: the merged result, or the checkout of the
/// merge request head.
pub fn after_what() -> &'static str {
    after_what_with(env)
}

/// [`after_what`] with the variables `env` gives.
pub fn after_what_with(env: impl Fn(&str) -> Option<String>) -> &'static str {
    if env("CI_MERGE_REQUEST_EVENT_TYPE").as_deref() == Some("merged_result") { "merged result" } else { "checkout" }
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok()
}

fn git(repo: &Path, args: &[&str]) -> Result<Vec<u8>, Error> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|e| Error(format!("git {}: {e}", args.join(" "))))?;
    if !out.status.success() {
        let mut said = String::from_utf8_lossy(&out.stdout).into_owned();
        said.push_str(&String::from_utf8_lossy(&out.stderr));
        return Err(Error(format!("git {}: {}: {}", args.join(" "), out.status, said.trim())));
    }
    Ok(out.stdout)
}

/// A checkout of a commit next to the repository, removed when dropped.
#[derive(Debug)]
pub struct Worktree {
    repo: PathBuf,
    parent: PathBuf,
    dir: PathBuf,
}

impl Worktree {
    /// Where the commit is checked out.
    pub fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Worktree {
    fn drop(&mut self) {
        let _ = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(["worktree", "remove", "--force"])
            .arg(&self.dir)
            .output();
        let _ = std::fs::remove_dir_all(&self.parent);
    }
}

/// A new, empty directory `<tmp>/<prog>-ci-<unique>`.
fn temp_dir(prog: &str) -> Result<PathBuf, Error> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let tmp = std::env::temp_dir();
    let mut last = None;
    for _ in 0..100 {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = tmp.join(format!("{prog}-ci-{}-{nanos:x}{n}", std::process::id()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => return Err(Error(format!("making a directory in {}: {e}", tmp.display()))),
        }
    }
    Err(Error(format!("making a directory in {}: {}", tmp.display(), last.map(|e| e.to_string()).unwrap_or_default())))
}

/// Checks commit `sha` out next to `repo`, outside it: inside, it would show
/// up in the reviewed tree as untracked files. A shallow clone may lack the
/// commit, so it is fetched once if missing. `prog` names the temporary
/// directory. The worktree goes when the returned value is dropped.
pub fn base_worktree(prog: &str, repo: impl AsRef<Path>, sha: &str) -> Result<Worktree, Error> {
    let repo = repo.as_ref();
    if git(repo, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_err() {
        git(repo, &["fetch", "--quiet", "origin", sha])?;
    }
    let parent = temp_dir(prog)?;
    let dir = parent.join("base");
    let mut wt = Worktree { repo: repo.to_path_buf(), parent, dir };
    let dir = wt.dir.to_string_lossy().into_owned();
    git(repo, &["worktree", "add", "--quiet", "--detach", &dir, sha])?;
    wt.dir = std::fs::canonicalize(&wt.dir).map_err(|e| Error(format!("{dir}: {e}")))?;
    Ok(wt)
}

/// The paths that differ between `base` and `HEAD` of `repo`, a rename as
/// its two paths.
pub fn changed_files(repo: impl AsRef<Path>, base: &str) -> Result<Vec<String>, Error> {
    let out = git(repo.as_ref(), &["diff", "--name-only", "--no-renames", "-z", base, "HEAD"])
        .map_err(|e| Error(format!("git diff --name-only {} HEAD: {}", short(base), e.0)))?;
    Ok(out.split(|&b| b == 0).filter(|p| !p.is_empty()).map(|p| String::from_utf8_lossy(p).into_owned()).collect())
}

/// The commit checked out in `repo`, or `None` when git cannot tell.
pub fn head_sha(repo: impl AsRef<Path>) -> Option<String> {
    let out = git(repo.as_ref(), &["rev-parse", "HEAD"]).ok()?;
    Some(String::from_utf8_lossy(&out).trim().to_string())
}

/// A commit SHA cut to 8 characters, for logs and notes.
pub fn short(sha: &str) -> &str {
    match sha.char_indices().nth(8) {
        Some((i, _)) => &sha[..i],
        None => sha,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn run(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .envs([
                ("GIT_AUTHOR_NAME", "t"),
                ("GIT_AUTHOR_EMAIL", "t@example.org"),
                ("GIT_COMMITTER_NAME", "t"),
                ("GIT_COMMITTER_EMAIL", "t@example.org"),
                ("GIT_CONFIG_GLOBAL", "/dev/null"),
                ("GIT_CONFIG_SYSTEM", "/dev/null"),
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A repository with one commit per step: files written ("" to delete)
    /// before the commit. Returns the commit SHAs.
    fn repo(steps: &[&[(&str, &str)]]) -> (tempfile::TempDir, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "-q", "-b", "main"]);
        let mut shas = Vec::new();
        for (i, files) in steps.iter().enumerate() {
            for (p, body) in *files {
                let full = dir.path().join(p);
                if body.is_empty() {
                    std::fs::remove_file(&full).unwrap();
                    continue;
                }
                std::fs::create_dir_all(full.parent().unwrap()).unwrap();
                std::fs::write(&full, body).unwrap();
            }
            run(dir.path(), &["add", "-A"]);
            run(dir.path(), &["commit", "-q", "--allow-empty", "-m", &format!("step {i}")]);
            shas.push(run(dir.path(), &["rev-parse", "HEAD"]));
        }
        (dir, shas)
    }

    #[test]
    fn base_follows_the_pipeline() {
        let mut vars: HashMap<&str, &str> = HashMap::from([("CI_MERGE_REQUEST_TARGET_BRANCH_NAME", "main")]);
        let pick = |vars: &HashMap<&str, &str>, explicit| base_with(explicit, |k| vars.get(k).map(|v| v.to_string()));
        let pair = |a: &str, b: &str| Some((a.to_string(), b.to_string()));
        assert_eq!(pick(&vars, None), None, "not a merge request pipeline");

        vars.insert("CI_MERGE_REQUEST_DIFF_BASE_SHA", "abc");
        assert_eq!(pick(&vars, None), pair("abc", "merge base with main"));
        assert_eq!(after_what_with(|k| vars.get(k).map(|v| v.to_string())), "checkout");

        vars.insert("CI_MERGE_REQUEST_EVENT_TYPE", "merged_result");
        assert_eq!(pick(&vars, None).unwrap().0, "abc", "merged results without the target SHA: the merge base");
        vars.insert("CI_MERGE_REQUEST_TARGET_BRANCH_SHA", "def");
        assert_eq!(pick(&vars, None), pair("def", "target main"));
        assert_eq!(after_what_with(|k| vars.get(k).map(|v| v.to_string())), "merged result");

        assert_eq!(pick(&vars, Some("explicit")), pair("explicit", "base"), "--base wins");
        assert_eq!(pick(&vars, Some("")), pair("def", "target main"), "an empty --base is none");
    }

    #[test]
    fn base_worktree_checks_out_next_to_the_repo() {
        let (repo, shas) = repo(&[&[("a.txt", "one")], &[("a.txt", "two")]]);
        let wt = base_worktree("tool", repo.path(), &shas[0]).unwrap();
        let dir = wt.path().to_path_buf();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one");
        let canonical_repo = std::fs::canonicalize(repo.path()).unwrap();
        assert!(!dir.starts_with(&canonical_repo), "worktree at {}", dir.display());
        let parent = dir.parent().unwrap().file_name().unwrap().to_string_lossy().into_owned();
        assert!(parent.starts_with("tool-ci-"), "worktree at {}", dir.display());
        drop(wt);
        assert!(!dir.exists(), "worktree left at {}", dir.display());
        let list = run(repo.path(), &["worktree", "list"]);
        assert_eq!(list.lines().count(), 1, "worktrees left behind:\n{list}");
    }

    /// A shallow clone fetches the base it lacks.
    #[test]
    fn base_worktree_fetches_into_a_shallow_clone() {
        let (origin, shas) = repo(&[&[("a.txt", "one")], &[("a.txt", "two")]]);
        run(origin.path(), &["config", "uploadpack.allowReachableSHA1InWant", "true"]);
        let tmp = tempfile::tempdir().unwrap();
        let clone = tmp.path().join("clone");
        let url = format!("file://{}", origin.path().display());
        run(origin.path(), &["clone", "-q", "--depth", "1", &url, &clone.to_string_lossy()]);
        let wt = base_worktree("tool", &clone, &shas[0]).unwrap();
        assert_eq!(std::fs::read_to_string(wt.path().join("a.txt")).unwrap(), "one");
    }

    #[test]
    fn base_worktree_of_an_unknown_commit() {
        let (repo, _) = repo(&[&[("a.txt", "one")]]);
        let err = base_worktree("tool", repo.path(), &"0".repeat(40)).unwrap_err();
        assert!(err.0.contains("git fetch"), "{err}");
    }

    #[test]
    fn changed_files_and_head() {
        let (repo, shas) = repo(&[
            &[("keep.txt", "k"), ("gone.txt", "g"), ("old name.txt", "same")],
            &[("gone.txt", ""), ("new\nline.txt", "n"), ("keep.txt", "k2")],
        ]);
        run(repo.path(), &["mv", "old name.txt", "renamed.txt"]);
        run(repo.path(), &["commit", "-q", "-m", "rename"]);
        let mut got = changed_files(repo.path(), &shas[0]).unwrap();
        got.sort();
        assert_eq!(got, ["gone.txt", "keep.txt", "new\nline.txt", "old name.txt", "renamed.txt"]);
        assert_eq!(head_sha(repo.path()).unwrap(), run(repo.path(), &["rev-parse", "HEAD"]));
        let not_a_repo = tempfile::tempdir().unwrap();
        assert_eq!(head_sha(not_a_repo.path()), None);
        let err = changed_files(repo.path(), "nope").unwrap_err();
        assert!(err.0.contains("git diff --name-only nope HEAD"), "{err}");
    }

    #[test]
    fn short_cuts_to_eight() {
        assert_eq!(short("0123456789abcdef"), "01234567");
        assert_eq!(short("abc"), "abc");
    }
}
