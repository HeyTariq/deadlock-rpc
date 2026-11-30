#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod config;
mod game_state;
mod hero_api;
mod launcher;
mod logger;
mod log_watcher;
mod notify;
mod process_watcher;
mod steam;
mod tray;
#[cfg(feature = "self-update")]
mod updater;

use discord_rich_presence::{activity, DiscordIpc, DiscordIpcClient};
use game_state::{format_match_elapsed, GamePhase, GameState, MatchMode};
use hero_api::{HeroCache, HeroData};
use log::{info, warn};
use log_watcher::LogWatcher;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const DISCORD_APP_ID: &str = "1566683259763429509";

// Floor for how often the ticking match timer alone may trigger a presence push, so a low
// discord_update_interval_s cannot turn the clock into one Discord update per second.
const MIN_TIMER_REFRESH_SECS: u64 = 5;

// Last pushed presence inputs. The trailing Option<u64> is the match timer's refresh bucket,
// which advances on its own and so drives a push even when nothing else moved.
type LastRpcState = (
    GamePhase,
    MatchMode,
    Option<String>,
    u8,
    Option<String>,
    Option<u64>,
    Option<u64>,
);

fn connect_discord(app_id: &str) -> DiscordIpcClient {
    let mut client = DiscordIpcClient::new(app_id);
    let mut notified = false;
    let mut fail_count = 0u32;
    loop {
        match client.connect() {
            Ok(_) => {
                info!("[discord] Connected!");
                return client;
            }
            Err(e) => {
                fail_count += 1;
                warn!("[discord] Connect failed: {e}. Make sure Discord is open. Retrying in 10s...");
                if !notified && fail_count >= 3 {
                    notify::alert(
                        "Discord is not running.\n\
                        Open Discord, and Deadlock RPC will connect automatically.",
                    );
                    notified = true;
                }
                thread::sleep(Duration::from_secs(10));
            }
        }
    }
}

struct StatlockerOpts {
    account_id: Option<u64>,
    show_button: bool,
}

fn build_activity<'a>(
    details: &'a str,
    hero_data: Option<&'a HeroData>,
    state: Option<&'a str>,
    start_time: Option<i64>,
    party_size: Option<u8>,
    img_cfg: &'a config::ImagesConfig,
    statlocker: StatlockerOpts,
) -> activity::Activity<'a> {
    let large_image = hero_data
        .filter(|d| !d.icon_url.is_empty())
        .map(|d| d.icon_url.as_str())
        .unwrap_or(img_cfg.fallback_large_image.as_str());

    let large_text = hero_data
        .map(|d| d.name.as_str())
        .unwrap_or(img_cfg.fallback_large_image_tooltip.as_str());

    let mut assets = activity::Assets::new()
        .large_image(large_image)
        .large_text(large_text);

    // Skip the corner image when it would just repeat the large image (e.g. the logo fallback).
    if large_image != img_cfg.corner_image {
        assets = assets
            .small_image(img_cfg.corner_image.as_str())
            .small_text(img_cfg.corner_image_tooltip.as_str());
    }

    let mut act = activity::Activity::new()
        .details(details)
        .assets(assets);

    if let Some(s) = state {
        act = act.state(s);
    }

    if let Some(ts) = start_time {
        act = act.timestamps(activity::Timestamps::new().start(ts));
    }

    if let Some(size) = party_size {
        act = act.party(activity::Party::new().size([size as i32, 6]));
    }

    if statlocker.show_button {
        if let Some(id) = statlocker.account_id {
            let url = format!("https://statlocker.gg/profile/{}/matches", id);
            act = act.buttons(vec![activity::Button::new("View on Statlocker", url)]);
        }
    }

    act
}

// Binds a local port to prevent multiple instances running simultaneously.
// The OS releases the port automatically when the process exits.
// Returns None if another instance already holds the port.
fn try_acquire_single_instance_lock() -> Option<std::net::TcpListener> {
    std::net::TcpListener::bind("127.0.0.1:47782").ok()
}

fn exit_discord(client: &mut DiscordIpcClient) {
    let _ = client.clear_activity();
    let _ = client.close();
}

fn run_rpc_loop(state: Arc<Mutex<GameState>>, cfg: config::Config, shared: Arc<config::SharedBools>) {
    info!("[discord] Connecting...");
    let mut client = connect_discord(DISCORD_APP_ID);
    let mut current_portrait = cfg.presence.hero_portrait_style;
    let mut hero_cache = HeroCache::new(current_portrait);
    let mut last_state: Option<LastRpcState> = None;
    let mut game_was_running = false;

    let rpc_start_time: i64 = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let update_interval = Duration::from_secs(cfg.general.discord_update_interval_s);
    let timer_refresh_secs = cfg.general.discord_update_interval_s.max(MIN_TIMER_REFRESH_SECS);

    loop {
        let (phase, match_mode, hero_key, party_size, map_name, account_id, timer_text, timer_bucket) = {
            let gs = state.lock().unwrap();
            let elapsed = if shared.show_match_timer.load(Ordering::Relaxed) {
                gs.match_elapsed()
            } else {
                None
            };
            let timer_bucket = elapsed.map(|d| d.as_secs() / timer_refresh_secs);
            (gs.phase, gs.match_mode, gs.hero_key.clone(), gs.party_size, gs.map_name.clone(), gs.local_account_id, elapsed.map(format_match_elapsed), timer_bucket)
        };

        if phase != GamePhase::NotRunning {
            game_was_running = true;
        } else if game_was_running {
            info!("[deadlock-rpc] Game closed.");
            if shared.exit_when_game_closes.load(Ordering::Relaxed) {
                exit_discord(&mut client);
std::process::exit(0);
            }
        }

        let current = (phase, match_mode, hero_key.clone(), party_size, map_name, account_id, timer_bucket);
        if last_state.as_ref() == Some(&current) {
            let deadline = std::time::Instant::now() + update_interval;
            let step = Duration::from_millis(500);
            let mut dirty = false;
            loop {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                thread::sleep(step.min(remaining));
                if shared.settings_dirty.swap(false, Ordering::Relaxed) {
                    dirty = true;
                    break;
                }
            }
            if !dirty {
                continue;
            }
        }

        let new_portrait = config::HeroPortraitStyle::from_u8(
            shared.hero_portrait_style.load(Ordering::Relaxed)
        );
        if new_portrait != current_portrait {
            hero_cache.set_portrait_style(new_portrait);
            current_portrait = new_portrait;
        }

        // Respect show_hero: if disabled, never pass hero data for display.
        let effective_hero_data: Option<&HeroData> =
            if shared.show_hero_image.load(Ordering::Relaxed) && phase.shows_hero() {
                hero_key.as_deref().and_then(|k| hero_cache.get_or_fetch(k))
            } else {
                None
            };

        // Clone the name so we can drop the hero_cache borrow before locking state.
        let hero_name_owned: Option<String> = effective_hero_data.map(|d| d.name.clone());
        let hero_name: Option<&str> = hero_name_owned.as_deref();

        let hideout_text: Option<&str> = effective_hero_data.map(|d| d.hideout_text.as_str());

        let game_status: String = {
            let gs = state.lock().unwrap();
            gs.presence_status(hideout_text, hero_name, timer_text.as_deref(), &cfg.presence.status)
        };

        // Party is only shown in the Hideout.
        let show_party = phase == GamePhase::Hideout && party_size > 1;

        // Hideout: hideout text on top, party line on bottom (or nothing if solo).
        // Queue: hideout text on top, search status on bottom.
        // In match with a hero: "Playing as {hero}" on top, mode and timer on bottom.
        // Everything else: the status alone on one line.
        let top_line: String = match (phase, hero_name) {
            (GamePhase::InQueue, _) => {
                game_state::hideout_line(hideout_text, hero_name, &cfg.presence.status)
            }
            (GamePhase::InMatch, Some(name)) => {
                config::apply_vars(&cfg.presence.details_with_hero, &[("hero", name)])
            }
            _ => String::new(),
        };
        let (details, state_opt): (&str, Option<&str>) = if phase == GamePhase::Hideout {
            let s = if show_party { Some("In a Party") } else { None };
            (game_status.as_str(), s)
        } else if top_line.is_empty() {
            (game_status.as_str(), None)
        } else {
            (top_line.as_str(), Some(game_status.as_str()))
        };

        info!(
            "[rpc] phase={:?} hero={} details=\"{}\" state=\"{}\" party={} account={} statlocker={}",
            phase,
            hero_key.as_deref().unwrap_or("none"),
            details,
            state_opt.unwrap_or("none"),
            party_size,
            account_id.map_or("none".to_string(), |id| id.to_string()),
            if shared.show_statlocker_button.load(Ordering::Relaxed) {
                if account_id.is_some() { "enabled" } else { "awaiting-id" }
            } else {
                "disabled"
            }
        );

        let elapsed_start = Some(rpc_start_time);
        let party = if show_party { Some(party_size) } else { None };
        let act = build_activity(
            details,
            effective_hero_data,
            state_opt,
            elapsed_start,
            party,
            &cfg.images,
            StatlockerOpts { account_id, show_button: shared.show_statlocker_button.load(Ordering::Relaxed) },
        );

        match client.set_activity(act) {
            Ok(_) => {
                last_state = Some(current);
            }
            Err(e) => {
                warn!("[rpc] set_activity error: {e}. Discord may have closed. Reconnecting...");
                let _ = client.reconnect();
            }
        }

        thread::sleep(update_interval);
    }
}

/// How the game gets started when the app launches.
enum LaunchMode {
    /// Don't start the game.
    None,
    /// Start it through `steam -applaunch`.
    Steam,
    /// Run the command Steam passed in after `--` (from `%command%` in launch options).
    Command(Vec<String>),
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // Everything after `--` is the game command, so our own flags are only read from before it.
    let (args, game_command) = match args.iter().position(|a| a == "--") {
        Some(i) => (&args[..i], &args[i + 1..]),
        None => (&args[..], &[][..]),
    };
    let has_flag = |flag: &str| args.iter().any(|a| a == flag);

    if has_flag("--generate-config") {
        std::fs::write("config.toml", config::DEFAULT_TOML).expect("failed to write config.toml");
        return;
    }

    logger::init();

    // Loaded before the update check so auto_update is known by then.
    let cfg = config::load();
    info!("[config] Loaded from config.toml");

    let shared = Arc::new(config::SharedBools::from_config(&cfg));

    // Debug-only: --simulate-update fakes the full update flow then re-execs.
    #[cfg(all(debug_assertions, feature = "self-update"))]
    if has_flag("--simulate-update") {
        updater::simulate_update(cfg.general.auto_update);
    }

    // Check for updates before acquiring the instance lock.
    // If an update is applied: on Linux exec() replaces this process in-place;
    // on Windows we exit before the port is ever bound — so no lock conflicts.
    #[cfg(feature = "self-update")]
    updater::check_on_startup(cfg.general.auto_update);

    let instance_lock = try_acquire_single_instance_lock();

    let no_launch_flag = has_flag("--no-launch");
    let launch_mode = if has_flag("--launch-with-command") {
        if game_command.is_empty() {
            warn!("[deadlock-rpc] --launch-with-command needs a command after --, e.g. -- %command%. Exiting.");
            std::process::exit(1);
        }
        LaunchMode::Command(game_command.to_vec())
    } else if no_launch_flag || !cfg.general.launch_game_on_start {
        // --no-launch CLI flag always overrides auto_launch, even if config enables it.
        LaunchMode::None
    } else {
        LaunchMode::Steam
    };
    // Steam launch options are not a place for the shortcut prompt, so the command flow skips it.
    #[cfg(not(debug_assertions))]
    let no_shortcut = has_flag("--no-shortcut") || matches!(launch_mode, LaunchMode::Command(_));

    if instance_lock.is_none() {
        if let LaunchMode::Command(cmd) = &launch_mode {
            // Steam treats this process as the game, so stay alive until the game exits.
            info!("[deadlock-rpc] Another instance is running. Launching the game and waiting for it to exit.");
            if let Some(mut child) = launcher::launch_deadlock_with_command(cmd) {
                let _ = child.wait();
            }
        } else if !no_launch_flag {
            info!("[deadlock-rpc] Another instance is running — re-triggering launch (Steam may be updating).");
            launcher::launch_deadlock();
        } else {
            info!("[deadlock-rpc] Another instance is already running. Exiting.");
        }
        std::process::exit(0);
    }
    let _instance_lock = instance_lock;

    // Only install the shortcut in release builds so dev runs don't overwrite it with a debug path.
    #[cfg(not(debug_assertions))]
    if !no_shortcut {
        launcher::install_shortcut(&cfg);
    }

    match &launch_mode {
        LaunchMode::None => {}
        LaunchMode::Steam => launcher::launch_deadlock(),
        LaunchMode::Command(cmd) => {
            launcher::launch_deadlock_with_command(cmd);
        }
    }

    let log_path = steam::find_console_log(cfg.general.game_folder.as_deref());
    info!("[deadlock-rpc] Monitoring: {}", log_path.display());

    let state = Arc::new(Mutex::new(GameState::new()));

    {
        let state = Arc::clone(&state);
        let poll_ms = cfg.general.game_log_poll_interval_ms;
        thread::spawn(move || LogWatcher::new(log_path, poll_ms).run(state));
    }

    {
        let state = Arc::clone(&state);
        thread::spawn(move || process_watcher::ProcessWatcher::run(state));
    }

    {
        let state = Arc::clone(&state);
        let shared = Arc::clone(&shared);
        thread::spawn(move || run_rpc_loop(state, cfg, shared));
    }

    // Block the main thread on the tray icon for the lifetime of the process.
    // The only exit is the user clicking Quit, which calls process::exit.
    tray::run(Arc::clone(&shared));
}
