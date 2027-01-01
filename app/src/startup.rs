//! Builds the window and the engine, wires them together and runs the event loop.

use super::*;

pub(crate) fn start() -> Result<(), Box<dyn std::error::Error>> {
    log_layer::init();

    // The network runs on tokio worker threads; the UI futures below are polled by Slint's loop,
    // so enter the runtime for this thread (tokio::spawn / timers inside engine calls need it).
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let _guard = rt.enter();

    // LANCER_DIR / LANCER_ID let two instances run on one machine for testing.
    let dir = config_dir()?;
    i18n::set_user_dir(&dir);
    // before anything that can fail, so that the failure is logged
    lancer_core::debuglog::init(lancer_core::dirs::DataDirs::new(&dir).debug_logs());
    lancer_core::debuglog::install_panic_hook();
    // One instance per data directory (two would fight over ports and make the list flicker).
    let _instance_lock = match single_instance::acquire(&dir)? {
        Some(lock) => lock,
        None => {
            // No message box: ask the running instance to show its window, then leave quietly.
            let shown = single_instance::ask_to_show(&dir);
            tracing::info!("Lancer is already running (window shown: {shown})");
            return Ok(());
        }
    };
    let dirs = lancer_core::dirs::DataDirs::new(&dir);
    if let Err(e) = dirs.ensure() {
        tracing::warn!("cannot create data folders: {e}");
    }
    #[cfg(not(target_os = "android"))]
    clipboard::prune_cache(&dirs.cache(), std::time::Duration::from_secs(7 * 24 * 3600));
    lancer_core::debuglog::info(format!("start: Lancer {}, {} {}, data folder {}", view_data::VERSION, std::env::consts::OS, std::env::consts::ARCH, dir.display()));
    let identity = Identity::load_or_create_with(&dir, || {
        std::env::var("LANCER_ID").map(UserId).unwrap_or_else(|_| UserId::detect())
    })?;
    let (saved, avatar) = settings::load(&dir, &identity.id);
    let profile = Profile { id: identity.id.clone(), name: profile_name(&identity.id), avatar, status: saved.status, role: saved.role.clone(), display_name: saved.display_name.clone() };
    let mut cfg = EngineConfig::new(identity, profile, TrustStore::load(&dir)?);
    cfg.outbox = Outbox::load(&dir)?;
    cfg.history = Some(History::new(dirs.chat_logs()));
    cfg.avatar_dir = Some(dirs.avatars());
    cfg.download_dir = platform::downloads_dir().unwrap_or_else(|| dir.join("downloads"));
    let (engine, mut events) = rt.block_on(Engine::start(cfg))?;
    // Once per calendar day (own thread, never the UI's): old chat logs go into the yearly archive, and old
    // debug logs and cache files are deleted. The thread wakes at least hourly and compares the date, because
    // a long sleep does not count the time a computer spent hibernating: the app can stay open for months.
    let logs = dirs.chat_logs();
    #[cfg(not(target_os = "android"))]
    let cache = dirs.cache();
    std::thread::spawn(move || {
        let mut last_day = None;
        loop {
            let now = chrono::Local::now();
            if last_day != Some(now.date_naive()) {
                last_day = Some(now.date_naive());
                let moved = lancer_core::archive::roll_over(&logs, now.date_naive());
                if moved > 0 {
                    tracing::info!("archived {moved} old chat log files");
                }
                lancer_core::debuglog::prune_now();
                #[cfg(not(target_os = "android"))]
                clipboard::prune_cache(&cache, std::time::Duration::from_secs(7 * 24 * 3600));
            }
            std::thread::sleep(lancer_core::archive::until_next_day(now.naive_local()).min(std::time::Duration::from_secs(3600)));
        }
    });

    let ui = MainWindow::new()?;
    platform::request_permission(platform::Permission::Notifications); // Android 13+ asks once; no-op elsewhere
    platform::acquire_multicast_lock(); // Android: otherwise discovery broadcasts are dropped
    let keep_running = saved.keep_running;
    assets::install(&ui);
    credits::fill(&ui, &dir);
    emoji::picker::wire(&ui);
    let _emoji_timer = emoji::bridge::wire(&ui); // keep alive until the window closes
    let list = Rc::new(VecModel::default());
    let log = ChatLog::new();
    ui.set_entries(ModelRc::from(list.clone()));
    ui.set_messages(log.model());
    chat_text::bridge::wire(&ui, &log);
    let picker_rows = Rc::new(VecModel::default());
    ui.set_picker_rows(ModelRc::from(picker_rows.clone()));

    let me = engine.profile();
    ui.set_my_name(me.shown_name().into());
    ui.set_my_initial(initial_for(me.shown_name()).into());
    ui.set_my_tint(tint_for(&me.id.0));
    ui.set_my_account_name(me.name.clone().into()); // fixed; the display name never changes it
    ui.set_my_avatar(avatar_image(me.avatar.as_deref()));
    ui.set_my_status(ui_status(me.status));

    let online: HashMap<UserId, Profile> = engine.visible_peers().into_iter().map(|p| (p.id.clone(), p)).collect();
    let app = Rc::new(RefCell::new(App {
        ui: ui.as_weak(),
        engine: engine.clone(),
        sound_throttle: Default::default(),
        sound: sound::Player::open().map(|mut p| {
            p.volume = saved.volume;
            p
        }),
        audio: None,
        cam_choice: lancer_core::video::devices::Choice::from_key(&saved.devices.cam_device).unwrap_or(lancer_core::video::devices::Choice::Still),
        devices: saved.devices.clone(),
        video_on_join: false,
        call_timer: slint::Timer::default(),
        video: calls::VideoUi::default(),
        sound_on: saved.sound,
        volume: saved.volume,
        keep_running: saved.keep_running,
        language: saved.language.clone(),
        window: saved.window,
        keys: saved.keys.clone(),
        ptt: ptt::Ptt::new(mic_ui::Activation::from_index(saved.mic_mode)),
        me,
        dir: dir.clone(),
        avatars: Default::default(),
        known: online.clone(),
        online,
        groups: engine.group_chats(),
        collapsed: HashSet::new(),
        entries: Vec::new(),
        list,
        log,
        chats: HashMap::new(),
        transfers: Transfers::default(),
        group_sends: HashMap::new(),
        transfer_batch: HashMap::new(),
        group_shares: HashMap::new(),
        preparing: HashMap::new(),
        file_chats: HashMap::new(),
        loaded: HashSet::new(),
        unread: HashMap::new(),
        nudge_until: HashMap::new(),
        typing: HashMap::new(),
        call_chat: None,
        ongoing_calls: Default::default(),
        ongoing_since: Default::default(),
        shake_timer: Rc::new(slint::Timer::default()),
        selected: None,
        open_row: None,
        picker_rows,
        picker: None,
        picker_acts: Vec::new(),
        picker_mode: PickMode::New,
        picker_opened: 0,
        status: HashMap::new(),
    }));
    app.borrow_mut().rebuild();

    ui.on_category_toggled({
        let app = app.clone();
        move |key| {
            let mut a = app.borrow_mut();
            let key = key.to_string();
            if !a.collapsed.remove(&key) {
                a.collapsed.insert(key);
            }
            a.rebuild();
        }
    });
    ui.on_chat_selected({
        let app = app.clone();
        move |i| {
            if i >= 0 {
                app.borrow_mut().select(i as usize);
            }
        }
    });
    // Android: Back arrives through the activity, polled often enough to feel immediate
    #[cfg(target_os = "android")]
    let _back = slint::Timer::default();
    #[cfg(target_os = "android")]
    _back.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(100), {
        let ui = ui.as_weak();
        move || {
            if !platform::take_back() {
                return;
            }
            let Some(ui) = ui.upgrade() else { return };
            // sent as Escape, so that an open menu or dropdown closes first, as it does on desktop
            let text: slint::SharedString = slint::platform::Key::Escape.into();
            ui.set_back_unused(false);
            ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
            ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
            if ui.get_back_unused() {
                platform::back_at_top();
            }
        }
    });
    let _tick = slint::Timer::default();
    _tick.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(500), {
        let (app, engine, ui) = (app.clone(), engine.clone(), ui.as_weak());
        #[cfg(not(target_os = "android"))]
        let mut seen = None;
        move || {
            app.borrow_mut().tick();
            if let Some(key) = platform::take_open_target() {
                app.borrow_mut().open_target(&key); // a notification was clicked
            }
            if let Some((image, path)) = platform::take_picked() {
                use_picked(&app, &engine, image, path); // Android: the picker answers later
            }
            if let Some(ui) = ui.upgrade() {
                // Android: keep the layout clear of the system bars (physical px to logical px)
                let (top, bottom) = platform::safe_insets();
                let scale = ui.window().scale_factor().max(0.1);
                ui.set_safe_top(top as f32 / scale);
                ui.set_safe_bottom(bottom as f32 / scale);
                // Desktop: save the window's place once it has held still for a tick
                #[cfg(not(target_os = "android"))]
                {
                    let mut a = app.borrow_mut();
                    let now = platform::window_geometry(&ui, a.window);
                    if now.is_some() && now == seen && now != a.window {
                        a.window = now;
                        a.persist();
                    }
                    seen = now;
                }
            }
        }
    });

    let _ = slint::spawn_local({
        let (app, mut notes) = (app.clone(), engine.notifications());
        async move {
            loop {
                match notes.recv().await {
                    Ok(ev) => app.borrow().on_notify(&ev),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        }
    });

    wiring::wire_group_chats(&ui, &app, &engine);
    wiring::wire_sound(&ui, &app, &saved);
    wiring::wire_files(&ui, &app, &engine);
    wiring::wire_settings(&ui, &app, &engine);
    let _talk_timer = calls::wire(&ui, &app, &engine); // keep alive until the window closes
    let _mic_timer = mic_settings::wire(&ui, &app, &engine);
    let _cam_timer = cam_settings::wire(&ui, &app, &engine);
    let _hotkey_timer = hotkeys::wire(&ui, &app);
    wiring::wire_chat(&ui, &app, &engine);
    // after `wire_sound`, which sets the language of the service's notice
    platform::set_keep_alive(keep_running, false); // Android: keep running with the screen off

    let _ = slint::spawn_local({
        let app = app.clone();
        async move {
            while let Some(ev) = events.recv().await {
                app.borrow_mut().on_event(ev);
            }
        }
    });

    // Desktop: closing hides to the tray. Without a tray (or on Android) closing quits.
    #[cfg(not(target_os = "android"))]
    let _tray = match tray::install(&ui) {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::warn!("no tray icon, closing the window will quit: {e:#}");
            None
        }
    };
    #[cfg(not(target_os = "android"))]
    let has_tray = _tray.is_some();
    #[cfg(target_os = "android")]
    let has_tray = false;
    if !has_tray {
        ui.window().on_close_requested(|| {
            let _ = slint::quit_event_loop();
            slint::CloseRequestResponse::HideWindow
        });
    }
    // A second launch asks us to show the window instead of showing a message box.
    #[cfg(not(target_os = "android"))]
    {
        let weak = ui.as_weak();
        let served = single_instance::serve(&dir, move || {
            let _ = weak.upgrade_in_event_loop(|ui| tray::show_window(&ui));
        });
        if let Err(e) = served {
            tracing::warn!("a second launch will not be able to show this window: {e}");
        }
    }
    ui.show()?;
    platform::set_window_icon(&ui);
    #[cfg(not(target_os = "android"))]
    platform::set_dialog_parent(&ui);
    #[cfg(not(target_os = "android"))]
    if let Some(g) = saved.window {
        platform::restore_window(&ui, g);
    }
    // started by the system at login (20.7): the window stays in the tray
    #[cfg(not(target_os = "android"))]
    if has_tray && std::env::args().any(|a| a == platform::MINIMIZED_ARG) {
        let _ = ui.hide();
    }
    slint::run_event_loop_until_quit()?;
    rt.block_on(engine.shutdown());
    Ok(())
}
