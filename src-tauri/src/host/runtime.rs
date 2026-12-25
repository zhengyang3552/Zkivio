//! One process, one data root. Services are installed once at startup and live
//! as long as the last handle. Listeners are scoped to their subscribing client.
use parking_lot::Mutex;
use serde::Serialize;
use std::{
    any::Any,
    collections::HashMap,
    io,
    path::PathBuf,
    sync::{Arc, OnceLock},
};
use tokio::sync::watch;

#[cfg(feature = "desktop")]
use tauri::{Emitter as _, Listener as _, Manager as _};
#[cfg(feature = "desktop")]
pub use tauri::{Runtime, Wry as DefaultRuntime};
#[cfg(feature = "desktop")]
use tauri_plugin_shell::ShellExt as _;
#[cfg(not(feature = "desktop"))]
pub trait Runtime: Send + Sync + 'static {}
#[cfg(not(feature = "desktop"))]
pub enum DefaultRuntime {}
#[cfg(not(feature = "desktop"))]
impl Runtime for DefaultRuntime {}

pub struct AppHandle<R: Runtime = DefaultRuntime>(Inner<R>);

enum Inner<R: Runtime> {
    Server(Arc<Host>, std::marker::PhantomData<fn() -> R>),
    #[cfg(feature = "desktop")]
    Desktop(tauri::AppHandle<R>),
}

#[cfg(test)]
fn install_hosts_for_test() {
    crate::host_wiring::install_all_hosts();
}

#[cfg(feature = "desktop")]
impl<R: Runtime> From<tauri::AppHandle<R>> for AppHandle<R> {
    fn from(value: tauri::AppHandle<R>) -> Self {
        #[cfg(test)]
        install_hosts_for_test();
        Self(Inner::Desktop(value))
    }
}

pub struct HostAsset {
    pub bytes: Vec<u8>,
    pub mime_type: String,
}

pub fn is_dev() -> bool {
    #[cfg(feature = "desktop")]
    {
        tauri::is_dev()
    }
    #[cfg(not(feature = "desktop"))]
    {
        cfg!(debug_assertions)
    }
}

pub fn embedded_frontend_asset(relative: &str) -> Result<Option<Vec<u8>>, String> {
    #[cfg(feature = "desktop")]
    {
        // The desktop binary already contains the frontend. Reuse the generated
        // asset provider without creating a Tauri application or an event loop.
        static ASSETS: std::sync::OnceLock<Box<dyn tauri::Assets<tauri::Wry>>> =
            std::sync::OnceLock::new();
        let assets = ASSETS.get_or_init(|| crate::app_context().assets);
        Ok(assets.get(&relative.into()).map(|data| data.into_owned()))
    }
    #[cfg(not(feature = "desktop"))]
    {
        static INDEX: &[(&str, std::ops::Range<usize>, usize)] =
            include!(concat!(env!("OUT_DIR"), "/remote_web_assets.rs"));
        static PACK: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/remote_web_assets.bin"));
        let Ok(index) = INDEX.binary_search_by_key(&relative, |(name, ..)| *name) else {
            return Ok(None);
        };
        let (_, range, size) = &INDEX[index];
        let bytes = zstd::bulk::decompress(&PACK[range.clone()], *size)
            .map_err(|err| format!("decompress embedded asset {relative}: {err}"))?;
        Ok(Some(bytes))
    }
}

pub fn write_clipboard_text(text: String) -> Result<(), String> {
    #[cfg(feature = "desktop")]
    {
        let mut clipboard =
            arboard::Clipboard::new().map_err(|err| format!("Failed to open clipboard: {err}"))?;
        clipboard
            .set_text(text)
            .map_err(|err| format!("Failed to write clipboard: {err}"))
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = text;
        Err("Clipboard is unavailable on headless host".into())
    }
}

impl<R: Runtime> AppHandle<R> {
    pub fn is_desktop(&self) -> bool {
        match &self.0 {
            Inner::Server(..) => false,
            #[cfg(feature = "desktop")]
            Inner::Desktop(_) => true,
        }
    }

    pub fn package_version(&self) -> String {
        match &self.0 {
            Inner::Server(..) => env!("CARGO_PKG_VERSION").to_owned(),
            #[cfg(feature = "desktop")]
            Inner::Desktop(app) => app.package_info().version.to_string(),
        }
    }

    pub fn desktop_asset(&self, relative: &str) -> Option<HostAsset> {
        match &self.0 {
            Inner::Server(..) => {
                let _ = relative;
                None
            }
            #[cfg(feature = "desktop")]
            Inner::Desktop(app) => {
                app.asset_resolver()
                    .get(relative.into())
                    .map(|asset| HostAsset {
                        bytes: asset.bytes,
                        mime_type: asset.mime_type,
                    })
            }
        }
    }

    #[allow(deprecated)]
    pub fn open_local_path(&self, path: &std::path::Path) -> Result<(), String> {
        match &self.0 {
            Inner::Server(..) => {
                let _ = path;
                Err("This operation requires Kivio Desktop".into())
            }
            #[cfg(feature = "desktop")]
            Inner::Desktop(app) => app
                .shell()
                .open(path.display().to_string(), None)
                .map_err(|err| err.to_string()),
        }
    }

    #[allow(deprecated)]
    pub fn open_external_url(&self, url: &str) -> Result<(), String> {
        if !url.starts_with("https://") && !url.starts_with("http://") {
            return Err("Invalid URL".to_string());
        }
        match &self.0 {
            Inner::Server(..) => Err("Opening a browser requires a desktop session".into()),
            #[cfg(feature = "desktop")]
            Inner::Desktop(app) => app
                .shell()
                .open(url.to_string(), None)
                .map_err(|err| err.to_string()),
        }
    }
}

#[cfg(feature = "desktop")]
impl<R: Runtime> AppHandle<R> {
    pub(crate) fn desktop(&self) -> Result<&tauri::AppHandle<R>, String> {
        match &self.0 {
            Inner::Desktop(app) => Ok(app),
            _ => Err("This operation requires Kivio Desktop".into()),
        }
    }
}

#[cfg(feature = "desktop")]
impl<'de, R: Runtime> tauri::ipc::CommandArg<'de, R> for AppHandle<R> {
    fn from_command(
        command: tauri::ipc::CommandItem<'de, R>,
    ) -> Result<Self, tauri::ipc::InvokeError> {
        tauri::AppHandle::from_command(command).map(Into::into)
    }
}

#[cfg(feature = "desktop")]
impl<'r, 'de: 'r, R: Runtime, T: Send + Sync + 'static> tauri::ipc::CommandArg<'de, R>
    for State<'r, T>
{
    fn from_command(
        command: tauri::ipc::CommandItem<'de, R>,
    ) -> Result<Self, tauri::ipc::InvokeError> {
        tauri::State::<T>::from_command(command).map(Into::into)
    }
}

struct Host {
    paths: PathBuf,
    services: Services,
    events: Mutex<Subscriptions>,
    exit: watch::Sender<Option<i32>>,
}

impl<R: Runtime> Clone for AppHandle<R> {
    fn clone(&self) -> Self {
        match &self.0 {
            Inner::Server(host, _) => Self(Inner::Server(host.clone(), std::marker::PhantomData)),
            #[cfg(feature = "desktop")]
            Inner::Desktop(app) => app.clone().into(),
        }
    }
}

impl AppHandle {
    pub(crate) fn new(root: PathBuf) -> Self {
        #[cfg(test)]
        install_hosts_for_test();
        Self(Inner::Server(
            Arc::new(Host {
                paths: root,
                services: Services::default(),
                events: Mutex::default(),
                exit: watch::channel(None).0,
            }),
            std::marker::PhantomData,
        ))
    }

    pub(crate) fn exit(&self, code: i32) {
        match &self.0 {
            Inner::Server(host, _) => {
                host.exit.send_replace(Some(code));
            }
            #[cfg(feature = "desktop")]
            Inner::Desktop(app) => app.exit(code),
        }
    }

    pub(crate) async fn wait_for_exit(&self) -> i32 {
        let mut shutdown = match &self.0 {
            Inner::Server(host, _) => host.exit.subscribe(),
            #[cfg(feature = "desktop")]
            Inner::Desktop(_) => unreachable!("desktop exits through its event loop"),
        };
        let code = shutdown
            .wait_for(Option::is_some)
            .await
            .expect("host still active");
        code.unwrap()
    }
}

pub struct Paths<'a, R: Runtime> {
    app: &'a AppHandle<R>,
}
impl<R: Runtime> Paths<'_, R> {
    pub fn home_dir(&self) -> io::Result<PathBuf> {
        #[cfg(feature = "desktop")]
        if let Ok(app) = self.app.desktop() {
            return app.path().home_dir().map_err(io::Error::other);
        }
        directories::BaseDirs::new()
            .map(|dirs| dirs.home_dir().to_owned())
            .ok_or_else(|| io::Error::other("Home directory unavailable"))
    }
    pub fn app_data_dir(&self) -> io::Result<PathBuf> {
        match &self.app.0 {
            Inner::Server(host, _) => Ok(host.paths.clone()),
            #[cfg(feature = "desktop")]
            Inner::Desktop(app) => app.path().app_data_dir().map_err(io::Error::other),
        }
    }
    pub fn app_local_data_dir(&self) -> io::Result<PathBuf> {
        #[cfg(feature = "desktop")]
        if let Ok(app) = self.app.desktop() {
            return app.path().app_local_data_dir().map_err(io::Error::other);
        }
        self.app_data_dir()
    }
    pub fn app_cache_dir(&self) -> io::Result<PathBuf> {
        #[cfg(feature = "desktop")]
        if let Ok(app) = self.app.desktop() {
            return app.path().app_cache_dir().map_err(io::Error::other);
        }
        Ok(self.app_data_dir()?.join("cache"))
    }
    pub fn resource_dir(&self) -> io::Result<PathBuf> {
        #[cfg(feature = "desktop")]
        if let Ok(app) = self.app.desktop() {
            return app.path().resource_dir().map_err(io::Error::other);
        }
        resolve_exe_resource_dir()
    }
}

pub(crate) fn resolve_exe_resource_dir() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    resource_dir_for_exe_path(&exe)
}

fn resource_dir_for_exe_path(exe: &std::path::Path) -> io::Result<PathBuf> {
    let resolved = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let dir = resolved
        .parent()
        .ok_or_else(|| io::Error::other("No executable directory"))?;
    #[cfg(target_os = "macos")]
    if dir.ends_with("Contents/MacOS") {
        return Ok(dir.parent().unwrap().join("Resources"));
    }
    Ok(dir.to_owned())
}

// Append-only slots keep borrowed services valid without a lock during calls,
// including across await points. Concurrent registration of one type has one winner.
#[derive(Default)]
struct Services(OnceLock<(Box<dyn Any + Send + Sync>, Box<Services>)>);

pub struct State<'a, T>(&'a T);
#[cfg(feature = "desktop")]
impl<'a, T: Send + Sync + 'static> From<tauri::State<'a, T>> for State<'a, T> {
    fn from(value: tauri::State<'a, T>) -> Self {
        Self(value.inner())
    }
}
impl<'a, T> State<'a, T> {
    pub fn inner(&self) -> &'a T {
        self.0
    }
}
impl<T> std::ops::Deref for State<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0
    }
}
impl<T> Clone for State<'_, T> {
    fn clone(&self) -> Self {
        State(self.0)
    }
}

pub trait Manager<R: Runtime> {
    fn path(&self) -> Paths<'_, R>;
    fn manage<T: Send + Sync + 'static>(&self, value: T) -> bool;
    fn try_state<T: Send + Sync + 'static>(&self) -> Option<State<'_, T>>;
    fn state<T: Send + Sync + 'static>(&self) -> State<'_, T> {
        self.try_state()
            .unwrap_or_else(|| panic!("Unregistered host service {}", std::any::type_name::<T>()))
    }
}

impl<R: Runtime> Manager<R> for AppHandle<R> {
    fn path(&self) -> Paths<'_, R> {
        Paths { app: self }
    }
    fn manage<T: Send + Sync + 'static>(&self, value: T) -> bool {
        let host = match &self.0 {
            Inner::Server(host, _) => host,
            #[cfg(feature = "desktop")]
            Inner::Desktop(app) => return app.manage(value),
        };
        let mut slot = &host.services;
        let mut pending = Some(value);
        loop {
            let (entry, next) = slot
                .0
                .get_or_init(|| (Box::new(pending.take().unwrap()), Box::default()));
            if entry.is::<T>() {
                return pending.is_none();
            }
            slot = next;
        }
    }
    fn try_state<T: Send + Sync + 'static>(&self) -> Option<State<'_, T>> {
        let host = match &self.0 {
            Inner::Server(host, _) => host,
            #[cfg(feature = "desktop")]
            Inner::Desktop(app) => return app.try_state::<T>().map(|s| State(s.inner())),
        };
        let mut slot = &host.services;
        while let Some((entry, next)) = slot.0.get() {
            if let Some(service) = entry.downcast_ref() {
                return Some(State(service));
            }
            slot = next;
        }
        None
    }
}

#[derive(Default)]
struct Subscriptions {
    next: u64,
    listeners: HashMap<u64, (String, Arc<dyn Fn(Event) + Send + Sync>)>,
}
pub struct Event(Arc<str>);
impl Event {
    pub fn payload(&self) -> &str {
        &self.0
    }
}
pub trait Listener {
    fn listen(
        &self,
        name: impl Into<String>,
        callback: impl Fn(Event) + Send + Sync + 'static,
    ) -> u64;
    fn unlisten(&self, id: u64);
}
impl<R: Runtime> Listener for AppHandle<R> {
    fn listen(
        &self,
        name: impl Into<String>,
        callback: impl Fn(Event) + Send + Sync + 'static,
    ) -> u64 {
        let host = match &self.0 {
            Inner::Server(host, _) => host,
            #[cfg(feature = "desktop")]
            Inner::Desktop(app) => {
                return u64::from(app.listen(name, move |event| {
                    callback(Event(Arc::from(event.payload())))
                }))
            }
        };
        let mut events = host.events.lock();
        events.next += 1;
        let id = events.next;
        events
            .listeners
            .insert(id, (name.into(), Arc::new(callback)));
        id
    }
    fn unlisten(&self, id: u64) {
        let host = match &self.0 {
            Inner::Server(host, _) => host,
            #[cfg(feature = "desktop")]
            Inner::Desktop(app) => return app.unlisten(id as tauri::EventId),
        };
        host.events.lock().listeners.remove(&id);
    }
}
pub trait Emitter {
    fn emit<T: Serialize>(&self, name: &str, payload: T) -> serde_json::Result<()>;
}
impl<R: Runtime> Emitter for AppHandle<R> {
    fn emit<T: Serialize>(&self, name: &str, payload: T) -> serde_json::Result<()> {
        let host = match &self.0 {
            Inner::Server(host, _) => host,
            #[cfg(feature = "desktop")]
            Inner::Desktop(app) => {
                return app.emit(name, &payload).map_err(serde::ser::Error::custom)
            }
        };
        let callbacks: Vec<_> = host
            .events
            .lock()
            .listeners
            .values()
            .filter(|(event, _)| event == name)
            .map(|(_, callback)| callback.clone())
            .collect();
        if !callbacks.is_empty() {
            let data: Arc<str> = serde_json::to_string(&payload)?.into();
            for callback in callbacks {
                callback(Event(data.clone()));
            }
        }
        Ok(())
    }
}

pub fn ensure_async_runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: std::sync::LazyLock<tokio::runtime::Runtime> = std::sync::LazyLock::new(|| {
        let stack = cfg!(debug_assertions)
            .then(|| std::env::var("KIVIO_WORKER_STACK_BYTES").ok()?.parse().ok())
            .flatten()
            .unwrap_or(8 * 1024 * 1024);
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_stack_size(stack)
            .build()
            .expect("failed to build the async runtime")
    });
    &RUNTIME
}

pub mod async_runtime {
    use std::future::Future;
    pub use tokio::task::JoinHandle;
    pub fn spawn<F: Future + Send + 'static>(task: F) -> JoinHandle<F::Output>
    where
        F::Output: Send + 'static,
    {
        super::ensure_async_runtime().spawn(task)
    }
    pub fn spawn_blocking<T: Send + 'static>(
        task: impl FnOnce() -> T + Send + 'static,
    ) -> JoinHandle<T> {
        super::ensure_async_runtime().spawn_blocking(task)
    }
    pub fn block_on<F: Future>(task: F) -> F::Output {
        super::ensure_async_runtime().block_on(task)
    }
}

#[cfg(all(test, feature = "desktop"))]
mod tests {
    use super::{AppHandle, Emitter, Listener, Manager, State};
    use std::sync::atomic::{AtomicU32, Ordering};
    use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};

    #[tauri::command]
    fn increment(app: AppHandle<MockRuntime>, counter: State<'_, AtomicU32>) -> u32 {
        assert!(app.desktop().is_ok());
        assert!(std::ptr::eq(
            app.state::<AtomicU32>().inner(),
            counter.inner()
        ));
        let next = counter.fetch_add(1, Ordering::SeqCst) + 1;
        app.emit("value-changed", next).unwrap();
        next
    }

    #[test]
    fn desktop_ipc_and_host_share_services_and_events() {
        let app = mock_builder()
            .manage(AtomicU32::new(6))
            .invoke_handler(tauri::generate_handler![increment])
            .build(mock_context(noop_assets()))
            .unwrap();
        let view = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let host = AppHandle::from(app.handle().clone());
        let (tx, rx) = std::sync::mpsc::channel();
        let listener = host.listen("value-changed", move |event| {
            tx.send(event.payload().to_owned()).unwrap();
        });
        let response = tauri::test::get_ipc_response(
            &view,
            tauri::webview::InvokeRequest {
                cmd: "increment".into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: if cfg!(any(windows, target_os = "android")) {
                    "http://tauri.localhost"
                } else {
                    "tauri://localhost"
                }
                .parse()
                .unwrap(),
                body: Default::default(),
                headers: Default::default(),
                invoke_key: tauri::test::INVOKE_KEY.into(),
            },
        )
        .unwrap();
        assert_eq!(response.deserialize::<u32>().unwrap(), 7);
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap(),
            "7"
        );
        host.unlisten(listener);
        assert_eq!(host.state::<AtomicU32>().load(Ordering::SeqCst), 7);
    }
}

#[cfg(test)]
mod resource_dir_tests {
    use super::resource_dir_for_exe_path;

    #[test]
    fn resource_dir_resolves_symlinked_executable_to_target_directory() {
        let dir = tempfile::tempdir().unwrap();
        let install_dir = dir.path().join("opt-kivio");
        let bin_dir = dir.path().join("usr-local-bin");
        std::fs::create_dir_all(install_dir.join("skills")).unwrap();
        std::fs::create_dir_all(install_dir.join("plugins")).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        let real_bin = install_dir.join("kivio");
        std::fs::write(&real_bin, b"bin").unwrap();

        let expected = std::fs::canonicalize(&install_dir).unwrap();
        assert_eq!(resource_dir_for_exe_path(&real_bin).unwrap(), expected);

        let link_bin = bin_dir.join("kivio-link");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&real_bin, &link_bin);
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&real_bin, &link_bin);

        match linked {
            Ok(()) => {
                let resolved = resource_dir_for_exe_path(&link_bin).unwrap();
                assert_eq!(resolved, expected);
                assert!(resolved.join("skills").is_dir());
                assert!(resolved.join("plugins").is_dir());
            }
            #[cfg(windows)]
            Err(err)
                if err.kind() == std::io::ErrorKind::PermissionDenied
                    || err.raw_os_error() == Some(1314) =>
            {
                // Non-elevated Windows without Developer Mode lacks SeCreateSymbolicLinkPrivilege
                // (ERROR_PRIVILEGE_NOT_HELD = 1314). Exercise an NTFS directory junction instead,
                // which requires no elevation and still tests canonicalization of reparse points.
                let junction_dir = bin_dir.join("kivio-junction");
                let status = std::process::Command::new("cmd")
                    .args([
                        "/C",
                        "mklink",
                        "/J",
                        &junction_dir.to_string_lossy(),
                        &install_dir.to_string_lossy(),
                    ])
                    .status()
                    .expect("create NTFS directory junction");
                assert!(status.success(), "mklink /J failed");
                let resolved = resource_dir_for_exe_path(&junction_dir.join("kivio")).unwrap();
                assert_eq!(resolved, expected);
                assert!(resolved.join("skills").is_dir());
                assert!(resolved.join("plugins").is_dir());
            }
            Err(err) => panic!("create symlink for test: {err}"),
        }
    }
}
