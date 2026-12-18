// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The app of a product, built from its modules.

use crate::module::{Module, Setup};
use crate::router::{Router, RouterError};
use crate::services::{Part, Product, Shell};
use crate::start::{StartError, StartState};
use sqlx::{Pool, Sqlite};
use std::path::{Path, PathBuf};
use tauri::{Manager, Runtime, WebviewWindowBuilder};
use veydan_core::db::{self, OpenError};
use veydan_core::{Core, Directory, Schema};
use veydan_sync_host::{Registry, SyncManager};

/// Folder of the data file and everything stored beside it, inside the
/// directory the OS (or `--workdir`) gives the app.
pub(crate) const DATA_SUBDIR: &str = "data";

/// The data directory: `<app_data_dir>/data`, the same on every platform.
/// How long the exit waits for the modules to stop (what they still write
/// leaves in that time); the process ends after it all the same.
#[cfg(desktop)]
const EXIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

fn data_dir(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(DATA_SUBDIR)
}

/// The directory of the app stays out of the backups of iCloud and of a
/// computer (`NSURLIsExcludedFromBackupKey`), as Android's manifest says
/// `allowBackup="false"`: the data file, the keys of the messenger and the
/// vault go to another device by the app's own sync and backup, encrypted,
/// and a phone restored from a copy would wake with the keys of another
/// device. Set on every start: the mark is lost when the folder is made
/// anew. A failure is told on the terminal, nothing more.
#[cfg(target_os = "ios")]
fn exclude_from_backup(dir: &Path) {
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSNumber, NSString, NSURLIsExcludedFromBackupKey, NSURL};
    let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(&dir.to_string_lossy()), true);
    let yes = NSNumber::numberWithBool(true);
    let value: &AnyObject = &yes;
    // SAFETY: the key takes an NSNumber of a bool, as Apple documents it;
    // the key is a constant of Foundation, there for the life of the app.
    let done = unsafe { url.setResourceValue_forKey_error(Some(value), NSURLIsExcludedFromBackupKey) };
    if let Err(e) = done {
        eprintln!("shell: {} stays in the backups: {}", dir.display(), e.localizedDescription());
    }
}

/// The shell's own module: its commands, the keys of the tray it syncs.
pub(crate) fn shell_module() -> Module {
    crate::commands::module()
}

/// The modules of a product with the shell's own in front.
fn with_shell(modules: Vec<Module>) -> Vec<Module> {
    let mut all = vec![shell_module()];
    all.extend(modules);
    all
}

fn router(product: Product, modules: Vec<Module>) -> Result<Router, RouterError> {
    Router::new(
        product.id,
        modules
            .into_iter()
            .map(|module| (module.id, module.commands, module.windows, module.handler))
            .collect(),
    )
}

/// The schemas of the data file of a product made of `modules`: the core's,
/// the lock's, sync's, then each module's in the order of the list.
pub fn schemas(modules: &[Module]) -> Vec<Schema> {
    [
        veydan_core::SCHEMA,
        crate::lock::SCHEMA,
        veydan_sync_host::SCHEMA,
    ]
    .into_iter()
    .chain(modules.iter().filter_map(|module| module.schema))
    .collect()
}

/// What a product made of `modules` syncs: the system entities, then what
/// each module registers in the order of the list, the shell's first;
/// checked against the plan of the product.
pub fn sync_registry(product: Product, modules: Vec<Module>) -> Result<Registry, String> {
    registry(product, &with_shell(modules))
}

fn registry(product: Product, modules: &[Module]) -> Result<Registry, String> {
    let mut registry = Registry::new();
    for module in modules {
        if let Some(sync) = module.sync {
            registry.add(module.id, sync);
        }
    }
    registry.finish(product.sync)
}

/// Every command of a product made of `modules`, the shell's own included,
/// with the id of the module that answers it; ordered by the command.
pub fn command_table(
    product: Product,
    modules: Vec<Module>,
) -> Result<Vec<(&'static str, &'static str)>, RouterError> {
    Ok(router(product, with_shell(modules))?.table())
}

/// What each window of a product made of `modules` besides `main` may
/// invoke: the label (`*` for a window no grant names) and the command,
/// ordered by both. `main` reaches every command of [`command_table`].
pub fn window_table(
    product: Product,
    modules: Vec<Module>,
) -> Result<Vec<(&'static str, &'static str)>, RouterError> {
    Ok(router(product, with_shell(modules))?.window_table())
}

/// What the app's setup needs of the modules, taken before their handlers
/// move into the router.
struct Start {
    product: Product,
    schemas: Vec<Schema>,
    before_open: Vec<fn(&Path)>,
    directory: Vec<fn(&mut Directory)>,
    setups: Vec<(&'static str, Setup)>,
    parts: Vec<Part>,
    key_users: Vec<veydan_lock::KeyUser>,
    sync: Registry,
}

impl Start {
    /// Refused when the modules register for sync what the plan of the
    /// product does not hold.
    fn of(product: Product, modules: &[Module]) -> Result<Self, String> {
        Ok(Self {
            product,
            schemas: schemas(modules),
            before_open: modules.iter().filter_map(|m| m.before_open).collect(),
            directory: modules.iter().filter_map(|m| m.directory).collect(),
            setups: modules.iter().map(|m| (m.id, m.setup)).collect(),
            parts: modules.iter().map(Part::of).collect(),
            key_users: modules.iter().filter_map(|m| m.key_user).collect(),
            sync: registry(product, modules)?,
        })
    }

    /// Open the data in `data_dir` and start the modules on it; `false` when
    /// the data cannot be opened: nothing is started and the app says why.
    fn run(
        self,
        app: &mut tauri::App,
        data_dir: PathBuf,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        // A folder that cannot be made is told by the page, as a data file
        // that cannot be opened; an error here would end the start in a
        // panic of the builder, before any window exists.
        if let Err(e) = std::fs::create_dir_all(&data_dir) {
            app.state::<StartState>().fail(failed(&data_dir, &e));
            return Ok(false);
        }
        for before_open in &self.before_open {
            before_open(&data_dir);
        }
        let fresh = !data_dir.join(db::DB_FILE).exists();
        let Some(db) = open_data(app.handle(), &data_dir, &self.schemas) else {
            return Ok(false);
        };

        let mut directory = Directory::default();
        for provide in &self.directory {
            provide(&mut directory);
        }
        directory.attach(app.handle().clone());
        app.manage(Core::new(db, data_dir, directory));
        // What the network asks of this build, from the manifest kept at
        // the last start: known before any module or page asks.
        crate::required::manage(app, self.product.id);

        let shell = Shell::new(app.handle().clone(), self.product, self.parts);
        tauri::async_runtime::block_on(shell.load_switches(fresh));
        #[cfg(desktop)]
        tauri::async_runtime::block_on(shell.load_tray_settings());
        app.manage(shell);
        crate::lock::start(app, self.key_users);
        app.manage(SyncManager::new(self.sync));
        // The card of this device in the vault asks the messenger, when the
        // product has one, at the moment it is written.
        app.state::<SyncManager>()
            .set_pq_source(std::sync::Arc::new(crate::sync_card::SeamSource { app: app.handle().clone() }));
        #[cfg(desktop)]
        crate::services::follow_synced_tray_settings(app);

        for (id, setup) in self.setups {
            setup(app).map_err(|e| format!("setup of module `{id}` failed: {e}"))?;
        }
        // A block known from the last start, obeyed at once: the modules
        // that talk to the network do not start and sync stands still,
        // until it is lifted; a block obeyed later stops them
        // (`required::follow`). One change at a time, from here on.
        let go = crate::required::at_start(app.handle());
        let turn = std::sync::Arc::new(tokio::sync::Mutex::new(()));
        crate::required::on_still(
            app.handle(),
            follow_the_block(app.handle().clone(), turn.clone()),
        );
        // The cycle carries the data of the modules: it starts once they are
        // set up, whether they are on or off — what is off keeps syncing.
        veydan_sync_host::start(app.handle());
        // A product none of whose modules keeps the manifest asks for it itself.
        crate::required::run_fetch(app);
        // The background work of the modules the user keeps on, started
        // here. Under a block their stop instead, which quiets what a module
        // left behind the last run (the push handler of a phone), runs off
        // the setup: a plugin of an iPhone answers on the main thread, which
        // the setup holds, and an await of it here would never end (the
        // white page of `ios-main-thread-deadlock`). Nothing under this
        // `block_on` stops a module, whatever comes meanwhile.
        if go {
            tauri::async_runtime::block_on(start_unless_still(app.handle(), &turn));
        } else {
            follow_the_block(app.handle().clone(), turn)();
        }
        Ok(true)
    }
}

/// The modules stop when a block comes to stand in place of the app and
/// start again when it is lifted: one change at a time (`turn`), each doing
/// what the state is by then.
fn follow_the_block(
    app: tauri::AppHandle,
    turn: std::sync::Arc<tokio::sync::Mutex<()>>,
) -> Box<dyn Fn() + Send + Sync> {
    Box::new(move || {
        let (app, turn) = (app.clone(), turn.clone());
        tauri::async_runtime::spawn(async move { settle(&app, &turn).await });
    })
}

/// The start of the modules at the start of the app: only a start, never a
/// stop (a block that came meanwhile stops them through
/// [`follow_the_block`], off the setup), and no wait for the turn: a turn
/// taken already is a [`settle`] that leaves the modules as the block is,
/// and may await the main thread this start holds.
async fn start_unless_still(app: &tauri::AppHandle, turn: &tokio::sync::Mutex<()>) {
    let Ok(_turn) = turn.try_lock() else {
        return;
    };
    if !crate::required::stands_still(app) {
        app.state::<Shell>().start_modules().await;
    }
}

/// The modules as the block is now: stopped while it stands in place of the
/// app, the ones on started otherwise.
async fn settle(app: &tauri::AppHandle, turn: &tokio::sync::Mutex<()>) {
    let _turn = turn.lock().await;
    let shell = app.state::<Shell>();
    if crate::required::stands_still(app) {
        shell.stop_modules().await;
    } else {
        shell.start_modules().await;
    }
}

/// Take over the windows the config opens; returns their labels. Tauri
/// builds them before the setup of the app, and on a phone the webview loads
/// its page and sends its first commands while the setup still runs (the
/// lock derives its key there, the modules start): those commands were never
/// answered and the page stayed blank. The shell builds them once the setup
/// is done ([`open_windows`]), so no command can come before it.
fn hold_windows(config: &mut tauri::Config) -> Vec<String> {
    config
        .app
        .windows
        .iter_mut()
        .filter(|window| window.create)
        .map(|window| {
            window.create = false;
            window.label.clone()
        })
        .collect()
}

/// Build the windows [`hold_windows`] took over, each kept on the pages of
/// the app and with the webview storage of the `--workdir` profile when
/// there is one.
fn open_windows<R: Runtime>(app: &tauri::AppHandle<R>, labels: &[String]) -> tauri::Result<()> {
    let windows = app.config().app.windows.clone();
    for config in windows.iter().filter(|w| labels.contains(&w.label)) {
        let builder = crate::guard_window(app, WebviewWindowBuilder::from_config(app, config)?);
        #[cfg(desktop)]
        let builder = crate::workdir::apply_to_window(builder);
        let window = builder.build()?;
        #[cfg(target_os = "ios")]
        ios_webview(&window);
        #[cfg(not(target_os = "ios"))]
        let _ = window;
    }
    Ok(())
}

/// The web view of the iPhone as the page expects it (2026-11-04):
/// - the swipe from the left edge goes back, as in every app of the iPhone.
///   Android's system gesture reaches the page as the back button; on iOS the
///   gesture is the web view's own, off unless asked for (wry's default), and
///   Tauri has no setting of it: every swipe "back" did nothing;
/// - the page does not bounce past its ends: the lists scroll inside the
///   page, and a pull of the whole web view showed the bare background
///   behind it;
/// - the scroll view adds no inset of the safe area, and the page takes the
///   whole height again when the keyboard goes ([`ios_keyboard_hidden`]).
#[cfg(target_os = "ios")]
fn ios_webview<R: Runtime>(window: &tauri::WebviewWindow<R>) {
    let done = window.with_webview(|webview| {
        use objc2::{msg_send, runtime::AnyObject};
        let wk = webview.inner().cast::<AnyObject>();
        // SAFETY: inner() is the WKWebView of this window, alive while the
        // closure runs on the main thread; the setters take a BOOL, and
        // scrollView is the UIScrollView every WKWebView owns.
        unsafe {
            let _: () = msg_send![&*wk, setAllowsBackForwardNavigationGestures: true];
            let scroll: *mut AnyObject = msg_send![&*wk, scrollView];
            if !scroll.is_null() {
                let _: () = msg_send![&*scroll, setBounces: false];
                // iOS 26 shades the scroll view's top edge under the status bar (its scroll edge effect):
                // a grey band over the page's own glass head. The page draws its own: the effect is hidden.
                // Older systems have no such property.
                let has: bool = msg_send![&*scroll, respondsToSelector: objc2::sel!(topEdgeEffect)];
                if has {
                    let effect: *mut AnyObject = msg_send![&*scroll, topEdgeEffect];
                    if !effect.is_null() {
                        let _: () = msg_send![&*effect, setHidden: true];
                    }
                }
                // No inset of the safe area on the scroll view (UIScrollViewContentInsetAdjustmentNever):
                // the page covers the whole screen (viewport-fit=cover) and keeps off the edges by
                // env(safe-area-inset-*), which WebKit takes from the view itself. The automatic inset
                // is what WebKit adds the keyboard's to (bugs.webkit.org 292603).
                let _: () = msg_send![&*scroll, setContentInsetAdjustmentBehavior: 2isize];
            }
        }
        ios_keyboard_hidden(webview.inner().cast());
    });
    if let Err(e) = done {
        eprintln!("shell: the web view keeps its defaults: {e}");
    }
}

/// The page at the whole height again once the keyboard has gone. WebKit of
/// iOS 26 may keep the page as short as it was over the keyboard after the
/// keyboard has gone: a user's iPhone 15, 2026-12-18, the page ended 85 pt
/// above the bottom of the screen and the web view's own white showed below
/// it, the bar of the sections not at the bottom (bugs.webkit.org 301857,
/// 292603). A change of the frame makes WebKit measure the view anew: one
/// point shorter and back, within one pass of the main loop, nothing drawn
/// in between.
#[cfg(target_os = "ios")]
fn ios_keyboard_hidden(webview: *mut objc2_ui_kit::UIView) {
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2_foundation::{NSNotification, NSNotificationCenter};
    use std::ptr::NonNull;
    // SAFETY: the WKWebView of the window (a UIView), alive on the main
    // thread where `with_webview` runs this; retained here for the block.
    let Some(view) = (unsafe { Retained::retain(webview) }) else {
        return;
    };
    let relayout = RcBlock::new(move |_: NonNull<NSNotification>| {
        let frame = view.frame();
        let mut shorter = frame;
        shorter.size.height -= 1.0;
        view.setFrame(shorter);
        view.setFrame(frame);
    });
    let center = NSNotificationCenter::defaultCenter();
    // SAFETY: a name of UIKit, no object to filter by, no queue: the block
    // runs on the thread that posts, the main one. The observer stays for
    // the life of the process, as the window does.
    unsafe {
        std::mem::forget(center.addObserverForName_object_queue_usingBlock(
            Some(objc2_ui_kit::UIKeyboardDidHideNotification),
            None,
            None,
            &relayout,
        ));
    }
}

/// The tray and the main window as the user set them, once the window exists.
#[cfg(desktop)]
fn show_tray(app: &tauri::App) {
    let settings = app.state::<Shell>().tray_settings();
    if settings.wants_tray() {
        crate::tray::apply(app.handle(), true);
    }
    if settings.start_hidden {
        crate::tray::hide_main_window(app.handle());
    }
    crate::tray::watch_main_window(app.handle());
}

/// Open the data file in `data_dir`. `None` when the data cannot be opened —
/// what sits there is not a data file this build opens (it is left alone),
/// or the file or its folder cannot be read, created or opened: the reason
/// is recorded for `app_start_error`, and the caller must go no further.
fn open_data<R: Runtime>(
    app: &tauri::AppHandle<R>,
    data_dir: &Path,
    schemas: &[Schema],
) -> Option<Pool<Sqlite>> {
    let db_path = data_dir.join(db::DB_FILE);
    let error = match tauri::async_runtime::block_on(db::open(&db_path, schemas)) {
        Ok(db) => return Some(db),
        Err(OpenError::Foreign(path)) => {
            eprintln!("{} is not ours; left untouched", path.display());
            StartError::DbForeign {
                path: path.to_string_lossy().into_owned(),
            }
        }
        Err(OpenError::OtherSchema(why)) => {
            eprintln!(
                "data file {} has another schema: {why}; left untouched",
                db_path.display()
            );
            StartError::DbDevSchema {
                path: db_path.to_string_lossy().into_owned(),
            }
        }
        Err(OpenError::Failed(e)) => failed(&db_path, &e),
    };
    app.state::<StartState>().fail(error);
    None
}

/// The data at `path` could not be opened: the reason goes to the log of the
/// start and to the page.
fn failed(path: &Path, error: &dyn std::fmt::Display) -> StartError {
    let reason = format!("{error:#}");
    eprintln!("data at {} cannot be opened: {reason}", path.display());
    StartError::DbFailed {
        path: path.to_string_lossy().into_owned(),
        reason,
    }
}

/// Starts the product. `context` comes from `tauri::generate_context!()`
/// expanded in the product crate: the macro reads the Tauri config, the
/// capabilities and the version of the crate it expands in.
///
/// Panics before any window exists when two modules declare one command, or
/// when the modules register for sync what the plan of the product does not
/// hold.
pub fn run(context: tauri::Context, product: Product, modules: Vec<Module>) {
    // Before any handshake of any module: the default provider of rustls
    // for the process, aws-lc-rs with the hybrid post-quantum key exchange
    // X25519MLKEM768 offered first and X25519 beside it. Two providers are
    // linked, so rustls would pick none by itself; what takes the default
    // (reqwest, the updater) takes this one. The websocket of a relay names
    // its own configuration (messenger_http::tls_config), the hybrid first too.
    client_tls::install_default();
    // The lines of the modules reach the log of the system on a phone.
    #[cfg(any(target_os = "android", target_os = "ios"))]
    crate::phone_log::redirect();
    // Said once the log reaches the system's, and checked in a debug build.
    eprintln!("{}", client_tls::default_line("shell"));
    debug_assert!(client_tls::default_is_hybrid_first(), "the default TLS provider of the process offers X25519MLKEM768 first");
    let mut context = context;
    #[cfg(desktop)]
    let workdir = match crate::workdir::init(&context.config().identifier) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("{}: {e}", context.package_info().crate_name);
            std::process::exit(2);
        }
    };
    #[cfg(desktop)]
    if let Some(w) = workdir {
        w.apply_to_context(&mut context, product.name);
    }
    let windows = hold_windows(context.config_mut());
    // The schemes of links the product takes from the system (`crate::links`).
    let link_schemes = crate::links::schemes(context.config());

    let modules = with_shell(modules);
    let start = match Start::of(product, &modules) {
        Ok(start) => start,
        Err(refused) => panic!("{}: sync: {refused}", product.id),
    };
    let router = match router(product, modules) {
        Ok(router) => router,
        Err(refused) => panic!("{}: {refused}", product.id),
    };

    let builder = tauri::Builder::default();
    #[cfg(desktop)]
    let builder = builder
        // Must be first: second launch is closed here before other plugins run.
        // No key of its own: the plugin takes the product's identifier.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            crate::tray::show_main_window(app);
            // A link clicked outside starts the app again with it.
            crate::links::received_args(app, &args);
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        // The page reaches the updater through the shell's own commands
        // (`crate::updater`), not the plugin's: no older version is taken.
        .plugin(
            tauri_plugin_updater::Builder::new()
                .default_version_comparator(crate::updater::upgrade_only)
                .build(),
        )
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_opener::init());
    #[cfg(mobile)]
    let builder = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_opener::init());

    let builder = builder
        .manage(StartState::default())
        .setup(move |app| {
            crate::links::setup(app.handle(), link_schemes);
            crate::shares::setup(app.handle());
            // A --workdir profile keeps the same layout inside its own directory.
            #[cfg(desktop)]
            let app_data_dir = match workdir {
                Some(workdir) => workdir.root.clone(),
                None => app.path().app_data_dir()?,
            };
            #[cfg(target_os = "android")]
            let app_data_dir = app.path().app_data_dir()?;
            // An iPhone keeps the data in the container of the app group, where
            // the share extension reads it too (`crate::ios_group`).
            #[cfg(target_os = "ios")]
            let app_data_dir = crate::ios_group::data_root(app.path().app_data_dir()?);
            // Before the data file opens: its pools close off the screen
            // (`crate::ios_away`).
            #[cfg(target_os = "ios")]
            crate::ios_away::setup();
            let started = start.run(app, data_dir(&app_data_dir))?;
            // Made by now, when it could be.
            #[cfg(target_os = "ios")]
            exclude_from_backup(&app_data_dir);
            // Also when nothing started: the page shows why.
            open_windows(app.handle(), &windows)?;
            #[cfg(desktop)]
            if started {
                show_tray(app);
            }
            #[cfg(mobile)]
            let _ = started;
            Ok(())
        })
        .invoke_handler(move |invoke| router.dispatch(invoke));

    #[cfg(desktop)]
    builder
        .build(context)
        .expect("error while building tauri application")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                // Nothing was started when the data could not be opened.
                if app.try_state::<Shell>().is_none() {
                    return;
                }
                // Done already when a restore or `app_relaunch` restarts.
                // On a thread of its own: on macOS the Exit of a Quit (the
                // menu, Cmd+Q, the Dock) can come while the main thread is
                // inside the async runtime, where a `block_on` panics in an
                // observer of AppKit that cannot unwind, and the app aborted
                // on every quit (5.2.1).
                let handle = app.clone();
                let stop = async move {
                    if let Some(shell) = handle.try_state::<Shell>() {
                        shell.shutdown().await;
                    }
                };
                if !crate::updater::wait_off_runtime(stop, EXIT_LIMIT) {
                    eprintln!("shell: the modules did not stop within {} s", EXIT_LIMIT.as_secs());
                }
            }
        });
    #[cfg(mobile)]
    builder
        .build(context)
        .expect("error while building tauri application")
        .run(|_app, run_event| {
            #[cfg(target_os = "android")]
            if let tauri::RunEvent::Exit = run_event {
                end_process(_app);
            }
            // A `veydan://…` the iPhone opened the app with, at a cold start
            // too (`crate::links`).
            #[cfg(target_os = "ios")]
            if let tauri::RunEvent::Opened { urls } = &run_event {
                crate::links::opened(_app, urls);
            }
            // An iPhone sends neither `Resumed` nor `Suspended`: on the scene
            // path of tao only `Focused` comes (seen on the simulator,
            // 2026-11-29), and UIKit's notifications say it there
            // (`crate::ios_away`).
            #[cfg(target_os = "android")]
            {
                let tauri::RunEvent::WindowEvent { event, .. } = run_event else {
                    return;
                };
                match event {
                    // Back in front: a link clicked outside (`crate::links`) or
                    // a share from another app (`crate::shares`) may wait, and
                    // what the other devices wrote meanwhile comes in.
                    tauri::WindowEvent::Resumed => {
                        crate::links::resumed(_app);
                        crate::shares::resumed(_app);
                        veydan_sync_host::edits::app_moved(true);
                        crate::required::app_moved(true);
                    }
                    // What was just written leaves before the system stops the app.
                    tauri::WindowEvent::Suspended => {
                        veydan_sync_host::edits::app_moved(false);
                        crate::required::app_moved(false);
                    }
                    _ => {}
                }
            }
        });
}

/// The activity went for good (Back from the first screen of a task the
/// system finishes, the system freeing memory under an outside camera): no
/// window is left, and tao ends the process with `exit()` as soon as this
/// event returns. `exit()` runs the destructors of the C++ libraries of the
/// process (hwui, the WebView) while their threads still run, and one of
/// them takes a mutex already destroyed — FORTIFY `pthread_mutex_lock called
/// on a destroyed mutex` (ROO-481, also ROO-116, ROO-167). Tauri's cleanup
/// first, then `_exit`: the process ends the way the system ends one, with
/// no destructor run under a living thread. The next start is a new process,
/// as before.
#[cfg(target_os = "android")]
fn end_process(app: &tauri::AppHandle) -> ! {
    extern "C" {
        fn _exit(status: std::ffi::c_int) -> !;
    }
    eprintln!("shell: the activity is gone, the process ends");
    app.cleanup_before_exit();
    // SAFETY: `_exit` takes no pointers and does not return.
    unsafe { _exit(0) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::router::DuplicateCommand;
    use veydan_sync_host::{Hooks, Plan, Step, TableSpec};

    #[tauri::command]
    fn note_ping() {}

    /// Named as a command of the shell is.
    #[tauri::command]
    fn host_info() {}

    /// The system entities of sync, in one step each way.
    const SYSTEM_ROWS: &[&str] = &["password_vault", "setting", "label"];
    const PLAN: Plan = Plan {
        collect: &[Step::rows("app rows", None, "app", SYSTEM_ROWS)],
        apply: &[Step::rows("app rows", None, "app", SYSTEM_ROWS)],
        late: &[],
    };

    const PRODUCT: Product = Product {
        id: "probe",
        name: "Veydan Probe",
        desktop_entry: "veydanprobe",
        icon: "veydanprobe",
        sync: &PLAN,
    };

    fn notes() -> Module {
        Module {
            schema: Some(Schema {
                module: "notes",
                steps: &["CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL)"],
            }),
            ..crate::module! { id: "notes", setup: |_app| Ok(()), commands: [note_ping] }
        }
    }

    #[test]
    fn the_shell_is_a_module_of_every_product() {
        let table = command_table(PRODUCT, vec![notes()]).unwrap();
        assert!(table.contains(&("note_ping", "notes")));
        assert!(table.contains(&("app_start_error", "shell")));
        assert!(table.contains(&("host_info", "shell")));
        assert!(table.contains(&("media_grant_access", "shell")));
        assert!(table.contains(&("lock_unlock", "shell")));
        assert!(table.contains(&("vault_replaced_keys_open", "shell")));
        assert!(table.contains(&("sync_status", "shell")));
        assert!(table.contains(&("demo_seed", "shell")));
        assert!(table.contains(&("app_clear_data", "shell")));
        assert!(table.windows(2).all(|pair| pair[0].0 < pair[1].0));
    }

    /// A window besides `main` reaches of the shell the shared set alone:
    /// nothing that sets the lock, deletes the data, configures sync,
    /// updates or switches the modules.
    #[test]
    fn a_window_besides_main_reaches_the_shared_commands_of_the_shell_alone() {
        let windows = window_table(PRODUCT, vec![notes()]).unwrap();
        let mut shared: Vec<_> = crate::commands::SECONDARY.to_vec();
        shared.sort_unstable();
        let granted: Vec<_> = windows.iter().map(|(_, command)| *command).collect();
        assert!(windows
            .iter()
            .all(|(window, _)| *window == crate::ANY_WINDOW));
        assert_eq!(granted, shared);
        for main_only in [
            "lock_set",
            "lock_timeout_set",
            "lock_recovery_regenerate",
            "vault_replaced_keys_open",
            "vault_replaced_keys_give_up",
            "demo_seed",
            "app_clear_data",
            "sync_set_config",
            "sync_leave",
            "sync_device_forget",
            "update_open",
            "updater_check",
            "updater_install",
            "app_relaunch",
            "modules_set_enabled",
            "note_ping",
        ] {
            assert!(!granted.contains(&main_only), "{main_only}");
        }
    }

    #[test]
    fn a_module_may_not_take_a_command_of_the_shell() {
        let greedy = crate::module! { id: "greedy", setup: |_app| Ok(()), commands: [host_info] };
        assert_eq!(
            command_table(PRODUCT, vec![greedy]).unwrap_err(),
            RouterError::Duplicate(DuplicateCommand {
                command: "host_info",
                first: "shell",
                second: "greedy"
            })
        );
    }

    #[test]
    fn the_schemas_are_the_cores_and_the_modules() {
        let quiet = crate::module! { id: "quiet", setup: |_app| Ok(()), commands: [] };
        let names: Vec<_> = schemas(&[quiet, notes()])
            .iter()
            .map(|schema| schema.module)
            .collect();
        assert_eq!(names, ["core", "lock", "sync", "notes"]);
    }

    #[test]
    fn the_shell_shares_the_settings_of_the_tray() {
        let registry = sync_registry(PRODUCT, vec![notes()]).unwrap();
        let keys = registry.setting_keys();
        #[cfg(desktop)]
        for key in ["minimize_to_tray", "close_to_tray", "start_hidden"] {
            assert!(keys.contains(&(key, "shell")), "{key}");
        }
        #[cfg(mobile)]
        assert!(keys.is_empty());
    }

    #[test]
    fn what_a_module_syncs_is_in_the_plan_of_the_product() {
        let tags = Module {
            sync: Some(|registry| {
                registry.table(
                    TableSpec::plain("note_tag", "note_tags", &["name"]),
                    Hooks::default(),
                )
            }),
            ..notes()
        };
        let refused = sync_registry(PRODUCT, vec![tags]).err().unwrap();
        assert!(
            refused.contains("`note_tag` of module `notes`"),
            "{refused}"
        );
    }

    /// The page cannot send a command before the setup is done: the window
    /// it lives in does not exist yet.
    #[test]
    fn the_windows_of_the_config_open_after_the_setup() {
        use std::sync::{Arc, Mutex};
        use tauri::utils::config::WindowConfig;

        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().app.windows = vec![
            WindowConfig {
                label: "main".into(),
                ..Default::default()
            },
            WindowConfig {
                label: "on-demand".into(),
                create: false,
                ..Default::default()
            },
        ];
        let held = hold_windows(context.config_mut());
        assert_eq!(held, ["main"]);
        assert!(context.config().app.windows.iter().all(|w| !w.create));

        let during_setup = Arc::new(Mutex::new(None));
        let seen = during_setup.clone();
        let mut app = tauri::test::mock_builder()
            .setup(move |app| {
                *seen.lock().unwrap() = Some(app.webview_windows().len());
                open_windows(app.handle(), &held)?;
                Ok(())
            })
            .build(context)
            .unwrap();
        assert!(app.get_webview_window("main").is_none());
        #[allow(deprecated)]
        app.run_iteration(|_, _| {});
        assert_eq!(*during_setup.lock().unwrap(), Some(0));
        assert!(app.get_webview_window("main").is_some());
        assert!(app.get_webview_window("on-demand").is_none());
    }

    /// A data folder the app may not read is a page with the reason, not a
    /// panic of the start.
    #[cfg(unix)]
    #[test]
    fn data_that_cannot_be_read_is_a_reason_of_the_start() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let data = root.path().join(DATA_SUBDIR);
        std::fs::create_dir(&data).unwrap();
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads any folder: nothing to see then.
        let readable = std::fs::metadata(data.join(db::DB_FILE))
            .map(|_| true)
            .unwrap_or_else(|e| e.kind() == std::io::ErrorKind::NotFound);
        if !readable {
            let app = tauri::test::mock_builder()
                .manage(StartState::default())
                .build(tauri::test::mock_context(tauri::test::noop_assets()))
                .unwrap();
            assert!(open_data(app.handle(), &data, &schemas(&[])).is_none());
            let Some(StartError::DbFailed { path, reason }) = app.state::<StartState>().error()
            else {
                panic!("{:?}", app.state::<StartState>().error());
            };
            assert_eq!(Path::new(&path), data.join(db::DB_FILE));
            assert!(
                reason.to_lowercase().contains("permission denied"),
                "{reason}"
            );
        }
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn the_data_is_kept_in_a_folder_of_its_own() {
        assert_eq!(
            data_dir(Path::new("/home/u/.local/share/net.veydan.space")),
            Path::new("/home/u/.local/share/net.veydan.space/data")
        );
    }
}
