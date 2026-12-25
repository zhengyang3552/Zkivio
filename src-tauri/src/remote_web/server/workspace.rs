//! One subscription per editor socket. Only invalidations cross the wire.
//! The ordinary directory RPC remains authoritative for contents and access.
use super::*;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::sync::{LazyLock, Weak};
use std::time::SystemTime;
use tokio::sync::{watch, Semaphore};

#[derive(Clone, Deserialize)]
pub(super) struct Request {
    pub id: u64,
    workdir: String,
    paths: Vec<String>,
}

impl Request {
    fn directories(&self, app: &AppHandle, developer: bool) -> Option<Vec<PathBuf>> {
        if self.paths.len() > 16 || self.workdir.len() > 4096 {
            return None;
        }
        let args = json!({"workdir": self.workdir});
        let root = PathBuf::from(
            development::checked_workdir(app, "dock_fs_list", &args, developer).ok()?,
        );
        let mut dirs = vec![root.clone()];
        for path in &self.paths {
            if path.len() > 4096
                || path.contains([':', '\\'])
                || path.split('/').any(|s| matches!(s, "" | "." | ".."))
            {
                return None;
            }
            let dir = root.join(path);
            // Work only with physical children, including on junction-capable hosts.
            if dir.canonicalize().ok()? != dir || !dir.is_dir() {
                return None;
            }
            dirs.push(dir);
        }
        dirs.sort();
        dirs.dedup();
        Some(dirs)
    }
}

// A native backend (notably Windows after a buffer overflow) can silently
// lose events. Check timestamps on the existing authorization sweep, without
// walking the tree or sending unchanged directory listings over the network.
fn modified(dirs: &[PathBuf]) -> Option<Vec<SystemTime>> {
    dirs.iter()
        .map(|dir| dir.metadata().ok()?.modified().ok())
        .collect()
}

struct NativeWatch {
    _handle: RecommendedWatcher,
    invalidated: watch::Receiver<bool>,
}

// Different clients can share an identical physical watch, never an authorization.
type Pool = parking_lot::Mutex<HashMap<Vec<PathBuf>, Weak<NativeWatch>>>;
static WATCHES: LazyLock<Pool> = LazyLock::new(Pool::default);
static OPENING: Semaphore = Semaphore::const_new(4);

fn open(dirs: &[PathBuf]) -> Option<Arc<NativeWatch>> {
    let mut pool = WATCHES.lock();
    pool.retain(|_, weak| weak.strong_count() != 0);
    if let Some(shared) = pool.get(dirs).and_then(Weak::upgrade) {
        if !*shared.invalidated.borrow() {
            return Some(shared);
        }
    }
    if pool.len() >= 32 {
        return None;
    }
    let (tx, invalidated) = watch::channel(false);
    let roots = dirs.to_vec();
    let mut handle = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        // The boolean is sticky. Once coverage is lost everyone falls back.
        let failed = match event {
            Ok(event) if matches!(event.kind, EventKind::Access(_)) => return,
            Ok(event) => {
                event.need_rescan() || event.paths.iter().any(|p| roots.contains(p) && !p.is_dir())
            }
            Err(_) => true,
        };
        tx.send_modify(|lost| *lost |= failed);
    })
    .ok()?;
    for dir in dirs {
        handle.watch(dir, RecursiveMode::NonRecursive).ok()?;
    }
    let native = Arc::new(NativeWatch {
        _handle: handle,
        invalidated,
    });
    pool.insert(dirs.to_vec(), Arc::downgrade(&native));
    Some(native)
}

pub(super) fn subscribe(
    app: AppHandle,
    developer: bool,
    request: Request,
) -> mpsc::Receiver<Value> {
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        let id = request.id;
        let message = |state: &str| json!({"type":"workspace_activity", "id":id, "state":state});
        let run = async {
            let permit = OPENING.try_acquire().ok()?;
            let (app, request, dirs, mut timestamps, native) =
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    let dirs = request.directories(&app, developer)?;
                    let native = open(&dirs)?;
                    let timestamps = modified(&dirs)?;
                    Some((app, request, dirs, timestamps, native))
                })
                .await
                .ok()??;
            let mut changes = native.invalidated.clone();
            if *changes.borrow_and_update() {
                return None::<()>;
            }
            tx.send(message("ready")).await.ok()?;
            loop {
                // Coalesce a burst within a fixed window. Recheck quiet roots too,
                // so removing a project does not leave an idle watch authorized.
                let dirty = tokio::select! {
                    changed = changes.changed() => {
                        changed.ok()?;
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        true
                    }
                    _ = tokio::time::sleep(Duration::from_secs(45)) => false,
                };
                if dirty && *changes.borrow_and_update() {
                    return None;
                }
                let app = app.clone();
                let check = request.clone();
                let (current, next) = tokio::task::spawn_blocking(move || {
                    let current = check.directories(&app, developer)?;
                    let next = modified(&current)?;
                    Some((current, next))
                })
                .await
                .ok()??;
                if current != dirs {
                    return None;
                }
                if dirty || next != timestamps {
                    timestamps = next;
                    tx.send(message("changed")).await.ok()?;
                }
            }
        };
        tokio::select! {
            _ = tx.closed() => (),
            _ = run => { let _ = tx.send(message("unavailable")).await; }
        }
    });
    rx
}
