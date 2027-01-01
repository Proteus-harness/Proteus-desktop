//! Non-interactive system git over a private blobless clone. A refresh
//! downloads the tree and only the files that list the entries; the files
//! of an entry come on demand, when it is opened or installed. Repository
//! refresh never touches a user's working copy.

use std::{
    collections::{BTreeMap, HashMap},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{
    Source,
    schema::{self, Catalog, INDEX},
};

mod source_export;
pub use source_export::export_source;
pub(super) use source_export::read_source_file;

const TIMEOUT: Duration = Duration::from_secs(90);
/// The file that lists a repository without the index.
const SKILL: &str = "SKILL.md";

/// The commit the checkout shows and the git tree id of every folder in it,
/// which versions the folders without downloading them.
#[derive(Default, Deserialize, Serialize)]
struct State {
    commit: String,
    trees: BTreeMap<String, String>,
}

/// One object of `git ls-tree`.
struct Item {
    mode: String,
    kind: String,
    oid: String,
    path: String,
}

fn run(args: &[&str], dir: &Path, input: Option<&[u8]>) -> Result<Vec<u8>> {
    let out = dir.join(format!(".git-result-{}", uuid::Uuid::new_v4()));
    let result = run_to_file(args, dir, input, &out).and_then(|()| Ok(std::fs::read(&out)?));
    let _ = std::fs::remove_file(out);
    result
}

/// Commands whose output can be consumed from disk need not retain
/// their complete stdout in the client process.
fn run_to_file(args: &[&str], dir: &Path, input: Option<&[u8]>, out: &Path) -> Result<()> {
    with_git(
        args,
        dir,
        input,
        std::fs::File::create(out)?.into(),
        |child, log| wait_git(child, args, log),
    )
}

/// Read a validated batch directly into its final staging files. A scoped
/// reader drains stdout while the owner enforces the normal child deadline.
fn read_git<T: Send>(
    args: &[&str],
    dir: &Path,
    input: &[u8],
    read: impl FnOnce(ChildStdout) -> Result<T> + Send,
) -> Result<T> {
    with_git(args, dir, Some(input), Stdio::piped(), |child, log| {
        let stdout = child.stdout.take().expect("piped git stdout");
        std::thread::scope(|scope| {
            let reader = std::thread::Builder::new().spawn_scoped(scope, move || read(stdout))?;
            let status = wait_git(child, args, log);
            let output = reader
                .join()
                .map_err(|_| anyhow::anyhow!("Чтение Git-объектов прервано"))?;
            match (status, output) {
                (Ok(()), output) => output,
                (Err(error), Ok(_)) => Err(error),
                (Err(error), Err(output)) => Err(output.context(error)),
            }
        })
    })
}

fn with_git<T>(
    args: &[&str],
    dir: &Path,
    input: Option<&[u8]>,
    stdout: Stdio,
    work: impl FnOnce(&mut Child, &Path) -> Result<T>,
) -> Result<T> {
    // Files keep stderr and the batch feed independent of stdout pressure.
    let name = uuid::Uuid::new_v4();
    let (log, feed) = (
        dir.join(format!(".git-output-{name}")),
        dir.join(format!(".git-stdin-{name}")),
    );
    let result = (|| {
        let stdin = match input {
            Some(input) => {
                std::fs::write(&feed, input)?;
                Stdio::from(std::fs::File::open(&feed)?)
            }
            None => Stdio::null(),
        };
        let mut command = Command::new("git");
        crate::owned_child::configure(&mut command);
        let mut child = command
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "")
            .env("SSH_ASKPASS", "")
            .env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes -oConnectTimeout=15")
            // Paths are entry folders and files, never patterns.
            .env("GIT_LITERAL_PATHSPECS", "1")
            // Missing files are fetched in one request, never one by one.
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "http.lowSpeedLimit")
            .env("GIT_CONFIG_VALUE_0", "1000")
            .env("GIT_CONFIG_KEY_1", "http.lowSpeedTime")
            .env("GIT_CONFIG_VALUE_1", "30")
            .stdin(stdin)
            .stdout(stdout)
            .stderr(std::fs::File::create(&log)?)
            .spawn()
            .context("Не удалось запустить git")?;
        let result = work(&mut child, &log);
        if !matches!(child.try_wait(), Ok(Some(_))) {
            stop_git(&mut child);
        }
        result
    })();
    for file in [log, feed] {
        let _ = std::fs::remove_file(file);
    }
    result
}

fn stop_git(child: &mut Child) {
    // SAFETY: the group is the one this child leads.
    unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
    let _ = child.wait();
}

fn wait_git(child: &mut Child, args: &[&str], log: &Path) -> Result<()> {
    let start = Instant::now();
    let poll_interval = Duration::from_millis(40);
    let quick_local_read = matches!(
        args,
        [
            "--git-dir",
            _,
            "cat-file",
            "-t" | "--batch-check" | "--batch",
            ..
        ] | ["--git-dir", _, "ls-tree", "-r", "-z", ..]
    );
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => {
                let text = std::fs::read_to_string(log).unwrap_or_default();
                bail!("git: {}", text.trim());
            }
            Ok(None) => {}
            Err(error) => {
                stop_git(child);
                return Err(error.into());
            }
        }
        let elapsed = start.elapsed();
        if elapsed >= TIMEOUT {
            stop_git(child);
            bail!("git: превышено время ожидания (90 с)");
        }
        // These commands cannot lazily fetch. Check short local reads
        // sooner, without increasing the sustained polling cadence.
        let delay = if quick_local_read && elapsed < poll_interval {
            Duration::from_millis(4).min(poll_interval - elapsed)
        } else {
            poll_interval
        };
        std::thread::sleep(delay);
    }
}

pub(super) fn valid_revision(revision: &str) -> bool {
    matches!(revision.len(), 40 | 64) && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn validate(source: &Source) -> Result<()> {
    ensure!(
        !source.url.trim().is_empty() && !source.url.starts_with('-'),
        "Укажите URL репозитория"
    );
    if let Some(branch) = &source.branch {
        ensure!(
            !branch.is_empty()
                && !branch.starts_with('-')
                && !branch.chars().any(char::is_whitespace),
            "Неверная ветка"
        );
    }
    Ok(())
}

/// Reads an existing checkout without contacting its origin.
pub fn cached(cache: &Path, source: &Source) -> Result<Catalog> {
    let state = read_state(cache, source)?;
    let mut catalog = schema::read(&cache.join(source.key()), &source.name(), &state.trees)?;
    catalog.revision = Some(state.commit);
    Ok(catalog)
}

pub fn refresh(cache: &Path, source: &Source) -> Result<Catalog> {
    let lock = lock(source)?;
    let _guard = lock
        .lock()
        .map_err(|_| anyhow::anyhow!("Предыдущее обновление каталога прервано"))?;
    validate(source)?;
    std::fs::create_dir_all(cache)?;
    let repo = repo_path(cache, source);
    let repo_text = repo.to_str().context("Путь к кэшу не в UTF-8")?;
    if !repo.exists() {
        let mut args = vec!["clone", "--bare", "--depth=1", "--filter=blob:none"];
        if let Some(branch) = &source.branch {
            args.extend(["--branch", branch.as_str()]);
        }
        args.extend(["--", source.url.as_str(), repo_text]);
        if let Err(error) = run(&args, cache, None) {
            let _ = std::fs::remove_dir_all(&repo);
            return Err(error);
        }
    }
    let reference = source.branch.as_deref().unwrap_or("HEAD");
    // A partial clone fetches with the filter it was cloned with.
    run(
        &[
            "--git-dir",
            repo_text,
            "fetch",
            "--depth=1",
            "origin",
            reference,
        ],
        cache,
        None,
    )?;
    let commit = text(run(
        &["--git-dir", repo_text, "rev-parse", "FETCH_HEAD^{commit}"],
        cache,
        None,
    )?)?;
    let root = text(run(
        &[
            "--git-dir",
            repo_text,
            "rev-parse",
            &format!("{commit}^{{tree}}"),
        ],
        cache,
        None,
    )?)?;
    let items = list(repo_text, &commit, &[], true, cache)?;
    let mut trees = BTreeMap::from([(String::new(), root)]);
    trees.extend(
        items
            .iter()
            .filter(|item| item.kind == "tree")
            .map(|item| (item.path.clone(), item.oid.clone())),
    );
    let indexed = items.iter().any(|item| item.path == INDEX);
    let listing = items
        .iter()
        .filter(|item| {
            item.kind == "blob"
                && if indexed {
                    item.path == INDEX
                } else {
                    item.path == SKILL || item.path.ends_with(&format!("/{SKILL}"))
                }
        })
        .collect::<Vec<_>>();
    let temporary = cache.join(format!(".checkout-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&temporary)?;
    let result = (|| {
        // Every folder exists, so entries resolve before their files arrive;
        // repository metadata folders are never part of the checkout.
        for path in trees
            .keys()
            .filter(|path| !path.is_empty() && schema::relative(Path::new(path.as_str())).is_ok())
        {
            std::fs::create_dir_all(temporary.join(path))?;
        }
        checkout(repo_text, &commit, &listing, &temporary, cache)?;
        schema::validate_publish(&temporary, &source.name(), &trees)?;
        crate::packages::publish(&temporary, &cache.join(source.key()), true)?;
        let state = State { commit, trees };
        std::fs::write(state_path(cache, source), serde_json::to_vec(&state)?)?;
        cached(cache, source)
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&temporary);
    }
    result
}

/// Brings files of the checkout from the origin and runs `work` with them
/// in place: each path is a file or a whole folder, missing ones are left
/// out. A refresh waits until `work` is done.
pub fn with_files<T>(
    cache: &Path,
    source: &Source,
    revision: Option<&str>,
    paths: &[PathBuf],
    work: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let lock = lock(source)?;
    let _guard = lock
        .lock()
        .map_err(|_| anyhow::anyhow!("Предыдущее обновление каталога прервано"))?;
    let state = read_state(cache, source)?;
    anyhow::ensure!(
        revision == Some(state.commit.as_str()),
        "Каталог обновился в другом окне; обновите список и выберите пакет заново"
    );
    let repo = repo_path(cache, source);
    let repo_text = repo.to_str().context("Путь к кэшу не в UTF-8")?;
    let mut paths = paths
        .iter()
        .map(|path| {
            schema::relative(path)?;
            Ok(path
                .components()
                .filter(|part| !matches!(part, std::path::Component::CurDir))
                .collect::<PathBuf>())
        })
        .collect::<Result<Vec<_>>>()?;
    // The repository root is all of it.
    if paths.iter().any(|path| path.as_os_str().is_empty()) {
        paths.clear();
    }
    let paths = paths
        .iter()
        .map(|path| path.to_str().context("Путь не в UTF-8"))
        .collect::<Result<Vec<_>>>()?;
    let items = list(repo_text, &state.commit, &paths, false, cache)?;
    let files = items
        .iter()
        .filter(|item| item.kind == "blob")
        .collect::<Vec<_>>();
    checkout(
        repo_text,
        &state.commit,
        &files,
        &cache.join(source.key()),
        cache,
    )?;
    work()
}

fn lock(source: &Source) -> Result<Arc<Mutex<()>>> {
    // Sources download side by side; one source's checkout and git index
    // take a single writer, even one left by a closed settings screen.
    static LOCKS: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> =
        LazyLock::new(Default::default);
    Ok(LOCKS
        .lock()
        .map_err(|_| anyhow::anyhow!("Предыдущее обновление каталога прервано"))?
        .entry(source.key())
        .or_default()
        .clone())
}

fn repo_path(cache: &Path, source: &Source) -> PathBuf {
    cache.join(format!(".git-{}", source.key()))
}

fn state_path(cache: &Path, source: &Source) -> PathBuf {
    cache.join(format!(".state-{}.json", source.key()))
}

fn read_state(cache: &Path, source: &Source) -> Result<State> {
    let text = std::fs::read(state_path(cache, source)).context("Каталог ещё не скачан")?;
    serde_json::from_slice(&text).context("Повреждён кэш каталога")
}

fn text(output: Vec<u8>) -> Result<String> {
    Ok(String::from_utf8(output)
        .context("git вернул не UTF-8")?
        .trim()
        .to_owned())
}

/// Objects under `paths` of the commit, or all of them; `trees` adds folders.
fn list(repo: &str, commit: &str, paths: &[&str], trees: bool, dir: &Path) -> Result<Vec<Item>> {
    let mut args = vec!["--git-dir", repo, "ls-tree", "-r", "-z"];
    if trees {
        args.push("-t");
    }
    args.extend(["--", commit]);
    args.extend(paths);
    let out = dir.join(format!(".git-result-{}", uuid::Uuid::new_v4()));
    let result = run_to_file(&args, dir, None, &out)
        .and_then(|()| list_records(BufReader::new(std::fs::File::open(&out)?)));
    let _ = std::fs::remove_file(out);
    result
}

fn list_record(record: &str) -> Result<Item> {
    let (meta, path) = record.split_once('\t').context("Неверный вывод git")?;
    let mut meta = meta.split(' ');
    let (mode, kind, oid) = (meta.next(), meta.next(), meta.next());
    Ok(Item {
        mode: mode.context("Неверный вывод git")?.to_owned(),
        kind: kind.context("Неверный вывод git")?.to_owned(),
        oid: oid.context("Неверный вывод git")?.to_owned(),
        path: path.to_owned(),
    })
}

/// Parse one NUL-delimited record at a time out of Git's captured stdout.
/// The original reader validated UTF-8 over the entire stream before it
/// reported a malformed record. Preserve that precedence, and continue
/// reading even after a parse error so an I/O error still takes priority.
fn list_records(mut input: impl BufRead) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    let mut buffer = Vec::new();
    let mut offset = 0;
    let mut parse_error = None;
    let mut utf8_error = None;
    loop {
        buffer.clear();
        if input.read_until(0, &mut buffer)? == 0 {
            break;
        }
        if utf8_error.is_none() {
            match std::str::from_utf8(&buffer) {
                Ok(record) if parse_error.is_none() => {
                    let record = record.strip_suffix('\0').unwrap_or(record);
                    if !record.is_empty() {
                        match list_record(record) {
                            Ok(item) => items.push(item),
                            Err(error) => {
                                parse_error = Some(error);
                                items = Vec::new();
                            }
                        }
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    // Utf8Error's index is relative to this record. Report
                    // the same absolute byte index as the old full reader.
                    let index = offset + error.valid_up_to();
                    let cause = match error.error_len() {
                        Some(len) => anyhow::anyhow!("invalid utf-8 sequence of {len} bytes from index {index}"),
                        None => anyhow::anyhow!("incomplete utf-8 byte sequence from index {index}"),
                    };
                    utf8_error = Some(cause.context("git вернул не UTF-8 путь"));
                    items = Vec::new();
                }
            }
        }
        offset += buffer.len();
    }
    match utf8_error.or(parse_error) {
        Some(error) => Err(error),
        None => Ok(items),
    }
}

/// Writes `files` of the commit into `worktree`, fetching the missing ones
/// in one request first.
fn checkout(repo: &str, commit: &str, files: &[&Item], worktree: &Path, dir: &Path) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    fetch_files(repo, &file_oids(files.iter().copied()), dir)?;
    let worktree = worktree.to_str().context("Путь к кэшу не в UTF-8")?;
    let paths = files
        .iter()
        .flat_map(|item| [item.path.as_bytes(), b"\0"])
        .flatten()
        .copied()
        .collect::<Vec<_>>();
    // The index belongs exclusively to this source's private bare repo.
    run(
        &[
            "--git-dir",
            repo,
            "--work-tree",
            worktree,
            "checkout",
            "--force",
            commit,
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ],
        dir,
        Some(&paths),
    )?;
    Ok(())
}

fn file_oids<'a>(files: impl IntoIterator<Item = &'a Item>) -> String {
    let mut input = String::new();
    for item in files {
        input.push_str(&item.oid);
        input.push('\n');
    }
    input
}

fn check_files(repo: &str, oids: &str, dir: &Path) -> Result<Vec<u8>> {
    run(
        &["--git-dir", repo, "cat-file", "--batch-check"],
        dir,
        Some(oids.as_bytes()),
    )
}

// The caller can reuse the metadata only when no objects needed fetching.
fn fetch_files(repo: &str, oids: &str, dir: &Path) -> Result<Option<Vec<u8>>> {
    let present = check_files(repo, oids, dir)?;
    let missing = String::from_utf8_lossy(&present)
        .lines()
        .filter_map(|line| line.strip_suffix(" missing"))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        let mut args = vec![
            "--git-dir",
            repo,
            "-c",
            "fetch.negotiationAlgorithm=noop",
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--recurse-submodules=no",
            "origin",
        ];
        args.extend(missing.iter().map(String::as_str));
        run(&args, dir, None)?;
        return Ok(None);
    }
    Ok(Some(present))
}


#[cfg(test)]
mod ls_tree_record_tests {
    use super::*;

    #[test]
    fn list_records_preserves_paths_order_and_error_precedence() {
        use std::io::Cursor;

        let mut input = b"100644 blob abc\tfirst\0\0".to_vec();
        input.extend_from_slice("040000 tree def\tпапка\tline\nend\0".as_bytes());
        input.extend_from_slice(b"100644 blob xyz\tundelimited");
        for capacity in [1, 3, 16, 8192] {
            let items = list_records(BufReader::with_capacity(capacity, Cursor::new(&input))).unwrap();
            let rows: Vec<_> = items.iter().map(|item|
                (item.mode.as_str(), item.kind.as_str(), item.oid.as_str(), item.path.as_str())).collect();
            assert_eq!(rows, [
                ("100644", "blob", "abc", "first"),
                ("040000", "tree", "def", "папка\tline\nend"),
                ("100644", "blob", "xyz", "undelimited"),
            ]);
        }

        let error = |input: &[u8]| list_records(Cursor::new(input)).err().unwrap();
        assert_eq!(error(b"bad\0").to_string(), "Неверный вывод git");
        let input = b"bad\0good blob id\tname\0bad\xff";
        let want = String::from_utf8(input.to_vec()).context("git вернул не UTF-8 путь").unwrap_err();
        assert_eq!(format!("{:#}", error(input)), format!("{want:#}"));
        let input = b"100644 blob abc\tvalid\0bad\xf0\x9f";
        let want = String::from_utf8(input.to_vec()).context("git вернул не UTF-8 путь").unwrap_err();
        assert_eq!(format!("{:#}", error(input)), format!("{want:#}"));
    }

    #[test]
    fn read_errors_still_take_precedence_over_record_errors() {
        use std::io::{self, Read};

        struct Broken<'a>(Option<&'a [u8]>);
        impl Read for Broken<'_> {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                if let Some(bytes) = self.0.take() {
                    out[..bytes.len()].copy_from_slice(bytes);
                    Ok(bytes.len())
                } else {
                    Err(io::Error::other("broken output"))
                }
            }
        }
        for bytes in [b"bad\0".as_slice(), b"bad\xff\0", b"100644 blob abc\tvalid\0"] {
            let error = list_records(BufReader::new(Broken(Some(bytes)))).err().unwrap();
            assert_eq!(error.to_string(), "broken output");
        }
    }
}
