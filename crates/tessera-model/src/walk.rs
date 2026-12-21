//! Local folder walk used by uploads. Folder sync uses the same ignore names
//! so junk files never enter the transfer engine.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
struct Rule {
    pattern: String,
    negate: bool,
    dir_only: bool,
    anchored: bool,
}

#[derive(Debug, Clone)]
pub struct Ignore {
    rules: Vec<Rule>,
}

impl Ignore {
    pub fn defaults() -> Self {
        let mut ig = Self { rules: Vec::new() };
        for pattern in [
            ".DS_Store",
            "._*",
            ".Spotlight-V100",
            ".Trashes",
            ".fseventsd",
            "Thumbs.db",
            "desktop.ini",
            "$RECYCLE.BIN/",
            "System Volume Information/",
            ".tessera-tmp-*",
            "*.tessera-part",
            "*.swp",
            "*~",
            ".git/",
            ".svn/",
            ".hg/",
            "node_modules/",
            ".tesseraignore",
        ] {
            ig.add(pattern);
        }
        ig
    }

    pub fn with_file(root: &Path) -> Self {
        let mut ig = Self::defaults();
        if let Ok(text) = fs::read_to_string(root.join(".tesseraignore")) {
            for line in text.lines() {
                ig.add(line);
            }
        }
        ig
    }

    fn add(&mut self, line: &str) {
        let mut line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return;
        }
        let mut negate = false;
        if let Some(rest) = line.strip_prefix('!') {
            negate = true;
            line = rest;
        }
        let dir_only = line.ends_with('/');
        let pattern = line.trim_matches('/').to_string();
        if pattern.is_empty() {
            return;
        }
        self.rules.push(Rule {
            anchored: pattern.contains('/'),
            pattern,
            negate,
            dir_only,
        });
    }

    pub fn ignored(&self, rel: &str, is_dir: bool) -> bool {
        let rel = rel.trim_matches('/');
        let mut ignored = false;
        for rule in &self.rules {
            if rule.dir_only && !is_dir {
                continue;
            }
            if rule_matches(rule, rel, is_dir) {
                ignored = !rule.negate;
            }
        }
        ignored
    }
}

fn rule_matches(rule: &Rule, rel: &str, is_dir: bool) -> bool {
    if rule.anchored {
        return glob_match(&rule.pattern, rel);
    }
    let name = rel.rsplit('/').next().unwrap_or(rel);
    if glob_match(&rule.pattern, name) {
        return true;
    }
    // A directory rule also matches everything under it.
    if is_dir || rel.contains('/') {
        for parent in ancestors(rel) {
            if glob_match(&rule.pattern, parent) {
                return true;
            }
        }
    }
    false
}

fn ancestors(rel: &str) -> impl Iterator<Item = &str> {
    let mut rest = rel;
    std::iter::from_fn(move || {
        let (head, tail) = rest.split_once('/')?;
        rest = tail;
        Some(head)
    })
}

fn glob_match(pattern: &str, text: &str) -> bool {
    glob_rec(pattern.as_bytes(), text.as_bytes())
}

fn glob_rec(pattern: &[u8], text: &[u8]) -> bool {
    let mut p = 0;
    let mut t = 0;
    while p < pattern.len() {
        match pattern[p] {
            b'*' => {
                if p + 1 == pattern.len() {
                    return true;
                }
                for i in t..=text.len() {
                    if glob_rec(&pattern[p + 1..], &text[i..]) {
                        return true;
                    }
                }
                return false;
            }
            b'?' => {
                if t >= text.len() || text[t] == b'/' {
                    return false;
                }
                t += 1;
            }
            c => {
                if t >= text.len() || text[t] != c {
                    return false;
                }
                t += 1;
            }
        }
        p += 1;
    }
    t == text.len()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFile {
    pub rel: String,
    pub abs: PathBuf,
    pub size: i64,
}

pub fn walk_files(root: &Path) -> std::io::Result<Vec<LocalFile>> {
    let ignore = Ignore::with_file(root);
    let mut out = Vec::new();
    walk_rec(root, root, &ignore, &mut out)?;
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

fn walk_rec(
    root: &Path,
    dir: &Path,
    ignore: &Ignore,
    out: &mut Vec<LocalFile>,
) -> std::io::Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => return Ok(()),
        Err(err) => return Err(err),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let is_dir = entry.file_type()?.is_dir();
        if ignore.ignored(&rel, is_dir) || rel == ".tesseraignore" {
            continue;
        }
        if is_dir {
            walk_rec(root, &path, ignore, out)?;
        } else if entry.file_type()?.is_file() {
            let size = i64::try_from(entry.metadata()?.len()).unwrap_or(i64::MAX);
            out.push(LocalFile {
                rel,
                abs: path,
                size,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn skips_os_junk_and_tesseraignore() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".DS_Store"), b"x").unwrap();
        fs::write(dir.path().join("keep.txt"), b"hi").unwrap();
        fs::write(dir.path().join(".tesseraignore"), b"*.log\n!keep.log\n").unwrap();
        fs::write(dir.path().join("skip.log"), b"no").unwrap();
        fs::write(dir.path().join("keep.log"), b"yes").unwrap();
        fs::create_dir(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join(".git/config"), b"x").unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/b.txt"), b"b").unwrap();
        let files = walk_files(dir.path()).unwrap();
        let rels: Vec<_> = files.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(rels, ["keep.log", "keep.txt", "sub/b.txt"]);
    }
}
