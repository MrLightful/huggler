use super::*;
use crate::workspace::{BuildCacheFailure, BuildCacheReport};
use std::{fs, path::Component, time::SystemTime};

struct Cache {
    path: PathBuf,
    checkout: Option<PathBuf>,
    external: bool,
    used_at: SystemTime,
}

fn path_text(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| Error::Invalid("build cache paths require UTF-8".into()))
}

fn cache_stats(path: &Path) -> Result<Option<(u64, SystemTime)>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_dir() || path.canonicalize()? != path {
        return Err(Error::Invalid(
            "build cache path changed since registration".into(),
        ));
    }
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    let device = fs::metadata(path.parent().unwrap())?.dev();
    let mut bytes = 0u64;
    let mut modified = metadata.modified()?;
    let mut pending = vec![path.to_owned()];
    while let Some(entry) = pending.pop() {
        let metadata = fs::symlink_metadata(&entry)?;
        #[cfg(unix)]
        if metadata.dev() != device {
            return Err(Error::Invalid(
                "build cache crosses a filesystem boundary".into(),
            ));
        }
        if entry
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(".git"))
        {
            return Err(Error::Invalid("build cache contains a Git checkout".into()));
        }
        modified = modified.max(metadata.modified()?);
        if metadata.is_dir() {
            for child in fs::read_dir(entry)? {
                pending.push(child?.path());
            }
        } else if metadata.is_file() {
            bytes = bytes.saturating_add(metadata.len());
        }
    }
    Ok(Some((bytes, modified)))
}

fn check_untracked(checkout: &Path, name: &str) -> Result<()> {
    let pathspec = format!(":(icase,literal){name}");
    let tracked = git(checkout, &["ls-files", "--with-tree=HEAD", "--", &pathspec])?;
    if !tracked.is_empty() {
        return Err(Error::Invalid("build cache overlaps tracked files".into()));
    }
    Ok(())
}

impl Database {
    pub fn set_build_cache_budget(&self, bytes: Option<u64>) -> Result<()> {
        if let Some(bytes) = bytes {
            let bytes = i64::try_from(bytes).map_err(|_| {
                Error::Invalid("build cache budget exceeds SQLite integer range".into())
            })?;
            self.db.execute(
                "INSERT INTO build_cache_policy VALUES(1,?) ON CONFLICT(id)
                 DO UPDATE SET budget_bytes=excluded.budget_bytes",
                [bytes],
            )?;
        } else {
            self.db.execute("DELETE FROM build_cache_policy", [])?;
        }
        Ok(())
    }

    fn managed_cache_checkout(&self, path: &Path) -> Result<ManagedCheckout> {
        let checkout = self
            .db
            .query_row(
                "SELECT common_dir,base_commit FROM worktree WHERE path=?1 AND attachment_only=0
             UNION ALL
             SELECT a.common_dir,a.base_commit FROM allocated_workspace a
             JOIN project p ON p.id=a.project WHERE p.root=?1",
                [path_text(path)?],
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
            .ok_or(Error::Forbidden)?;
        if path.canonicalize()? != path
            || !fs::symlink_metadata(path.join(".git"))?.is_file()
            || worktree::common_dir(path)? != checkout.common_dir
            || !git(path, &["rev-parse", "--show-prefix"])?.is_empty()
        {
            return Err(Error::Invalid(
                "expected the registered Git worktree root".into(),
            ));
        }
        Ok(checkout)
    }

    pub fn register_build_cache(&self, checkout: &Path, relative: &Path) -> Result<()> {
        let name = path_text(relative)?;
        if !matches!(relative.components().next(), Some(Component::Normal(part)) if part == name)
            || name.contains(['/', '\\', '\0'])
            || name.eq_ignore_ascii_case(".git")
        {
            return Err(Error::Invalid("expected one build directory name".into()));
        }
        self.managed_cache_checkout(checkout)?;
        check_untracked(checkout, name)?;
        let path = checkout.join(relative);
        cache_stats(&path)?;
        self.db.execute(
            "INSERT INTO build_cache VALUES(?1,?2,0,unixepoch()) ON CONFLICT(path)
             DO UPDATE SET used_at=excluded.used_at WHERE external=0 AND checkout=?2",
            params![path_text(&path)?, path_text(checkout)?],
        )?;
        Ok(())
    }

    pub fn managed_build_cache(&self, checkout: &Path) -> Result<PathBuf> {
        self.managed_cache_checkout(checkout)?;
        let parent = self.state_dir.join("build-caches");
        if parent.starts_with(checkout) || crate::layout::private_dir(&parent)? != parent {
            return Err(Error::Invalid(
                "expected a private cache root outside the checkout".into(),
            ));
        }
        let checkout = path_text(checkout)?;
        let existing: Option<String> = self
            .db
            .query_row(
                "SELECT path FROM build_cache WHERE checkout=? AND external=1",
                [checkout],
                |row| row.get(0),
            )
            .optional()?;
        let path = existing.map_or_else(|| parent.join(new_id()), PathBuf::from);
        // Verify both existing and newly created directories before returning them to a builder.
        if path.parent() != Some(parent.as_path()) || crate::layout::private_dir(&path)? != path {
            return Err(Error::Invalid("managed build cache path changed".into()));
        }
        self.db.execute(
            "INSERT INTO build_cache VALUES(?1,?2,1,unixepoch()) ON CONFLICT(path)
             DO UPDATE SET used_at=excluded.used_at",
            params![path_text(&path)?, checkout],
        )?;
        Ok(path)
    }

    pub fn unregister_build_cache(&self, path: &Path) -> Result<()> {
        self.db
            .execute("DELETE FROM build_cache WHERE path=?", [path_text(path)?])?;
        Ok(())
    }

    fn cache_in_use(&self, path: &Path, terminals: &[PathBuf]) -> Result<bool> {
        Ok(terminals.iter().any(|root| root.starts_with(path))
            || self
                .db
                .prepare(
                    "SELECT 1 FROM allocated_workspace a JOIN project p ON p.id=a.project
             WHERE p.root=?1 AND coalesce(a.launch_until,0)>unixepoch()
             UNION ALL SELECT 1 FROM workspace_setup s JOIN project p ON p.id=s.project
             WHERE p.root=?1 AND s.state='running'
             UNION ALL SELECT 1 FROM run r JOIN thread t ON t.id=r.thread_id
             JOIN project p ON p.id=t.project WHERE coalesce(t.worktree_path,p.root)=?1
             AND (r.status IN ('queued','starting','running','waiting')
                  OR EXISTS(SELECT 1 FROM native_child n WHERE n.run_id=r.id AND n.active))",
                )?
                .exists([path_text(path)?])?)
    }

    fn evict_cache(&self, cache: &Cache, terminals: &[PathBuf]) -> Result<Option<u64>> {
        if let Some(checkout) = &cache.checkout
            && self.cache_in_use(checkout, terminals)?
        {
            return Ok(None);
        }
        let _guard = if cache.external {
            if cache.path.parent() != Some(self.state_dir.join("build-caches").as_path()) {
                return Err(Error::Invalid("managed build cache root changed".into()));
            }
            None
        } else {
            let checkout = cache.checkout.as_deref().ok_or(Error::Forbidden)?;
            let managed = self.managed_cache_checkout(checkout)?;
            let guard = WorktreeMutationGuard::acquire(&managed)?;
            check_untracked(
                checkout,
                path_text(Path::new(cache.path.file_name().unwrap()))?,
            )?;
            Some(guard)
        };
        let Some((bytes, _)) = cache_stats(&cache.path)? else {
            return Ok(None);
        };
        fs::remove_dir_all(&cache.path)?;
        if cache.checkout.is_none() {
            self.unregister_build_cache(&cache.path)?;
        }
        Ok(Some(bytes))
    }

    pub fn cleanup_build_caches(&self, terminals: &[PathBuf]) -> Result<BuildCacheReport> {
        let mut report = BuildCacheReport::default();
        let Some(budget) = self
            .db
            .query_row(
                "SELECT budget_bytes FROM build_cache_policy WHERE id=1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
        else {
            return Ok(report);
        };
        let mut stmt = self
            .db
            .prepare("SELECT path,checkout,external,used_at FROM build_cache")?;
        let rows = stmt.query_map([], |row| {
            Ok(Cache {
                path: PathBuf::from(row.get::<_, String>(0)?),
                checkout: row.get::<_, Option<String>>(1)?.map(PathBuf::from),
                external: row.get(2)?,
                used_at: SystemTime::UNIX_EPOCH
                    + std::time::Duration::from_secs(row.get::<_, i64>(3)? as u64),
            })
        })?;
        let mut candidates = Vec::new();
        for row in rows {
            let cache = row?;
            match cache_stats(&cache.path) {
                Ok(Some((bytes, modified))) => {
                    report.bytes_remaining = report.bytes_remaining.saturating_add(bytes);
                    candidates.push((cache.used_at.max(modified), cache));
                }
                Ok(None) => {
                    if cache.checkout.is_none() {
                        self.unregister_build_cache(&cache.path)?;
                    }
                }
                Err(error) => report.failures.push(BuildCacheFailure {
                    path: cache.path,
                    reason: error.to_string(),
                }),
            }
        }
        candidates
            .sort_by(|(a, left), (b, right)| a.cmp(b).then_with(|| left.path.cmp(&right.path)));
        for (_, cache) in candidates {
            if report.bytes_remaining <= budget as u64 {
                break;
            }
            match self.evict_cache(&cache, terminals) {
                Ok(Some(bytes)) => {
                    report.bytes_remaining = report.bytes_remaining.saturating_sub(bytes);
                    report.bytes_freed = report.bytes_freed.saturating_add(bytes);
                    report.removed.push(cache.path);
                }
                Ok(None) => (),
                Err(error) => report.failures.push(BuildCacheFailure {
                    path: cache.path,
                    reason: error.to_string(),
                }),
            }
        }
        Ok(report)
    }
}
