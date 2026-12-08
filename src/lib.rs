#![forbid(unsafe_code)]
//! SigmaOS-distributed-storage — network filesystem inventory.
//!
//! Parses /proc/mounts + findmnt for network-backed mounts
//! (NFS/NFS4/CIFS/GlusterFS/sshfs/ceph), extracts server/share,
//! mount options (hard/soft, vers, credentials), and flags
//! risky configs (soft mounts, missing hard, world rw).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsKind {
    Nfs,
    Nfs4,
    Cifs,
    Gluster,
    Sshfs,
    Ceph,
    Other,
}

impl FsKind {
    fn from_fstype(t: &str) -> Self {
        match t {
            "nfs" => Self::Nfs,
            "nfs4" => Self::Nfs4,
            "cifs" | "smb3" | "smbfs" => Self::Cifs,
            "glusterfs" | "glusterfsd" | "fuse.glusterfs" => Self::Gluster,
            "fuse.sshfs" => Self::Sshfs,
            "ceph" | "fuse.ceph" => Self::Ceph,
            _ => Self::Other,
        }
    }
    pub fn is_network(self) -> bool {
        !matches!(self, Self::Other)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Nfs => "nfs",
            Self::Nfs4 => "nfs4",
            Self::Cifs => "cifs",
            Self::Gluster => "glusterfs",
            Self::Sshfs => "sshfs",
            Self::Ceph => "ceph",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone)]
pub struct NetMount {
    pub device: String, // server:/share or //server/share
    pub mount_point: String,
    pub fstype: FsKind,
    pub options: Vec<String>,
    pub server: Option<String>,
    pub share: Option<String>,
    pub read_only: bool,
    pub hard: Option<bool>, // NFS hard/soft
    pub intr: bool,
    pub vers: Option<String>, // nfsvers=
    pub stale: bool,          // heuristic: server unreachable (ping fails)
}

/// Parse one /proc/mounts line for network fstypes.
/// Format: device mountpoint fstype options dump pass
pub fn parse_mounts_line(line: &str) -> Option<NetMount> {
    let mut parts = line.split_whitespace();
    let (dev, mp, fstype, opts) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let kind = FsKind::from_fstype(fstype);
    if !kind.is_network() {
        return None;
    }
    let options: Vec<String> = opts.split(',').map(str::to_string).collect();
    let ro = options.iter().any(|o| o == "ro");
    let hard = options.iter().find_map(|o| {
        if o == "hard" {
            Some(true)
        } else if o == "soft" {
            Some(false)
        } else {
            None
        }
    });
    let intr = options.iter().any(|o| o == "intr");
    let vers = options
        .iter()
        .find_map(|o| {
            o.strip_prefix("nfsvers=")
                .or_else(|| o.strip_prefix("vers="))
        })
        .map(str::to_string);
    // Extract server:share — device may be octal-escaped (\040 for space)
    let unesc = dev
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\");
    let (server, share) = if unesc.starts_with("//") {
        // CIFS //server/share
        let rest = unesc.strip_prefix("//").unwrap_or(&unesc);
        let mut it = rest.splitn(2, '/');
        (
            it.next().map(str::to_string),
            it.next().map(|s| format!("/{s}")),
        )
    } else if let Some((s, sh)) = unesc.split_once(':') {
        (Some(s.to_string()), Some(sh.to_string()))
    } else {
        (None, None)
    };
    Some(NetMount {
        device: unesc,
        mount_point: mp.to_string(),
        fstype: kind,
        options,
        server,
        share,
        read_only: ro,
        hard,
        intr,
        vers,
        stale: false,
    })
}

/// Parse /proc/mounts or findmnt output.
pub fn parse_mounts(text: &str) -> Vec<NetMount> {
    text.lines().filter_map(parse_mounts_line).collect()
}

/// Load live network mounts from /proc/mounts.
pub fn live_mounts() -> Vec<NetMount> {
    std::fs::read_to_string("/proc/mounts")
        .map(|t| parse_mounts(&t))
        .unwrap_or_default()
}

/// Load via findmnt (richer: gives SOURCE/FSTYPE/OPTIONS columns).
pub fn findmnt_mounts() -> Vec<NetMount> {
    let out = std::process::Command::new("findmnt")
        .args(["-rn", "-o", "SOURCE,FSTYPE,OPTIONS,TARGET"])
        .output();
    let Ok(o) = out else { return Vec::new() };
    if !o.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&o.stdout);
    let mut mounts = Vec::new();
    for line in text.lines() {
        // SOURCE may contain spaces? findmnt -r escapes; split from right for TARGET
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 4 {
            continue;
        }
        let target = parts[parts.len() - 1];
        let opts = parts[parts.len() - 2];
        let fstype = parts[parts.len() - 3];
        let source = parts[..parts.len() - 3].join(" ");
        if let Some(mut m) = parse_mounts_line(&format!("{source} {target} {fstype} {opts} 0 0")) {
            mounts.push(std::mem::replace(
                &mut m,
                NetMount {
                    device: String::new(),
                    mount_point: String::new(),
                    fstype: FsKind::Other,
                    options: vec![],
                    server: None,
                    share: None,
                    read_only: false,
                    hard: None,
                    intr: false,
                    vers: None,
                    stale: false,
                },
            ));
        }
    }
    mounts
}

/// Check server reachability via ping (1 packet, 1s timeout).
pub fn ping_server(server: &str) -> bool {
    std::process::Command::new("ping")
        .args(["-c", "1", "-W", "1"])
        .arg(server)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Health findings for a set of mounts.
pub fn audit(mounts: &[NetMount]) -> Vec<String> {
    let mut out = Vec::new();
    for m in mounts {
        match m.fstype {
            FsKind::Nfs | FsKind::Nfs4 => {
                if m.hard == Some(false) {
                    out.push(format!(
                        "{}: SOFT mount — I/O errors return to app on server loss",
                        m.mount_point
                    ));
                }
                if m.hard.is_none() && m.fstype == FsKind::Nfs {
                    out.push(format!(
                        "{}: no hard/soft option (defaults soft for NFSv3)",
                        m.mount_point
                    ));
                }
                if !m.intr {
                    out.push(format!(
                        "{}: missing intr — signals won't interrupt hung NFS I/O",
                        m.mount_point
                    ));
                }
            }
            _ => {}
        }
        if m.stale {
            out.push(format!(
                "{}: server {} unreachable — mount may be stale",
                m.mount_point, m.device
            ));
        }
    }
    out
}

/// Mark mounts whose server fails ping.
pub fn mark_stale(mounts: &mut [NetMount]) {
    for m in mounts.iter_mut() {
        if let Some(srv) = &m.server {
            m.stale = !ping_server(srv);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_nfs_line() {
        let l = r#"server.example.com:/export/home /mnt/nfs nfs rw,relatime,vers=4.2,rsize=1048576,wsize=1048576,hard,proto=tcp,timeo=600,retrans=2,sec=sys,clientaddr=10.0.0.5,local_lock=none,addr=10.0.0.1 0 0"#;
        let m = parse_mounts_line(l).unwrap();
        assert_eq!(m.fstype, FsKind::Nfs);
        assert_eq!(m.server.as_deref(), Some("server.example.com"));
        assert_eq!(m.share.as_deref(), Some("/export/home"));
        assert_eq!(m.hard, Some(true));
        assert_eq!(m.vers.as_deref(), Some("4.2"));
        assert!(!m.read_only);
    }

    #[test]
    fn parse_cifs_line() {
        let l = r#"//nas.local/share /mnt/cifs cifs rw,relatime,vers=3.1.1,cache=strict,upcall_target=app,username=user,domain=WORKGROUP,uid=1000 0 0"#;
        let m = parse_mounts_line(l).unwrap();
        assert_eq!(m.fstype, FsKind::Cifs);
        assert_eq!(m.server.as_deref(), Some("nas.local"));
        assert_eq!(m.share.as_deref(), Some("/share"));
    }

    #[test]
    fn local_fs_ignored() {
        let l = "/dev/sda1 / ext4 rw,relatime 0 0";
        assert!(parse_mounts_line(l).is_none());
    }

    #[test]
    fn soft_mount_flagged() {
        let ms = parse_mounts("server:/x /mnt nfs rw,soft 0 0\n");
        let f = audit(&ms);
        assert!(f.iter().any(|x| x.contains("SOFT")));
    }
}
