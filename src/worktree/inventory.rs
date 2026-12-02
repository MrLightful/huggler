pub(crate) use super::is_checkout;
use super::{common_dir, git};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Checkout {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub locked: bool,
    pub prunable: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BranchRef {
    pub name: String,
    pub commit: String,
    pub checkout_path: Option<PathBuf>,
}

pub(crate) fn require_repository(path: &Path) -> Result<()> {
    if !path.is_dir() {
        return Err(Error::CheckoutUnavailable(path.into()));
    }
    if !is_checkout(path) {
        return Err(Error::Unsupported(
            "project does not have a Git checkout".into(),
        ));
    }
    Ok(())
}

pub(crate) fn checkouts(root: &Path) -> Result<Vec<Checkout>> {
    require_repository(root)?;
    let output = git(root, &["worktree", "list", "--porcelain", "-z"])?;
    let mut checkouts = Vec::new();
    let mut current: Option<Checkout> = None;
    for field in output.split('\0') {
        if let Some(path) = field.strip_prefix("worktree ") {
            let path = PathBuf::from(path);
            let stale = path.canonicalize().ok().as_deref() != Some(path.as_path());
            current = Some(Checkout {
                path,
                branch: None,
                head: None,
                locked: false,
                prunable: stale,
            });
        } else if field.is_empty() {
            if let Some(checkout) = current.take() {
                checkouts.push(checkout);
            }
        } else if field == "bare" {
            current = None;
        } else if let Some(checkout) = &mut current {
            if let Some(branch) = field.strip_prefix("branch refs/heads/") {
                checkout.branch = Some(branch.into());
            } else if let Some(head) = field.strip_prefix("HEAD ") {
                checkout.head = head.bytes().any(|byte| byte != b'0').then(|| head.into());
            } else if field == "locked" || field.starts_with("locked ") {
                checkout.locked = true;
            } else if field == "prunable" || field.starts_with("prunable ") {
                checkout.prunable = true;
            }
        }
    }
    checkouts.sort_unstable_by(|left, right| left.path.cmp(&right.path));
    Ok(checkouts)
}

pub(crate) fn find_checkout(root: &Path, target: &Path) -> Result<Checkout> {
    let target = target.canonicalize().map_err(|_| Error::Forbidden)?;
    let checkout = checkouts(root)?
        .into_iter()
        .find(|checkout| checkout.path == target && !checkout.prunable)
        .ok_or(Error::Forbidden)?;
    if !is_checkout(&target)
        || PathBuf::from(common_dir(root)?).canonicalize()?
            != PathBuf::from(common_dir(&target)?).canonicalize()?
    {
        return Err(Error::Forbidden);
    }
    Ok(checkout)
}

pub(crate) fn refs(root: &Path, namespace: &[&str]) -> Result<Vec<BranchRef>> {
    require_repository(root)?;
    let mut args = vec![
        "for-each-ref",
        "--sort=refname",
        "--format=%(refname)%00%(objectname)%00%(symref)",
    ];
    args.extend(namespace);
    let output = git(root, &args)?;
    let checkouts = checkouts(root)?;
    Ok(output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\0');
            let name = fields.next()?;
            let commit = fields.next()?;
            if !fields.next()?.is_empty() {
                return None;
            }
            let checkout_path = name.strip_prefix("refs/heads/").and_then(|branch| {
                checkouts
                    .iter()
                    .find(|checkout| {
                        !checkout.prunable && checkout.branch.as_deref() == Some(branch)
                    })
                    .map(|checkout| checkout.path.clone())
            });
            Some(BranchRef {
                name: name.into(),
                commit: commit.into(),
                checkout_path,
            })
        })
        .collect())
}

pub(crate) fn default_branch(root: &Path) -> (Option<String>, Option<String>) {
    let remotes = git(root, &["remote"]).unwrap_or_default();
    let remote = remotes
        .lines()
        .find(|name| *name == "origin")
        .or_else(|| remotes.lines().next())
        .map(str::to_owned);
    let remote_head = remote.as_ref().and_then(|remote| {
        git(
            root,
            &[
                "symbolic-ref",
                "--quiet",
                &format!("refs/remotes/{remote}/HEAD"),
            ],
        )
        .ok()
        .and_then(|name| {
            name.strip_prefix(&format!("refs/remotes/{remote}/"))
                .map(str::to_owned)
        })
    });
    let branch = remote_head
        .or_else(|| {
            ["main", "master"]
                .into_iter()
                .find(|name| {
                    git(
                        root,
                        &[
                            "show-ref",
                            "--verify",
                            "--quiet",
                            &format!("refs/heads/{name}"),
                        ],
                    )
                    .is_ok()
                })
                .map(str::to_owned)
        })
        .or_else(|| git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok());
    (branch, remote)
}

pub(crate) fn resolve_base(
    root: &Path,
    requested: Option<&str>,
    from_remote: bool,
) -> Result<String> {
    let (branch, remote) = default_branch(root);
    let remote = if from_remote {
        Some(remote.ok_or_else(|| Error::Invalid("project has no Git remote".into()))?)
    } else {
        None
    };
    let reference = if let Some(requested) = requested {
        if requested.starts_with('-') {
            return Err(Error::Invalid(
                "expected a branch ref or a full commit ID".into(),
            ));
        }
        if (requested.len() == 40 || requested.len() == 64)
            && requested.bytes().all(|byte| byte.is_ascii_hexdigit())
            && !from_remote
        {
            return super::base_at(root, requested).map(|(_, commit)| commit);
        }
        if requested.starts_with("refs/heads/") && from_remote {
            format!(
                "refs/remotes/{}/{}",
                remote.as_deref().unwrap(),
                &requested["refs/heads/".len()..]
            )
        } else if requested.starts_with("refs/") {
            requested.into()
        } else if let Some(remote) = &remote {
            if requested.starts_with(&format!("{remote}/")) {
                format!("refs/remotes/{requested}")
            } else {
                format!("refs/remotes/{remote}/{requested}")
            }
        } else {
            let local = format!("refs/heads/{requested}");
            if git(root, &["show-ref", "--verify", "--quiet", &local]).is_ok() {
                local
            } else {
                format!("refs/remotes/{requested}")
            }
        }
    } else {
        let branch =
            branch.ok_or_else(|| Error::Invalid("project has no default branch".into()))?;
        if let Some(remote) = &remote {
            format!("refs/remotes/{remote}/{branch}")
        } else {
            format!("refs/heads/{branch}")
        }
    };
    if !(reference.starts_with("refs/heads/") || reference.starts_with("refs/remotes/"))
        || git(root, &["check-ref-format", &reference]).is_err()
    {
        return Err(Error::Invalid(
            "expected a branch ref or a full commit ID".into(),
        ));
    }
    super::base_at(root, &reference).map(|(_, commit)| commit)
}
