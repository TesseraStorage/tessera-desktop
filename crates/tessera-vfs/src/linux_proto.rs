//! Portable Linux Drive helpers. Stale-mount detection and helper checks
//! compile on every OS so they can be unit-tested without a FUSE mount.

pub const FUSERMOUNT3_CANDIDATES: [&str; 3] = [
    "fusermount3",
    "/bin/fusermount3",
    "/usr/bin/fusermount3",
];

pub const STALE_UNMOUNT_ARGS: [&str; 2] = ["-u", "-z"];

/// True when `mountinfo` lists `mountpoint` as a fuse mount.
pub fn mountinfo_has_fuse_mount(mountinfo: &str, mountpoint: &str) -> bool {
    let want = mountpoint.trim_end_matches('/');
    mountinfo.lines().any(|line| {
        let Some((_, rest)) = line.split_once(" - ") else {
            return false;
        };
        let fstype = rest.split_whitespace().next().unwrap_or("");
        if !fstype.starts_with("fuse") {
            return false;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        fields.get(4).is_some_and(|found| {
            found.trim_end_matches('/') == want
        })
    })
}

pub fn looks_disconnected(errno: i32) -> bool {
    errno == 107 || errno == 103 || errno == 32
}

pub fn helper_is_fusermount3(name: &str) -> bool {
    let base = name.rsplit('/').next().unwrap_or(name);
    base == "fusermount3"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mountinfo_detects_a_fuse_drive() {
        let info = "\
36 22 0:32 / /home/tessera/Tessera rw,nosuid,nodev - fuse.tessera tessera rw,user_id=1000
";
        assert!(mountinfo_has_fuse_mount(info, "/home/tessera/Tessera"));
        assert!(!mountinfo_has_fuse_mount(info, "/home/tessera/Other"));
    }

    #[test]
    fn disconnected_errnos_are_stale() {
        assert!(looks_disconnected(107));
        assert!(!looks_disconnected(2));
    }

    #[test]
    fn helper_check_requires_fusermount3() {
        assert!(FUSERMOUNT3_CANDIDATES.iter().all(|name| helper_is_fusermount3(name)));
        assert!(!helper_is_fusermount3("fusermount"));
        assert!(!helper_is_fusermount3("/bin/fusermount"));
        assert_eq!(STALE_UNMOUNT_ARGS, ["-u", "-z"]);
    }
}
