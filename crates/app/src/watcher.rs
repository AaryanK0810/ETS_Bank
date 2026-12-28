use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

/// Watches the active ETS2 save directory for updates to `game.sii` (e.g., when the player
/// presses Quick Save), while ignoring writes performed by ETS2 Bank itself.
pub struct SaveWatcher {
    _watcher: Option<RecommendedWatcher>,
    watched_dir: Option<PathBuf>,
    rx: Receiver<()>,
    ignore_until: Instant,
    last_event_at: Option<Instant>,
}

impl SaveWatcher {
    pub fn new() -> Self {
        let (_tx, rx) = mpsc::channel();
        Self {
            _watcher: None,
            watched_dir: None,
            rx,
            ignore_until: Instant::now(),
            last_event_at: None,
        }
    }

    /// Marks the next ~1.5 seconds of file events as self-inflicted (from our own edits).
    pub fn suppress_self_write(&mut self) {
        self.ignore_until = Instant::now() + Duration::from_millis(1500);
        self.last_event_at = None;
        while self.rx.try_recv().is_ok() {}
    }

    /// Starts (or updates) watching the parent folder of `game_sii_path`.
    pub fn watch_save_file(&mut self, game_sii_path: &Path, egui_ctx: egui::Context) {
        let Some(parent) = game_sii_path.parent().map(Path::to_path_buf) else {
            return;
        };
        if self.watched_dir.as_ref() == Some(&parent) {
            return;
        }

        let (tx, rx) = mpsc::channel();
        let target_name = game_sii_path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();

        let watcher_res = RecommendedWatcher::new(
            move |res: Result<Event, notify::Error>| {
                if let Ok(event) = res {
                    let touches_save = event.paths.iter().any(|p| {
                        p.file_name()
                            .map(|n| n == target_name)
                            .unwrap_or(false)
                    });
                    if touches_save {
                        let _ = tx.send(());
                        egui_ctx.request_repaint();
                    }
                }
            },
            Config::default(),
        );

        match watcher_res {
            Ok(mut watcher) => {
                if watcher.watch(&parent, RecursiveMode::NonRecursive).is_ok() {
                    self._watcher = Some(watcher);
                    self.watched_dir = Some(parent);
                    self.rx = rx;
                }
            }
            Err(_) => {
                self._watcher = None;
                self.watched_dir = None;
            }
        }
    }

    /// Returns `true` once a debounced external save write (e.g., player pressed Quick Save) settles.
    pub fn poll_external_save(&mut self) -> bool {
        let now = Instant::now();
        let mut saw_event = false;
        while self.rx.try_recv().is_ok() {
            if now >= self.ignore_until {
                saw_event = true;
            }
        }

        if saw_event {
            self.last_event_at = Some(now);
            return false;
        }

        // Wait 350ms after last write event so ETS2 finishes flushing game.sii cleanly.
        if let Some(last) = self.last_event_at {
            if now.duration_since(last) >= Duration::from_millis(350) {
                self.last_event_at = None;
                return true;
            }
        }

        false
    }
}
