//! Live file changes of project folders — a port of `watch.ts` (Linux behavior), so open
//! editors, the file tree and git state follow what agents, shells and other people do.
//!
//! One watcher per folder, shared by every subscriber: started with the first one, stopped
//! after the last. Events are batched (`BATCH`) per folder. One non-recursive inotify watch
//! per directory, skipping heavy and generated folders (a recursive watch would walk
//! node_modules and can exhaust the inotify limit); new directories are picked up as they
//! appear. `.git` is not walked: changes of HEAD, index and refs are reported as `git`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::{broadcast, mpsc};

use crate::paths;

const BATCH: Duration = Duration::from_millis(150);
/// More changed paths than this in one batch → `overflow` (the client reloads everything).
const MAX_PATHS: usize = 200;
/// Directory watches per folder; past it deeper changes are not reported.
const MAX_DIRS: usize = 4000;
const SKIP: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".venv",
    "venv",
    "__pycache__",
    ".cache",
    ".turbo",
    ".gradle",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    "coverage",
];

/// A batch of changes in one folder.
#[derive(Debug, Clone)]
pub struct Change {
    pub paths: Vec<String>,
    pub git: bool,
    pub overflow: bool,
}

fn is_git_file(rel: &str) -> bool {
    matches!(rel, "HEAD" | "ORIG_HEAD" | "FETCH_HEAD" | "MERGE_HEAD" | "index" | "packed-refs") || rel.starts_with("refs/")
}

type Slot = Arc<Mutex<Option<RecommendedWatcher>>>;

struct Folder {
    tx: broadcast::Sender<Change>,
    subscribers: usize,
    /// Shared with the batching task (it adds watches for new directories).
    watcher: Slot,
}

impl Drop for Folder {
    fn drop(&mut self) {
        // dropping the watcher drops its event sender: the batching task then ends
        self.watcher.lock().expect("watch lock").take();
    }
}

#[derive(Clone, Default)]
pub struct Watches {
    folders: Arc<Mutex<HashMap<PathBuf, Folder>>>,
}

/// An active subscription; dropping it unsubscribes (and stops the watcher after the last).
pub struct Subscription {
    watches: Watches,
    root: PathBuf,
    pub rx: broadcast::Receiver<Change>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let mut folders = self.watches.folders.lock().expect("watch lock");
        if let Some(f) = folders.get_mut(&self.root) {
            f.subscribers -= 1;
            if f.subscribers == 0 {
                folders.remove(&self.root);
            }
        }
    }
}

impl Watches {
    /// Subscribe to changes in a folder (absolute path).
    pub fn subscribe(&self, root: &Path) -> Subscription {
        let mut folders = self.folders.lock().expect("watch lock");
        if !folders.contains_key(root) {
            let (tx, _) = broadcast::channel(256);
            match start(root, tx.clone()) {
                Some(watcher) => {
                    folders.insert(root.to_path_buf(), Folder { tx, subscribers: 0, watcher });
                }
                // nothing can be watched: a subscription that never fires
                None => return Subscription { watches: self.clone(), root: PathBuf::new(), rx: tx.subscribe() },
            }
        }
        let f = folders.get_mut(root).expect("just inserted");
        f.subscribers += 1;
        Subscription { watches: self.clone(), root: root.to_path_buf(), rx: f.tx.subscribe() }
    }

    /// Number of folders being watched (for tests).
    pub fn watched(&self) -> usize {
        self.folders.lock().expect("watch lock").len()
    }
}

enum Raw {
    /// A changed path; `removed`: the event says it is gone (it may be back already).
    Path(PathBuf, bool),
    Git,
}

fn start(root: &Path, tx: broadcast::Sender<Change>) -> Option<Slot> {
    let (raw_tx, raw_rx) = mpsc::unbounded_channel::<Raw>();
    let git_dir = root.join(".git");
    let dirs: Arc<Mutex<HashSet<PathBuf>>> = Arc::default();
    let handler = {
        let git_dir = git_dir.clone();
        move |res: notify::Result<Event>| {
            let Ok(ev) = res else { return };
            // reading a file (open / close without writing) is not a change; reporting it made
            // every client that reloads on change read the file again — an endless loop
            if matches!(ev.kind, notify::EventKind::Access(_)) {
                return;
            }
            // moved away or into place counts as gone: the watch of a folder follows the folder,
            // not its path (`mv src src.old && mv src.new src`)
            let removed = matches!(ev.kind, notify::EventKind::Remove(_) | notify::EventKind::Modify(notify::event::ModifyKind::Name(_)));
            for p in ev.paths {
                let msg = match p.strip_prefix(&git_dir) {
                    Ok(rel) if is_git_file(&paths::to_string(rel)) => Raw::Git,
                    Ok(_) => continue,
                    Err(_) => Raw::Path(p, removed),
                };
                let _ = raw_tx.send(msg);
            }
        }
    };
    let watcher = notify::recommended_watcher(handler).ok()?;
    let slot: Slot = Arc::new(Mutex::new(Some(watcher)));
    // a folder that is not there (yet) is looked for by the batching task
    let armed = arm(root, &dirs, &slot);
    tokio::spawn(batch(root.to_path_buf(), raw_rx, tx, dirs, slot.clone(), armed));
    Some(slot)
}

/// How often a watched folder that is gone is looked for (only while it is gone).
const ROOT_POLL: Duration = Duration::from_secs(1);

/// Watch the folder afresh: every watch it had is dropped, then — if the folder is there — its
/// directories and its `.git` are watched. `false`: the folder is gone.
fn arm(root: &Path, dirs: &Mutex<HashSet<PathBuf>>, watcher: &Slot) -> bool {
    let mut slot = watcher.lock().expect("watch lock");
    // (the last subscriber left: nothing to watch for)
    let Some(w) = slot.as_mut() else { return true };
    let git_dir = root.join(".git");
    let git_dirs = [git_dir.clone(), git_dir.join("refs/heads"), git_dir.join("refs/remotes")];
    let old: Vec<PathBuf> = dirs.lock().expect("watch lock").drain().collect();
    for d in old.iter().chain(&git_dirs) {
        let _ = w.unwatch(d);
    }
    if !root.is_dir() {
        return false;
    }
    add_dirs(w, root, dirs);
    for d in git_dirs {
        if d.is_dir() {
            let _ = w.watch(&d, RecursiveMode::NonRecursive);
        }
    }
    true
}

/// Non-recursive watches on `dir` and its subdirectories (skipping heavy folders).
fn add_dirs(w: &mut RecommendedWatcher, dir: &Path, dirs: &Mutex<HashSet<PathBuf>>) {
    {
        let mut set = dirs.lock().expect("watch lock");
        if set.len() >= MAX_DIRS || set.contains(dir) {
            return;
        }
        if w.watch(dir, RecursiveMode::NonRecursive).is_err() {
            return;
        }
        set.insert(dir.to_path_buf());
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for d in rd.flatten() {
        let name = d.file_name().to_string_lossy().into_owned();
        if d.file_type().is_ok_and(|t| t.is_dir()) && !SKIP.contains(&name.as_str()) {
            add_dirs(w, &dir.join(name), dirs);
        }
    }
}

async fn batch(
    root: PathBuf,
    mut rx: mpsc::UnboundedReceiver<Raw>,
    tx: broadcast::Sender<Change>,
    dirs: Arc<Mutex<HashSet<PathBuf>>>,
    watcher: Slot,
    mut armed: bool,
) {
    loop {
        // while the folder itself is gone it is looked for; else only events wake the task
        let first = if armed {
            match rx.recv().await {
                Some(r) => Some(r),
                None => break,
            }
        } else {
            match tokio::time::timeout(ROOT_POLL, rx.recv()).await {
                Ok(Some(r)) => Some(r),
                Ok(None) => break,
                Err(_) => None,
            }
        };
        let mut set: Vec<String> = vec![];
        let mut seen = HashSet::new();
        let (mut git, mut overflow, mut root_gone) = (false, false, false);
        let mut take = |r: Raw, set: &mut Vec<String>, git: &mut bool, root_gone: &mut bool, overflow: &mut bool| match r {
            Raw::Git => *git = true,
            Raw::Path(p, removed) => {
                let Ok(rel) = p.strip_prefix(&root) else { return };
                let rel = paths::to_string(rel);
                if rel.is_empty() {
                    // the watched folder itself was removed or moved away (`rm -rf project &&
                    // git clone …`): its watches are dead even when the path is there again
                    *root_gone |= removed || !p.exists();
                    return;
                }
                // a folder that went away takes its watches (and their place under MAX_DIRS) with
                // it; `rm -rf x && mkdir x` may already be back by now: then x is watched afresh
                if removed || !p.exists() {
                    let gone: Vec<PathBuf> = dirs.lock().expect("watch lock").iter().filter(|d| d.starts_with(&p)).cloned().collect();
                    if !gone.is_empty() {
                        let mut slot = watcher.lock().expect("watch lock");
                        let mut set = dirs.lock().expect("watch lock");
                        for d in gone {
                            set.remove(&d);
                            if let Some(w) = slot.as_mut() {
                                let _ = w.unwatch(&d);
                            }
                        }
                    }
                }
                // a new directory gets its own watch (unless it is a skipped one)
                let name = paths::basename(&p);
                if p.is_dir() && !SKIP.contains(&name.as_str()) && !dirs.lock().expect("watch lock").contains(&p) {
                    let mut slot = watcher.lock().expect("watch lock");
                    if let Some(w) = slot.as_mut() {
                        add_dirs(w, &p, &dirs);
                    }
                }
                if seen.insert(rel.clone()) {
                    if set.len() >= MAX_PATHS {
                        *overflow = true;
                    } else {
                        set.push(rel);
                    }
                }
            }
        };
        if let Some(first) = first {
            take(first, &mut set, &mut git, &mut root_gone, &mut overflow);
            let deadline = tokio::time::Instant::now() + BATCH;
            while let Ok(Some(r)) = tokio::time::timeout_at(deadline, rx.recv()).await {
                take(r, &mut set, &mut git, &mut root_gone, &mut overflow);
            }
        }
        // gone, or made again after it was gone: everything may have changed, and the folder is
        // watched afresh — now, or once it is there
        if root_gone || !armed {
            let was = armed;
            armed = arm(&root, &dirs, &watcher);
            overflow |= root_gone || (armed && !was);
        }
        if set.is_empty() && !git && !overflow {
            continue;
        }
        let msg = if overflow { Change { paths: vec![], git: true, overflow: true } } else { Change { paths: set, git, overflow: false } };
        let _ = tx.send(msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_watcher_per_folder_stopped_after_the_last_subscriber() {
        let dir = tempfile::tempdir().unwrap();
        let w = Watches::default();
        let mut a = w.subscribe(dir.path());
        let b = w.subscribe(dir.path());
        assert_eq!(w.watched(), 1);
        std::fs::write(dir.path().join("f.txt"), "x").unwrap();
        let change = tokio::time::timeout(Duration::from_secs(5), a.rx.recv()).await.unwrap().unwrap();
        assert_eq!(change.paths, vec!["f.txt"]);
        drop(b);
        assert_eq!(w.watched(), 1);
        drop(a);
        assert_eq!(w.watched(), 0);
    }

    /// The next change whose paths include `want` (others may come first).
    async fn change_with(rx: &mut broadcast::Receiver<Change>, want: &str) -> bool {
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Ok(c) = rx.recv().await {
                if c.paths.iter().any(|p| p == want) {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false)
    }

    #[tokio::test]
    async fn a_folder_deleted_and_made_again_is_watched_again() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("src").join("x");
        std::fs::create_dir_all(&sub).unwrap();
        let w = Watches::default();
        let mut s = w.subscribe(dir.path());
        std::fs::write(sub.join("a.txt"), "1").unwrap();
        assert!(change_with(&mut s.rx, "src/x/a.txt").await, "watched at the start");
        // at once (one batch) and then apart (two batches)
        for pause in [0, 300] {
            std::fs::remove_dir_all(&sub).unwrap();
            tokio::time::sleep(Duration::from_millis(pause)).await;
            std::fs::create_dir(&sub).unwrap();
            tokio::time::sleep(Duration::from_millis(400)).await;
            std::fs::write(sub.join("b.txt"), "2").unwrap();
            assert!(change_with(&mut s.rx, "src/x/b.txt").await, "watched again after a pause of {pause} ms");
        }
    }

    #[tokio::test]
    async fn a_folder_swapped_by_renames_is_watched_under_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let (src, other) = (dir.path().join("src"), dir.path().join("src.new"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let w = Watches::default();
        let mut s = w.subscribe(dir.path());
        // in one go: the old folder moves away, another takes its name
        std::fs::rename(&src, dir.path().join("src.old")).unwrap();
        std::fs::rename(&other, &src).unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        std::fs::write(src.join("b.txt"), "2").unwrap();
        assert!(change_with(&mut s.rx, "src/b.txt").await, "the folder now called src is watched");
        std::fs::write(dir.path().join("src.old").join("c.txt"), "3").unwrap();
        assert!(change_with(&mut s.rx, "src.old/c.txt").await, "the moved folder is watched under its new name");
    }

    #[tokio::test]
    async fn a_watched_folder_deleted_and_made_again_is_watched_again() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("project");
        std::fs::create_dir_all(root.join("src")).unwrap();
        let w = Watches::default();
        let mut s = w.subscribe(&root);
        std::fs::remove_dir_all(&root).unwrap();
        let gone = tokio::time::timeout(Duration::from_secs(5), async {
            while let Ok(c) = s.rx.recv().await {
                if c.overflow {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        assert!(gone, "removed: everything may have changed");
        tokio::time::sleep(Duration::from_millis(300)).await;
        std::fs::create_dir_all(root.join("src")).unwrap();
        // (the folder is looked for once a second)
        tokio::time::sleep(Duration::from_millis(1500)).await;
        std::fs::write(root.join("src").join("new.txt"), "1").unwrap();
        assert!(change_with(&mut s.rx, "src/new.txt").await, "changes in the new folder are reported");
        drop(s);
        assert_eq!(w.watched(), 0);
    }

    #[test]
    fn git_files() {
        assert!(is_git_file("HEAD") && is_git_file("index") && is_git_file("refs/heads/main"));
        assert!(!is_git_file("objects/ab/cd") && !is_git_file("config"));
    }
}
