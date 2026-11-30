use super::*;

struct ArchivedCheckout {
    path: String,
    common_dir: String,
    commit: String,
    git_ref: String,
    branch: Option<String>,
}

impl Database {
    pub(crate) fn archived_checkout(&self, path: &Path) -> Result<bool> {
        Ok(self
            .db
            .prepare("SELECT 1 FROM archived_checkout WHERE path=?")?
            .exists([path.to_str()])?)
    }

    pub fn archive_thread_checkout(
        &mut self,
        thread: &ThreadId,
        terminals: &[PathBuf],
    ) -> Result<()> {
        let path = self.service_checkout(thread)?;
        self.archive_checkout(&path, terminals)
    }

    pub fn retry_archives(&mut self, terminals: &[PathBuf]) -> Result<()> {
        let pending = self
            .db
            .prepare("SELECT path FROM archive_request")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for path in pending {
            if let Err(error) = self.archive_checkout(Path::new(&path), terminals) {
                eprintln!("Could not archive checkout at {path}: {error}");
            }
        }
        Ok(())
    }

    fn archive_checkout(&mut self, path: &Path, terminals: &[PathBuf]) -> Result<()> {
        let Some(merged_tip) = self
            .db
            .query_row(
                "SELECT merged_tip FROM archive_request WHERE path=?",
                [path.to_str()],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
        else {
            return Ok(());
        };
        if terminals.iter().any(|terminal| terminal.starts_with(path)) {
            return Ok(());
        }
        let saved = self
            .db
            .query_row(
                "SELECT commit_id,git_ref FROM archived_checkout WHERE path=?",
                [path.to_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if saved.is_some() && !path.try_exists()? {
            self.db
                .execute("DELETE FROM archive_request WHERE path=?", [path.to_str()])?;
            return Ok(());
        }
        let Some(checkout) = self
            .db
            .query_row(
                "SELECT common_dir,base_commit FROM worktree WHERE path=?1 AND ready=1
             UNION ALL SELECT a.common_dir,a.base_commit FROM allocated_workspace a
             JOIN project p ON p.id=a.project WHERE p.root=?1
             AND coalesce(a.launch_until,0)<=unixepoch()",
                [path.to_str()],
                |row| {
                    Ok(ManagedCheckout {
                        path: path.to_owned(),
                        common_dir: row.get(0)?,
                        base_commit: row.get(1)?,
                        project: None,
                    })
                },
            )
            .optional()?
        else {
            return Ok(());
        };
        if self
            .db
            .prepare(
                "SELECT 1 FROM thread t JOIN project p ON p.id=t.project
             WHERE coalesce(t.worktree_path,p.root)=?1 AND (
                NOT t.settled
                OR EXISTS(SELECT 1 FROM run r WHERE r.thread_id=t.id AND
                    (r.status IN ('queued','starting','running','waiting')
                     OR EXISTS(SELECT 1 FROM native_child n WHERE n.run_id=r.id AND n.active)))
             )
             UNION ALL SELECT 1 FROM workspace_setup s JOIN project p ON p.id=s.project
             WHERE p.root=?1 AND s.state='running'",
            )?
            .exists([path.to_str()])?
            || !path.is_dir()
            || path.canonicalize()? != path
        {
            return Ok(());
        }

        let tip = git(path, &["rev-parse", "--verify", "HEAD^{commit}"])?;
        // Automatic archival uses the exact head the host verified, including
        // squash merges whose source branch has already been deleted.
        if saved.as_ref().is_some_and(|(saved, _)| *saved != tip) {
            return Ok(());
        }
        if let Some(merged_tip) = merged_tip {
            if tip != merged_tip {
                return Ok(());
            }
        } else if tip != checkout.base_commit
            && git(path, &["for-each-ref", "--contains", &tip, "refs/remotes/"])?.is_empty()
        {
            return Ok(());
        }
        if inspect_checkout(&checkout, &tip).outcome != OrphanedWorktreeOutcome::Removable {
            return Ok(());
        }
        let _guard = WorktreeMutationGuard::acquire(&checkout)?;
        let repository = Path::new(&checkout.common_dir);
        if let Some((_, git_ref)) = saved {
            if git(repository, &["rev-parse", "--verify", &git_ref])? != tip {
                return Err(Error::Invalid("archived Git ref changed".into()));
            }
        } else {
            let branch = git(path, &["branch", "--show-current"])?;
            let git_ref = format!("refs/huggler/archive/{}", new_id());
            git(repository, &["update-ref", &git_ref, &tip, ""])?;
            // Persist the ref and journal before asking Git to remove the checkout.
            self.db.execute(
                "INSERT INTO archived_checkout VALUES(?,?,?,?,nullif(?,''))",
                params![path.to_str(), checkout.common_dir, tip, git_ref, branch],
            )?;
        }
        if inspect_checkout(&checkout, &tip).outcome == OrphanedWorktreeOutcome::Removable
            && !git_operation_in_progress(path)?
        {
            git(
                repository,
                &["worktree", "remove", "--", path.to_str().unwrap()],
            )?;
            self.db
                .execute("DELETE FROM archive_request WHERE path=?", [path.to_str()])?;
        }
        Ok(())
    }
}

fn git_operation_in_progress(path: &Path) -> Result<bool> {
    for state in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "BISECT_START",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
    ] {
        let file = git(
            path,
            &["rev-parse", "--path-format=absolute", "--git-path", state],
        )?;
        if Path::new(&file).try_exists()? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(in crate::store) fn request_archive(
    tx: &Transaction<'_>,
    thread: &ThreadId,
    expected: Option<&str>,
) -> Result<()> {
    let root: String = tx.query_row(
        "SELECT coalesce(t.worktree_path,p.root) FROM thread t
         JOIN project p ON p.id=t.project WHERE t.id=?",
        [&thread.0],
        |row| row.get(0),
    )?;
    if let Some(expected) = expected
        && !git(
            Path::new(&root),
            &["rev-parse", "--verify", "HEAD^{commit}"],
        )
        .is_ok_and(|tip| tip == expected)
    {
        return Err(Error::Busy);
    }
    tx.execute(
        "INSERT INTO archive_request SELECT ?1,?2
         WHERE EXISTS(SELECT 1 FROM worktree WHERE path=?1)
            OR EXISTS(SELECT 1 FROM allocated_workspace a JOIN project p ON p.id=a.project WHERE p.root=?1)
         ON CONFLICT(path) DO UPDATE SET merged_tip=coalesce(excluded.merged_tip,merged_tip)",
        params![root, expected],
    )?;
    Ok(())
}

pub(in crate::store) fn restore_thread_checkout(
    tx: &Transaction<'_>,
    thread: &ThreadId,
) -> Result<()> {
    tx.execute(
        "DELETE FROM archive_request WHERE path=(
            SELECT coalesce(t.worktree_path,p.root) FROM thread t
            JOIN project p ON p.id=t.project WHERE t.id=?
         )",
        [&thread.0],
    )?;
    let Some(saved) = tx
        .query_row(
            "SELECT a.path,a.common_dir,a.commit_id,a.git_ref,a.branch
         FROM thread t JOIN project p ON p.id=t.project
         JOIN archived_checkout a ON a.path=coalesce(t.worktree_path,p.root) WHERE t.id=?",
            [&thread.0],
            |row| {
                Ok(ArchivedCheckout {
                    path: row.get(0)?,
                    common_dir: row.get(1)?,
                    commit: row.get(2)?,
                    git_ref: row.get(3)?,
                    branch: row.get(4)?,
                })
            },
        )
        .optional()?
    else {
        return Ok(());
    };
    let path = Path::new(&saved.path);
    let repo = Path::new(&saved.common_dir);
    let recreate = !path.try_exists()?;
    if git(repo, &["rev-parse", "--verify", &saved.git_ref])? != saved.commit {
        return Err(Error::Invalid(
            "archived Git ref no longer matches the saved commit".into(),
        ));
    }
    if !recreate
        && (path.canonicalize()? != path
            || !std::fs::symlink_metadata(path.join(".git"))
                .is_ok_and(|metadata| metadata.is_file()))
    {
        return Err(Error::Invalid("archived workspace path is occupied".into()));
    }
    if recreate && has_registered_checkout(repo, &saved.path, &saved.commit)? {
        let parent = path
            .parent()
            .ok_or_else(|| Error::Invalid("invalid archived path".into()))?;
        if crate::layout::private_dir(parent)? != parent || path.is_symlink() {
            return Err(Error::Invalid("archived workspace path changed".into()));
        }
        git(
            repo,
            &[
                "worktree",
                "add",
                "--force",
                "--detach",
                &saved.path,
                &saved.commit,
            ],
        )?;
    }
    Worktree {
        path: saved.path.clone(),
        common_dir: saved.common_dir.clone(),
        base_commit: saved.commit.clone(),
        ready: false,
    }
    .prepare()?;
    if recreate {
        if let Some(branch) = &saved.branch {
            let branch_ref = format!("refs/heads/{branch}");
            if git(repo, &["rev-parse", "--verify", &branch_ref])
                .is_ok_and(|tip| tip == saved.commit)
            {
                // Git refuses to switch if the branch is claimed by another checkout.
                // In that case the restored worktree stays detached at the saved tip.
                let _ = git(path, &["switch", "--no-guess", "--", branch]);
            }
        }
    }
    if path.canonicalize()? != path
        || !std::fs::symlink_metadata(path.join(".git")).is_ok_and(|metadata| metadata.is_file())
        || worktree::common_dir(path)? != saved.common_dir
        || git(path, &["rev-parse", "--verify", "HEAD^{commit}"])? != saved.commit
    {
        return Err(Error::Invalid(
            "archived workspace path is occupied or changed".into(),
        ));
    }
    tx.execute("DELETE FROM archived_checkout WHERE path=?", [&saved.path])?;
    Ok(())
}

fn has_registered_checkout(repo: &Path, path: &str, commit: &str) -> Result<bool> {
    let entries = git(repo, &["worktree", "list", "--porcelain", "-z"])?;
    let worktree = format!("worktree {path}");
    let head = format!("HEAD {commit}");
    Ok(entries.split("\0\0").any(|entry| {
        let mut fields = entry.split('\0');
        fields.next() == Some(worktree.as_str()) && fields.next() == Some(head.as_str())
    }))
}
