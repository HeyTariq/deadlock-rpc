use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // Ranked and HeroLabs reserved for future detection
pub enum MatchMode {
    Unknown,
    Standard,
    Ranked,
    StreetBrawl,
    BotMatch,
    TrainingRange,
    HeroLabs,
    Explore,
}

impl MatchMode {
    pub fn display(self) -> &'static str {
        match self {
            MatchMode::Unknown => "In Match",
            MatchMode::Standard => "Standard Match",
            MatchMode::Ranked => "Ranked Match",
            MatchMode::StreetBrawl => "Street Brawl",
            MatchMode::BotMatch => "Bot Match",
            MatchMode::TrainingRange => "Sandbox Mode",
            MatchMode::HeroLabs => "Hero Labs",
            MatchMode::Explore => "Exploring NYC",
        }
    }

    pub fn show_map_location(self) -> bool {
        matches!(self, MatchMode::Standard | MatchMode::Ranked | MatchMode::StreetBrawl | MatchMode::Unknown)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamePhase {
    NotRunning,
    MainMenu,
    Hideout,
    InQueue,
    MatchIntro,
    InMatch,
    PostMatch,
    Spectating,
}

impl GamePhase {
    // Whether the hero image and "Playing as" label should be shown for this phase.
    pub fn shows_hero(self) -> bool {
        !matches!(
            self,
            GamePhase::NotRunning | GamePhase::MainMenu | GamePhase::PostMatch | GamePhase::Spectating
        )
    }
}

// The hero's hideout text from the API, or the configured hideout status when there is none.
pub fn hideout_line(
    hideout_text: Option<&str>,
    hero_name: Option<&str>,
    cfg: &crate::config::StatusStrings,
) -> String {
    match hideout_text.filter(|t| !t.is_empty()) {
        Some(text) => text.to_string(),
        None => crate::config::apply_vars(&cfg.in_hideout, &[("hero", hero_name.unwrap_or(""))]),
    }
}

// Renders a match duration as a clock: "07:42", or "1:07:42" once past an hour.
// The value is computed at push time, so it is exact when sent and drifts by at most
// one presence refresh (see MIN_TIMER_REFRESH_SECS in main.rs) before the next push.
pub fn format_match_elapsed(d: std::time::Duration) -> String {
    let total = d.as_secs();
    let (hours, mins, secs) = (total / 3600, (total % 3600) / 60, total % 60);
    if hours > 0 {
        format!("{}:{:02}:{:02}", hours, mins, secs)
    } else {
        format!("{:02}:{:02}", mins, secs)
    }
}

pub struct GameState {
    pub phase: GamePhase,
    pub match_mode: MatchMode,
    pub hero_key: Option<String>,
    pub map_name: Option<String>,
    pub party_size: u8,
    // Set when the match actually starts, cleared whenever we leave the InMatch phase.
    pub match_started_at: Option<std::time::Instant>,

    // internal tracking
    pub(crate) hero_window_open: bool,
    pub(crate) hideout_loaded: bool,
    pub(crate) local_account_id: Option<u64>,
    pub(crate) party_id: Option<u64>,
    pub(crate) party_members: HashSet<u64>,
    // Members the hideout headcount proves exist but that no party event ever named.
    pub(crate) party_unknown_members: u8,
    pub(crate) pending_player_count: u32,
    // Whether the current server runs on this machine (127.0.0.1) rather than remotely.
    pub(crate) local_server: bool,
    // Set when the client starts a bot match, which then queues like any other match.
    pub(crate) bot_match_pending: bool,
}

impl GameState {
    pub fn new() -> Self {
        Self {
            phase: GamePhase::NotRunning,
            match_mode: MatchMode::Unknown,
            hero_key: None,
            map_name: None,
            party_size: 1,
            match_started_at: None,
            hero_window_open: true,
            hideout_loaded: false,
            local_account_id: None,
            party_id: None,
            party_members: HashSet::new(),
            party_unknown_members: 0,
            pending_player_count: 0,
            local_server: false,
            bot_match_pending: false,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn enter_hideout(&mut self) {
        self.phase = GamePhase::Hideout;
        self.match_started_at = None;
        self.hero_key = None;
        self.hero_window_open = true;
        self.hideout_loaded = false;
        self.bot_match_pending = false;
    }

    pub(crate) fn clear_party(&mut self) {
        self.party_id = None;
        self.party_members.clear();
        self.party_unknown_members = 0;
        self.party_size = 1;
    }

    fn recompute_party_size(&mut self) {
        let known = self.party_members.len().min(6) as u8;
        self.party_size = known.saturating_add(self.party_unknown_members).clamp(1, 6);
    }

    /// Ground truth from the shared hideout, which only party members can enter.
    /// Party events are the delta between two of these snapshots.
    pub(crate) fn apply_hideout_player_count(&mut self, count: u32) {
        let count = count.min(6) as u8;
        self.party_unknown_members = count.saturating_sub(self.party_members.len() as u8);
        self.recompute_party_size();
    }

    pub(crate) fn apply_party_event(&mut self, party_id: u64, event_name: &str, account_id: u64) {
        let ev = event_name.to_lowercase();
        let local = self.local_account_id.unwrap_or(u64::MAX);

        if ev.contains("joinedparty") {
            if account_id == local {
                // We joined a party that may already have members the GC never announces.
                self.party_id = Some(party_id);
                self.party_members = std::iter::once(account_id).collect();
                self.party_unknown_members = 1;
            } else {
                if self.party_id != Some(party_id) {
                    self.party_id = Some(party_id);
                    self.party_members.clear();
                    self.party_unknown_members = 0;
                    if self.local_account_id.is_some() {
                        self.party_members.insert(local);
                    }
                }
                self.party_members.insert(account_id);
            }
            self.recompute_party_size();
        } else if ev.contains("leftparty")
            || ev.contains("removedfromparty")
            || ev.contains("kickedfromparty")
        {
            if account_id == local {
                self.clear_party();
            } else {
                // Someone we never had a name for must be one of the unnamed members.
                if !self.party_members.remove(&account_id) {
                    self.party_unknown_members = self.party_unknown_members.saturating_sub(1);
                }
                self.recompute_party_size();
            }
        } else if ev.contains("disband") {
            self.clear_party();
        }
    }

    pub fn enter_main_menu(&mut self) {
        self.phase = GamePhase::MainMenu;
        self.match_started_at = None;
    }

    pub fn enter_queue(&mut self) {
        self.phase = GamePhase::InQueue;
        self.match_started_at = None;
    }

    pub fn leave_queue(&mut self) {
        self.phase = GamePhase::Hideout;
    }

    pub fn enter_match_intro(&mut self) {
        self.phase = GamePhase::MatchIntro;
        self.match_started_at = None;
        self.match_mode = MatchMode::Unknown;
        self.hero_key = None;
        self.hero_window_open = true;
        self.pending_player_count = 0;
    }

    pub fn start_match(&mut self) {
        // Guard against repeated "game in progress" signals restarting the clock.
        if self.phase != GamePhase::InMatch || self.match_started_at.is_none() {
            self.match_started_at = Some(std::time::Instant::now());
        }
        self.phase = GamePhase::InMatch;
    }

    // Entering a match from a map load. Starts the clock as a fallback for logs with no
    // GameInProgress line; MatchIntro then GameInProgress still restart it at the real start.
    pub fn enter_match(&mut self) {
        if self.match_started_at.is_none() {
            self.match_started_at = Some(std::time::Instant::now());
        }
        self.phase = GamePhase::InMatch;
        self.prepare_match_hero_tracking();
        self.hideout_loaded = false;
    }

    pub fn end_match(&mut self) {
        self.phase = GamePhase::PostMatch;
        self.match_started_at = None;
    }

    pub fn enter_spectating(&mut self) {
        self.phase = GamePhase::Spectating;
        self.match_started_at = None;
    }

    // How long the current match has been running, or None outside of an active match.
    pub fn match_elapsed(&self) -> Option<std::time::Duration> {
        if self.phase != GamePhase::InMatch {
            return None;
        }
        self.match_started_at.map(|t| t.elapsed())
    }

    pub fn prepare_match_hero_tracking(&mut self) {
        self.hero_key = None;
        self.hero_window_open = true;
    }

    // Returns the Discord presence status line for the current phase.
    //
    // - `hideout_text`: hero-specific text from the API (takes priority in Hideout phase).
    // - `hero_name`: display name of the current hero (used as `{hero}` variable).
    // - `cfg`: per-phase string templates from the loaded config.
    // - `timer`: formatted match duration (used as `{timer}`, appended if the template omits it).
    pub fn presence_status(
        &self,
        hideout_text: Option<&str>,
        hero_name: Option<&str>,
        timer: Option<&str>,
        cfg: &crate::config::StatusStrings,
    ) -> String {
        use crate::config::apply_vars;
        match self.phase {
            GamePhase::NotRunning => cfg.game_not_running.clone(),
            GamePhase::MainMenu => cfg.in_main_menu.clone(),
            GamePhase::Hideout => hideout_line(hideout_text, hero_name, cfg),
            GamePhase::InQueue => cfg.in_matchmaking.clone(),
            GamePhase::MatchIntro => {
                if self.match_mode == MatchMode::Unknown {
                    // Drop the mode and the separator left around it: "Loading into Match".
                    apply_vars(&cfg.loading_into_match, &[("mode", "")])
                        .trim_matches(|c: char| c.is_whitespace() || c == '-')
                        .to_string()
                } else {
                    apply_vars(&cfg.loading_into_match, &[("mode", self.match_mode.display())])
                }
            }
            GamePhase::InMatch => {
                let mode = self.match_mode.display();
                let uses_template = self.match_mode.show_map_location();
                let mut status = if uses_template {
                    apply_vars(
                        &cfg.in_match,
                        &[
                            ("mode", mode),
                            ("location", &cfg.match_location_label),
                            ("timer", timer.unwrap_or("")),
                        ],
                    )
                } else {
                    mode.to_string()
                };
                // Templates written before {timer} existed still get the timer, appended.
                let placed = uses_template && cfg.in_match.contains("{timer}");
                if let Some(t) = timer.filter(|_| !placed) {
                    status = format!("{status} - {t}");
                }
                status
            }
            GamePhase::PostMatch => cfg.post_match.clone(),
            GamePhase::Spectating => cfg.spectating.clone(),
        }
    }

    pub fn apply_hero_signal(&mut self, hero_key: &str) {
        if self.phase == GamePhase::Spectating {
            return;
        }

        match self.phase {
            GamePhase::MatchIntro | GamePhase::InMatch => {
                let free_swap = matches!(self.match_mode, MatchMode::TrainingRange | MatchMode::HeroLabs);
                if !free_swap {
                    if let Some(ref current) = self.hero_key {
                        if hero_key != current.as_str() {
                            return; // hero locked in, ignore a different hero
                        }
                    } else if !self.hero_window_open {
                        return;
                    }
                }
                self.hero_key = Some(hero_key.to_string());
                self.hero_window_open = false;
            }
            GamePhase::Hideout => {
                self.hero_key = Some(hero_key.to_string());
            }
            GamePhase::MainMenu | GamePhase::PostMatch => {}
            _ => {
                self.hero_key = Some(hero_key.to_string());
            }
        }
    }
}



#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn enter_match_starts_clock() {
        let mut gs = GameState::new();
        gs.enter_hideout();
        assert!(gs.match_elapsed().is_none());
        gs.enter_match();
        assert!(gs.match_elapsed().is_some());
    }

    #[test]
    fn repeated_enter_match_keeps_clock() {
        let mut gs = GameState::new();
        gs.enter_match();
        let first = gs.match_started_at;
        gs.enter_match();
        assert_eq!(gs.match_started_at, first);
    }

    #[test]
    fn end_match_clears_timer() {
        let mut gs = GameState::new();
        gs.enter_match();
        gs.end_match();
        assert!(gs.match_elapsed().is_none());
        let cfg = crate::config::Config::default().presence.status;
        let status = gs.presence_status(None, None, None, &cfg);
        assert_eq!(status, cfg.post_match);
    }

    #[test]
    fn intro_then_in_progress_starts_clock() {
        let mut gs = GameState::new();
        gs.enter_match_intro();
        assert!(gs.match_elapsed().is_none());
        gs.start_match();
        assert!(gs.match_elapsed().is_some());
    }

    #[test]
    fn formats_elapsed_as_clock() {
        assert_eq!(format_match_elapsed(Duration::from_secs(7 * 60 + 42)), "07:42");
        assert_eq!(format_match_elapsed(Duration::from_secs(3600 + 7 * 60 + 42)), "1:07:42");
    }
}
