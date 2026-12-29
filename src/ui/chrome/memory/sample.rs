//! One synchronous sample of this Desktop's process tree. No persistent state.

#[cfg(target_os = "linux")]
use {
    rustix::fs::{self, Dir, Mode, OFlags},
    std::{
        collections::HashSet, ffi::OsStr, fs::File, io::Read, os::fd::OwnedFd,
        os::unix::ffi::OsStrExt, path::Path,
    },
};

#[derive(Debug, Clone)]
pub(super) struct Snapshot {
    pub total_kib: u64,
    pub commands_kib: u64,
    pub swap_kib: u64,
    pub partial: bool,
    pub rows: Vec<Row>,
}

impl Snapshot {
    pub fn proteus_kib(&self) -> u64 {
        self.total_kib - self.commands_kib
    }
}

#[derive(Debug, Clone)]
pub(super) struct Row {
    pub pid: u32,
    /// Nearest subagent Core, including the Core itself. Never inferred from activity.
    pub agent_pid: Option<u32>,
    pub name: String,
    pub group: Group,
    pub pss_kib: u64,
    pub swap_kib: u64,
}

#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub(super) enum Group {
    Desktop,
    Core,
    Subagent,
    Module,
    Extension,
    Command,
    Tool,
}

pub(super) fn collect() -> Option<Snapshot> {
    #[cfg(target_os = "linux")]
    {
        Tree::sample(Path::new("/proc"), std::process::id())
    }
    #[cfg(not(target_os = "linux"))]
    None
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq)]
enum Scope {
    Desktop,
    Core,
    Subagent(u32),
    Command,
}

#[cfg(target_os = "linux")]
struct Tree<'a> {
    root: &'a Path,
    seen: HashSet<u32>,
    claims: Vec<u32>,
    buffer: Vec<u8>,
    partial: bool,
    rows: Vec<Row>,
}

#[cfg(target_os = "linux")]
impl<'a> Tree<'a> {
    const DIRECTORY: OFlags = OFlags::DIRECTORY.union(OFlags::CLOEXEC);

    fn sample(root: &'a Path, pid: u32) -> Option<Snapshot> {
        let mut tree = Self {
            root,
            seen: HashSet::new(),
            claims: Vec::new(),
            buffer: Vec::with_capacity(1024),
            partial: false,
            rows: Vec::new(),
        };
        tree.visit(pid, None, Scope::Desktop, 0)?;
        let mut total_kib = 0u64;
        let mut commands_kib = 0;
        let mut swap_kib = 0u64;
        for row in &tree.rows {
            total_kib = total_kib.checked_add(row.pss_kib)?;
            swap_kib = swap_kib.checked_add(row.swap_kib)?;
            if row.group == Group::Command {
                commands_kib += row.pss_kib;
            }
        }
        Some(Snapshot {
            total_kib,
            commands_kib,
            swap_kib,
            partial: tree.partial,
            rows: tree.rows,
        })
    }

    fn visit(
        &mut self,
        pid: u32,
        parent: Option<(u32, &OwnedFd)>,
        scope: Scope,
        depth: u8,
    ) -> Option<()> {
        // Bound both the stack and the number of open ancestor directories.
        if depth > 64 {
            return None;
        }
        let path = if parent.is_none() {
            self.root.join("self")
        } else {
            self.root.join(pid.to_string())
        };
        // A proc directory fd never switches to a new owner of the same PID.
        let dir = fs::open(path, Self::DIRECTORY, Mode::empty()).ok()?;
        let ppid = self.parent_pid(&dir, pid)?;
        if let Some((expected, parent_dir)) = parent {
            if ppid != expected {
                return None;
            }
            // The parent could itself have been replaced since listing its children.
            self.parent_pid(parent_dir, expected)?;
        }
        // Claim the PID only under a verified parent. A stale thread listing
        // may otherwise hide the process when we reach its current owner.
        if !self.seen.insert(pid) {
            return Some(());
        }
        let label = fs::readlinkat(&dir, "exe", Vec::new())
            .ok()
            .and_then(|exe| Self::label(exe.to_bytes(), parent.is_none(), scope != Scope::Desktop));
        let Some((name, mut group)) = label else {
            self.seen.remove(&pid);
            return None;
        };
        let claim_start = self.claims.len();
        self.claims.push(pid);
        // Attribute an entire job to its launcher. Neither process lifetime
        // nor a compiler allowlist can distinguish a build from a service.
        // The native terminal starts its shell directly under Desktop.
        if scope == Scope::Command
            || (depth == 1
                && group == Group::Tool
                && matches!(
                    name.as_str(),
                    "sh" | "bash" | "dash" | "zsh" | "fish" | "ksh" | "nu" | "pwsh"
                ))
        {
            group = Group::Command;
        }
        // Determine the launcher's scope before regrouping the shell module:
        // its own pages belong to its agent, its children are still commands.
        let children = match group {
            Group::Core => Scope::Core,
            Group::Subagent => Scope::Subagent(pid),
            Group::Command => Scope::Command,
            Group::Module if name == "proteus-shell-tool-module" => Scope::Command,
            _ => scope,
        };
        let agent_pid = match (group, scope) {
            (Group::Subagent, _) => Some(pid),
            (Group::Module, Scope::Subagent(owner)) => {
                group = Group::Subagent;
                Some(owner)
            }
            _ => None,
        };
        let checkpoint = self.rows.len();
        let memory = self.read(&dir, "smaps_rollup").and_then(Self::rollup);
        if let Some((pss_kib, swap_kib)) = memory {
            self.rows.push(Row {
                pid,
                agent_pid,
                name,
                group,
                pss_kib,
                swap_kib,
            });
        } else if parent.is_none() {
            return None;
        } else {
            self.partial = true;
        }
        for child in self.children(&dir) {
            let result = self.visit(child, Some((pid, &dir)), children, depth + 1);
            self.partial |= result.is_none();
        }
        // Discard the whole branch if its link to Desktop no longer holds.
        if parent.is_some() && self.parent_pid(&dir, pid) != Some(ppid) {
            self.rows.truncate(checkpoint);
            // Rows alone cannot enumerate the claims: a missing rollup
            // still reserves its PID so that its children are visited once.
            for claimed in self.claims.drain(claim_start..) {
                self.seen.remove(&claimed);
            }
            return None;
        }
        Some(())
    }

    fn read(&mut self, dir: &OwnedFd, path: &str) -> Option<&[u8]> {
        let fd = fs::openat(dir, path, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).ok()?;
        self.buffer.clear();
        File::from(fd).read_to_end(&mut self.buffer).ok()?;
        Some(&self.buffer)
    }

    fn parent_pid(&mut self, dir: &OwnedFd, pid: u32) -> Option<u32> {
        let stat = self.read(dir, "stat")?;
        // comm can contain spaces, ')' and non-UTF-8 bytes. Never display it.
        let end = stat.iter().rposition(|&b| b == b')')?;
        let first = stat.split(|&b| b == b' ').next()?;
        let mut fields = std::str::from_utf8(&stat[end + 1..])
            .ok()?
            .split_ascii_whitespace();
        if std::str::from_utf8(first).ok()?.parse::<u32>().ok()? != pid
            || matches!(fields.next()?, "Z" | "X" | "x")
        {
            return None;
        }
        fields.next()?.parse().ok()
    }

    fn children(&mut self, dir: &OwnedFd) -> Vec<u32> {
        // Linux reports only children forked by the particular thread.
        let mut children = Vec::new();
        let tasks = fs::openat(dir, "task", Self::DIRECTORY, Mode::empty()).and_then(Dir::new);
        let Ok(tasks) = tasks else {
            self.partial = true;
            return children;
        };
        for entry in tasks {
            let Ok(entry) = entry else {
                self.partial = true;
                continue;
            };
            let Ok(tid) = entry.file_name().to_str() else {
                continue;
            };
            if tid.bytes().all(|b| b.is_ascii_digit()) {
                let result = self.thread_children(dir, tid, &mut children);
                self.partial |= result.is_none();
            }
        }
        children
    }

    fn thread_children(&mut self, dir: &OwnedFd, tid: &str, ids: &mut Vec<u32>) -> Option<()> {
        let data = self.read(dir, &format!("task/{tid}/children"))?;
        for id in std::str::from_utf8(data).ok()?.split_ascii_whitespace() {
            ids.push(id.parse().ok()?);
        }
        Some(())
    }

    fn rollup(data: &[u8]) -> Option<(u64, u64)> {
        let (mut pss, mut swap) = (None, None);
        for line in std::str::from_utf8(data).ok()?.lines() {
            let mut fields = line.split_ascii_whitespace();
            let slot = match fields.next() {
                Some("Pss:") => &mut pss,
                Some("SwapPss:") => &mut swap,
                _ => continue,
            };
            if slot.replace(fields.next()?.parse().ok()?).is_some()
                || fields.next()? != "kB"
                || fields.next().is_some()
            {
                return None;
            }
        }
        Some((pss?, swap?))
    }

    fn label(exe: &[u8], desktop: bool, inside_core: bool) -> Option<(String, Group)> {
        let exe = exe.strip_suffix(b" (deleted)").unwrap_or(exe);
        let path = Path::new(OsStr::from_bytes(exe));
        let base = path.file_name()?.to_string_lossy();
        let mut dirs = path.ancestors().skip(1);
        let module = base
            .strip_prefix("proteus-")
            .and_then(|s| s.strip_suffix("-module"));
        let group = match base.as_ref() {
            _ if desktop => Group::Desktop,
            _ if dirs.any(|p| p.ends_with("share/extensions")) => Group::Extension,
            "proteus" if inside_core => Group::Subagent,
            "proteus" => Group::Core,
            _ if module.is_some_and(|id| !id.is_empty()) => Group::Module,
            _ => Group::Tool,
        };
        let name = base
            .chars()
            .take(48)
            .map(|c| match c {
                '-' | '_' | '.' | '+' => c,
                c if c.is_alphanumeric() => c,
                _ => '_',
            })
            .collect();
        Some((name, group))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
