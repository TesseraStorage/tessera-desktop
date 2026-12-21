//! Ignore rules matching the Tessera CLI folder-sync defaults.

use std::fs;
use std::path::Path;

#[derive(Debug, Clone)]
struct Rule {
    pattern: String,
    negate: bool,
    dir_only: bool,
    anchored: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Ignore {
    rules: Vec<Rule>,
}

const DEFAULTS: &[&str] = &[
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
    "*.swx",
    "*~",
    ".git/",
    ".svn/",
    ".hg/",
    "node_modules/",
    ".tesseraignore",
    ".tessera-trash/",
    ".tessera-versions/",
    ".tessera-thumbs/",
    ".tessera-folders/",
    ".tessera-trash-local/",
];

impl Ignore {
    pub fn new(local_root: &Path, extra: &[String]) -> Self {
        let mut ig = Self::default();
        for p in DEFAULTS {
            ig.add(p);
        }
        if let Ok(text) = fs::read_to_string(local_root.join(".tesseraignore")) {
            for line in text.lines() {
                ig.add(line);
            }
        }
        for p in extra {
            ig.add(p);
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
        let mut pattern = line.trim_end_matches('/').to_string();
        if let Some(rest) = pattern.strip_prefix('/') {
            pattern = rest.to_string();
        }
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
        let mut ignored = false;
        for rule in &self.rules {
            if rule_matches(rule, rel, is_dir) {
                ignored = !rule.negate;
            }
        }
        ignored
    }
}

fn rule_matches(rule: &Rule, rel: &str, is_dir: bool) -> bool {
    if rule.anchored {
        if glob_match(&rule.pattern, rel)
            && (!rule.dir_only || is_dir || rel.len() > rule.pattern.len())
        {
            return true;
        }
        let parts: Vec<&str> = rel.split('/').collect();
        for i in 1..parts.len() {
            if glob_match(&rule.pattern, &parts[..i].join("/")) {
                return true;
            }
        }
        return false;
    }
    let parts: Vec<&str> = rel.split('/').collect();
    for (i, seg) in parts.iter().enumerate() {
        if !glob_match(&rule.pattern, seg) {
            continue;
        }
        if !rule.dir_only || is_dir || i < parts.len() - 1 {
            return true;
        }
    }
    false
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
