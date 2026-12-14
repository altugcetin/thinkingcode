use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Info {
    pub repo: String,
    pub branch: String,
    pub upstream: bool,
    pub ahead: u32,
    pub behind: u32,
    pub staged: u32,
    pub modified: u32,
    pub untracked: u32,
    pub conflicts: u32,
}

impl Info {
    pub fn clean(&self) -> bool {
        self.staged + self.modified + self.untracked + self.conflicts == 0
    }
}

fn run(path: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new(crate::platform::program("git"))
        .arg("-C")
        .arg(path)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn repo_name(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/');
    let parts: Vec<&str> = url
        .strip_suffix(".git")
        .unwrap_or(url)
        .split(['/', ':', '\\'])
        .filter(|p| !p.is_empty())
        .collect();
    let (name, rest) = parts.split_last()?;
    let owner = rest
        .last()
        .filter(|o| rest.len() > 1 && !o.contains(['@', '.']));
    Some(match owner {
        Some(o) => format!("{o}/{name}"),
        None => name.to_string(),
    })
}

pub fn parse(status: &str) -> Info {
    let mut info = Info::default();
    let mut commit = "";
    for line in status.lines() {
        let mut words = line.split(' ');
        match (words.next(), words.next()) {
            (Some("#"), Some("branch.oid")) => commit = words.next().unwrap_or(""),
            (Some("#"), Some("branch.head")) => info.branch = words.collect::<Vec<_>>().join(" "),
            (Some("#"), Some("branch.upstream")) => info.upstream = true,
            (Some("#"), Some("branch.ab")) => {
                let mut count = || {
                    words
                        .next()
                        .and_then(|w| w.trim_start_matches(['+', '-']).parse().ok())
                        .unwrap_or(0)
                };
                info.ahead = count();
                info.behind = count();
            }
            (Some("1" | "2"), Some(xy)) => {
                info.staged += u32::from(!xy.starts_with('.'));
                info.modified += u32::from(!xy.ends_with('.'));
            }
            (Some("u"), _) => info.conflicts += 1,
            (Some("?"), _) => info.untracked += 1,
            _ => {}
        }
    }
    if info.branch == "(detached)" {
        info.branch = format!("@{}", commit.chars().take(7).collect::<String>());
    }
    info
}

pub fn read(path: &Path) -> Option<Info> {
    let mut info = parse(&run(path, &["status", "--porcelain=v2", "--branch"])?);
    info.repo = run(path, &["remote", "get-url", "origin"])
        .and_then(|url| repo_name(&url))
        .or_else(|| {
            let top = run(path, &["rev-parse", "--show-toplevel"])?;
            let name = Path::new(top.trim()).file_name()?;
            Some(name.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    Some(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_from_any_remote_style_without_credentials() {
        for (url, want) in [
            ("https://github.com/octo/app.git\n", "octo/app"),
            ("git@github.com:octo/app.git", "octo/app"),
            ("https://user:secret@example.com/group/sub/app", "sub/app"),
            ("https://secret@example.com/app.git", "app"),
            ("/srv/git/app.git", "git/app"),
            ("app", "app"),
        ] {
            assert_eq!(repo_name(url).as_deref(), Some(want), "{url}");
        }
    }

    #[test]
    fn porcelain_status_is_counted() {
        let i = parse(
            "# branch.oid 0123456789abcdef\n# branch.head main\n# branch.upstream origin/main\n# branch.ab +2 -1\n1 M. N... 100644 100644 100644 a b src/a.rs\n1 MM N... 100644 100644 100644 a b src/b.rs\n1 .M N... 100644 100644 100644 a b c.rs\n2 R. N... 100644 100644 100644 a b R100 d.rs\te.rs\nu UU N... 1 2 3 4 a b c f.rs\n? new file.txt\n? other\n",
        );
        assert_eq!((i.branch.as_str(), i.upstream), ("main", true));
        assert_eq!((i.ahead, i.behind), (2, 1));
        assert_eq!((i.staged, i.modified), (3, 2));
        assert_eq!((i.untracked, i.conflicts), (2, 1));
        assert!(!i.clean());
        let d = parse("# branch.oid 0123456789abcdef\n# branch.head (detached)\n");
        assert_eq!(d.branch, "@0123456");
        assert!(d.clean() && !d.upstream);
    }

    #[test]
    fn a_real_repository_is_read_and_other_folders_are_not() {
        let dir = std::env::temp_dir().join(format!("thinkingcode-git-{}", crate::model::new_id()));
        std::fs::create_dir_all(dir.join("plain")).unwrap();
        let repo = dir.join("demo");
        std::fs::create_dir_all(&repo).unwrap();
        run(&repo, &["init", "-q", "-b", "trunk"]).unwrap();
        std::fs::write(repo.join("a.txt"), "x").unwrap();
        let i = read(&repo).unwrap();
        assert_eq!((i.repo.as_str(), i.branch.as_str()), ("demo", "trunk"));
        assert_eq!(i.untracked, 1);
        assert_eq!(read(&dir.join("plain")), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
