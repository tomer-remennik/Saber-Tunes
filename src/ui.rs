use crate::config::{self, Config, Fade, Repeat, SortBy};
use crate::covers::Covers;
use crate::icons::{self, Icon};
use crate::library::{self, Index, Song};
use crate::merge::Groups;
use crate::player::{Cmd, Handle, State};
use crate::playlists::Playlist;
use crate::sound::{self, Pair};
use eframe::egui::{
    self, Align2, Color32, FontFamily, FontId, Key, Modifiers, Rect, Response, RichText, Sense, Stroke, Ui, Vec2,
    pos2, text::{LayoutJob, TextFormat, TextWrapping}, vec2,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

const BG: Color32 = Color32::from_rgb(16, 16, 20);
const BAR: Color32 = Color32::from_rgb(9, 9, 12);
const SIDE: Color32 = Color32::from_rgb(11, 11, 14);
const HOVER: Color32 = Color32::from_rgb(32, 32, 39);
const FIELD: Color32 = Color32::from_rgb(30, 30, 37);
const TRACK: Color32 = Color32::from_rgb(66, 66, 76);
const TEXT: Color32 = Color32::from_rgb(244, 244, 247);
const DIM: Color32 = Color32::from_rgb(166, 166, 178);
const ACCENT: Color32 = Color32::from_rgb(255, 70, 98);

const ROW: f32 = 56.0;
const PAD: f32 = 20.0;
const SIDEBAR: f32 = 250.0;

/// Songs being compared by sound, in the background.
struct Compare {
    updates: Receiver<(usize, usize, Option<Vec<Pair>>)>,
    stop: Arc<AtomicBool>,
    done: usize,
    todo: usize,
}

impl Drop for Compare {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

enum Scan {
    Progress(usize),
    Done(Result<Index, String>),
}

/// What is typed in the settings window; nothing applies until Save.
struct Settings {
    folder: String,
    /// The folder as it was when the window opened.
    old_folder: String,
    problem: Option<String>,
    fading: bool,
    /// `Auto` or `Fixed`, kept even while fading is switched off.
    kind: Fade,
    secs: f32,
    overlap: f32,
    merge: bool,
}

pub struct App {
    config: Config,
    player: Handle,
    thread: Option<std::thread::JoinHandle<()>>,
    covers: Covers,
    /// Everything that's downloaded.
    library: Vec<Arc<Song>>,
    /// Which maps are of the same song.
    groups: Groups,
    /// Maps that sound the same, as far as they've been compared.
    pairs: Vec<Pair>,
    compare: Option<Compare>,
    /// Playlists, with how many of their songs are downloaded.
    playlists: Vec<(Playlist, usize)>,
    /// Show the playlist in its own order rather than by a column.
    playlist_order: bool,
    /// The chosen playlist or everything, sorted as shown. This is what plays.
    songs: Vec<Arc<Song>>,
    /// Number of songs outside any playlist.
    all: usize,
    /// How many maps `songs` was made from.
    maps: usize,
    /// Indices into `songs` that match the search.
    shown: Vec<usize>,
    total_secs: f64,
    search: String,
    scan: Option<Receiver<Scan>>,
    scanned: usize,
    scan_error: Option<String>,
    media_error: Option<String>,
    folder_dialog: Option<Receiver<Option<PathBuf>>>,
    /// The settings window, while it is open.
    settings: Option<Settings>,
    /// Seek bar position while it is being dragged.
    seeking: Option<f32>,
    muted_from: Option<f32>,
    scroll_to_current: bool,
    scroll_to_top: bool,
    restore: bool,
    dirty_since: Option<Instant>,
    window_title: String,
    focused: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, config: Config, player: Handle, thread: std::thread::JoinHandle<()>, media_error: Option<String>) -> Self {
        style(&cc.egui_ctx);
        let index = Index::load(&config::dir().join("library.json"));
        let mut app = Self {
            covers: Covers::new(&cc.egui_ctx),
            player, media_error,
            thread: Some(thread),
            library: vec![], groups: Groups::default(), pairs: sound::known_pairs(&config::dir()), compare: None, all: 0, maps: 0, playlists: vec![], playlist_order: true, songs: vec![], shown: vec![], total_secs: 0.0,
            search: String::new(), scan: None, scanned: 0, scan_error: None, folder_dialog: None, settings: None,
            seeking: None, muted_from: None,
            scroll_to_current: false, scroll_to_top: false, restore: true, dirty_since: None,
            window_title: String::new(),
            focused: false,
            config,
        };
        if app.config.songs_folder.is_none() {
            app.config.songs_folder = library::detect();
        }
        if let Some(root) = app.config.songs_folder.clone() {
            if let Some(index) = index.filter(|i| i.root == root) {
                app.use_index(index);
            }
            app.start_scan(&cc.egui_ctx, false);
        }
        app
    }

    fn use_index(&mut self, index: Index) {
        self.library = index.songs();
        self.playlists = index.playlists.into_iter().map(|p| (p, 0)).collect();
        self.regroup();
        if self.restore && !self.library.is_empty() {
            self.restore = false;
            if let Some(last) = &self.config.last_song
                && let Some(song) = self.library.iter().find(|s| s.audio == *last)
            {
                // The merged entry, but playing the same audio as before.
                let shown = self.songs.iter().find(|s| s.is(song));
                let song = shown.map_or(song.clone(), |s| Arc::new(Song { audio: song.audio.clone(), ..Song::clone(s) }));
                self.player.send(Cmd::Cue(song, self.config.last_position));
                self.scroll_to_current = true;
            }
        }
    }

    fn playlist(&self) -> Option<&Playlist> {
        let path = self.config.playlist.as_ref()?;
        self.playlists.iter().map(|(p, _)| p).find(|p| p.path == *path)
    }

    /// Work out which maps belong together, and everything that follows from it.
    fn regroup(&mut self) {
        self.groups = if self.config.merge { Groups::find(&self.library, &self.pairs) } else { Groups::default() };
        self.all = self.groups.merge(self.library.clone()).len();
        let by_hash = self.by_hash();
        let counts: Vec<usize> = self.playlists.iter().map(|(p, _)| self.groups.merge(pick(p, &by_hash)).len()).collect();
        for ((_, n), count) in self.playlists.iter_mut().zip(counts) {
            *n = count;
        }
        self.gather();
    }

    fn by_hash(&self) -> HashMap<String, Arc<Song>> {
        self.library.iter().map(|s| (s.hash.clone(), s.clone())).collect()
    }

    /// Compare songs we haven't heard yet, unless that's already going on.
    fn start_compare(&mut self, ctx: &egui::Context) {
        if !self.config.merge || self.library.is_empty() || self.compare.is_some() {
            return;
        }
        let (tx, updates) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (songs, stopped, ctx) = (self.library.clone(), stop.clone(), ctx.clone());
        self.compare = Some(Compare { updates, stop, done: 0, todo: 0 });
        std::thread::spawn(move || {
            let tx = std::sync::Mutex::new(tx);
            sound::update(&config::dir(), &songs, &stopped, |done, todo, pairs| {
                let news = pairs.is_some();
                let _ = tx.lock().unwrap().send((done, todo, pairs));
                if news || done % 25 == 0 {
                    ctx.request_repaint();
                }
            });
            // Hanging up tells the window we're finished.
            drop(tx);
            ctx.request_repaint();
        });
    }

    /// Collect the songs of the chosen playlist (or all of them).
    fn gather(&mut self) {
        let maps = match self.playlist() {
            None => self.library.clone(),
            Some(list) => pick(list, &self.by_hash()),
        };
        self.maps = maps.len();
        self.songs = self.groups.merge(maps);
        self.total_secs = self.songs.iter().map(|s| s.secs as f64).sum();
        self.resort();
    }

    fn choose_playlist(&mut self, path: Option<PathBuf>) {
        self.config.playlist = path;
        self.playlist_order = true;
        self.search.clear();
        self.gather();
        self.scroll_to_top = true;
        self.touch();
    }

    fn start_scan(&mut self, ctx: &egui::Context, everything: bool) {
        let Some(root) = self.config.songs_folder.clone() else { return };
        let (tx, rx): (Sender<Scan>, _) = channel();
        self.scan = Some(rx);
        self.scanned = 0;
        self.scan_error = None;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let file = config::dir().join("library.json");
            let old = if everything { None } else { Index::load(&file) };
            let result = library::scan_index(&root, old.as_ref(), |n| {
                let _ = tx.send(Scan::Progress(n));
                ctx.request_repaint();
            });
            if let Ok(index) = &result {
                index.save(&file);
            }
            let _ = tx.send(Scan::Done(result.map_err(|e| format!("Can't read {}: {e}", root.display()))));
            ctx.request_repaint();
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let mut pairs = None;
        if let Some(c) = &mut self.compare {
            loop {
                match c.updates.try_recv() {
                    Ok((done, todo, found)) => {
                        (c.done, c.todo) = (done, todo);
                        pairs = found.or(pairs);
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(_) => {
                        self.compare = None;
                        break;
                    }
                }
            }
        }
        if let Some(pairs) = pairs
            && pairs.len() != self.pairs.len()
        {
            self.pairs = pairs;
            self.regroup();
        }
        let mut finished = None;
        if let Some(rx) = &self.scan {
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    Scan::Progress(n) => self.scanned = n,
                    Scan::Done(r) => finished = Some(r),
                }
            }
        }
        if let Some(result) = finished {
            self.scan = None;
            match result {
                Ok(index) => {
                    self.use_index(index);
                    // Start over if songs came or went.
                    self.compare = None;
                    self.start_compare(ctx);
                }
                Err(e) => self.scan_error = Some(e),
            }
        }
        if let Some(rx) = &self.folder_dialog
            && let Ok(picked) = rx.try_recv()
        {
            self.folder_dialog = None;
            if let Some(folder) = picked {
                if self.settings.is_none() {
                    self.open_settings();
                }
                if let Some(settings) = &mut self.settings {
                    settings.folder = folder.display().to_string();
                    settings.problem = None;
                }
            }
        }
    }

    fn pick_folder(&mut self, ctx: &egui::Context) {
        if self.folder_dialog.is_some() {
            return;
        }
        let (tx, rx) = channel();
        self.folder_dialog = Some(rx);
        let start = self.config.songs_folder.as_deref().map(|f| library::game_folder(f).to_path_buf());
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title("Choose your Beat Saber folder");
            if let Some(dir) = start {
                dialog = dialog.set_directory(dir);
            }
            let _ = tx.send(dialog.pick_folder());
            ctx.request_repaint();
        });
    }

    fn resort(&mut self) {
        if self.playlist_order && self.playlist().is_some() {
            // `gather` left them in playlist order.
            self.player.send(Cmd::Order(self.songs.clone()));
            return self.filter();
        }
        let desc = self.config.descending;
        let by_title = |s: &Arc<Song>| (s.title.to_lowercase(), s.artist.to_lowercase(), s.audio.clone());
        self.songs.sort_by_cached_key(by_title);
        match self.config.sort {
            SortBy::Title => {}
            SortBy::Mapper => self.songs.sort_by_cached_key(|s| s.mapper.to_lowercase()),
            SortBy::Added => self.songs.sort_by_key(|s| s.added),
            SortBy::Length => self.songs.sort_by(|a, b| a.secs.total_cmp(&b.secs)),
        }
        if desc {
            self.songs.reverse();
        }
        self.player.send(Cmd::Order(self.songs.clone()));
        self.filter();
    }

    fn filter(&mut self) {
        let needle = self.search.to_lowercase();
        let words: Vec<&str> = needle.split_whitespace().collect();
        self.shown = (0..self.songs.len()).filter(|&i| words.iter().all(|w| self.songs[i].haystack.contains(w))).collect();
    }

    /// Remember to save the settings shortly.
    fn touch(&mut self) {
        self.dirty_since.get_or_insert_with(Instant::now);
    }

    fn save(&mut self, state: &State) {
        self.dirty_since = None;
        if let Some(song) = &state.song {
            self.config.last_song = Some(song.audio.clone());
            self.config.last_position = state.position();
        }
        self.config.save();
    }

    fn set_volume(&mut self, v: f32) {
        self.config.volume = v.clamp(0.0, 1.0);
        self.player.send(Cmd::Volume(self.config.volume));
        self.touch();
    }

    fn toggle_mute(&mut self) {
        match self.muted_from.take() {
            Some(v) if self.config.volume == 0.0 => self.set_volume(v),
            _ => {
                self.muted_from = Some(self.config.volume.max(0.1));
                self.set_volume(0.0);
            }
        }
    }

    fn toggle_shuffle(&mut self) {
        self.config.shuffle = !self.config.shuffle;
        self.player.send(Cmd::Shuffle(self.config.shuffle));
        self.touch();
    }

    fn cycle_repeat(&mut self) {
        self.config.repeat = match self.config.repeat {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        };
        self.player.send(Cmd::Repeat(self.config.repeat));
        self.touch();
    }

    fn shortcuts(&mut self, ctx: &egui::Context, search: egui::Id) {
        if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::F)) {
            ctx.memory_mut(|m| m.request_focus(search));
        }
        if !self.search.is_empty() && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.search.clear();
            self.filter();
            self.scroll_to_current = true;
            ctx.memory_mut(|m| m.surrender_focus(search));
        }
        if ctx.memory(|m| m.has_focus(search)) {
            return;
        }
        let key = |m, k| ctx.input_mut(|i| i.consume_key(m, k));
        if key(Modifiers::CTRL, Key::ArrowRight) {
            self.player.send(Cmd::Next);
        }
        if key(Modifiers::CTRL, Key::ArrowLeft) {
            self.player.send(Cmd::Previous);
        }
        if key(Modifiers::NONE, Key::Space) {
            self.player.send(Cmd::Toggle);
        }
        if key(Modifiers::NONE, Key::ArrowRight) {
            self.player.send(Cmd::SeekBy(5.0));
        }
        if key(Modifiers::NONE, Key::ArrowLeft) {
            self.player.send(Cmd::SeekBy(-5.0));
        }
        if key(Modifiers::NONE, Key::ArrowUp) {
            self.set_volume(self.config.volume + 0.05);
        }
        if key(Modifiers::NONE, Key::ArrowDown) {
            self.set_volume(self.config.volume - 0.05);
        }
        if key(Modifiers::NONE, Key::M) {
            self.toggle_mute();
        }
        if key(Modifiers::NONE, Key::S) {
            self.toggle_shuffle();
        }
        if key(Modifiers::NONE, Key::L) {
            self.cycle_repeat();
        }
    }

    fn header(&mut self, ui: &mut Ui, search_id: egui::Id) {
        let row = ui.max_rect();
        let left = row.left() + PAD;
        let p = ui.painter().clone();
        let name = self.playlist().map_or("All songs".to_string(), |l| l.title.clone());
        let missing = self.playlist().map_or(0, |l| l.hashes.len().saturating_sub(self.maps));

        let count = if self.scan.is_some() && self.songs.is_empty() {
            format!("Reading songs… {}", self.scanned)
        } else if !self.search.trim().is_empty() {
            format!("{} of {} songs", commas(self.shown.len()), commas(self.songs.len()))
        } else {
            let mut text = format!("{} song{}, {}", commas(self.songs.len()), if self.songs.len() == 1 { "" } else { "s" }, span(self.total_secs));
            if let Some(c) = self.compare.as_ref().filter(|c| c.todo > 20) {
                text += &format!(" (finding duplicates, {}%)", c.done * 100 / c.todo);
            } else if missing > 0 {
                text += &format!(" ({} more not downloaded)", commas(missing));
            }
            text
        };
        

        // Right side: search, rescan, folder.
        let cy = row.top() + 42.0;
        let mut x = row.right() - PAD - 16.0;
        if icon_button(ui, "settings", pos2(x, cy), 32.0, 17.0, Icon::Settings, DIM, "Settings").clicked() {
            self.open_settings();
        }
        x -= 36.0;
        let busy = self.scan.is_some();
        let hint = if busy { "Looking for new songs…" } else { "Rescan songs" };
        if icon_button(ui, "rescan", pos2(x, cy), 32.0, 17.0, Icon::Refresh, if busy { ACCENT } else { DIM }, hint).clicked() && !busy {
            self.start_scan(ui.ctx(), true);
        }
        let width = (row.width() * 0.34).clamp(170.0, 340.0);
        let field = Rect::from_min_max(pos2(x - 26.0 - width, cy - 18.0), pos2(x - 26.0, cy + 18.0));
        let room = field.left() - left - 20.0;
        job(ui, LayoutJob::simple_singleline(name, bold(26.0), TEXT), left, row.top() + 34.0, room);
        line(ui, &count, left, row.top() + 61.0, room, 13.0, DIM);
        p.rect_filled(field, 18.0, FIELD);
        icons::draw(&p, Icon::Search, field.left_center() + vec2(19.0, 0.0), 15.0, DIM);
        let text = Rect::from_min_max(field.min + vec2(36.0, 0.0), field.max - vec2(34.0, 0.0));
        let edit = ui.put(
            text,
            egui::TextEdit::singleline(&mut self.search)
                .id(search_id)
                .hint_text(RichText::new("Search title, artist or mapper").color(DIM))
                .frame(egui::Frame::NONE)
                .align(egui::Align2::LEFT_CENTER)
                .text_color(TEXT)
                .font(FontId::proportional(14.0))
                .desired_width(text.width()),
        );
        if edit.has_focus() {
            p.rect_stroke(field, 18.0, Stroke::new(1.5, TRACK), egui::StrokeKind::Inside);
        }
        if edit.changed() {
            self.filter();
            self.scroll_to_top = true;
        }
        if !self.search.is_empty()
            && icon_button(ui, "clear", field.right_center() - vec2(18.0, 0.0), 26.0, 13.0, Icon::Close, DIM, "Clear search").clicked()
        {
            self.search.clear();
            self.filter();
            self.scroll_to_current = true;
        }
    }

    fn columns(&mut self, ui: &mut Ui) {
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
        // The rows below leave room for the scroll bar.
        let scroll = ui.spacing().scroll.allocated_width();
        let c = Columns::of(row.with_max_x(row.right() - scroll));
        let heads = [
            (SortBy::Title, "Title", c.title, Align2::LEFT_CENTER),
            (SortBy::Mapper, "Mapper", c.mapper, Align2::LEFT_CENTER),
            (SortBy::Added, "Added", c.added, Align2::LEFT_CENTER),
            (SortBy::Length, "Length", c.length, Align2::RIGHT_CENTER),
        ];
        let own_order = self.playlist_order && self.playlist().is_some();
        if self.playlist().is_some() {
            let r = Rect::from_center_size(c.number.center(), vec2(30.0, 26.0));
            let resp = ui.interact(r, ui.scope_id().with("own order"), Sense::click());
            label_for(&resp, "Playlist order");
            let color = if own_order { ACCENT } else if resp.hovered() { TEXT } else { DIM };
            ui.painter().text(r.center(), Align2::CENTER_CENTER, "#", FontId::proportional(12.5), color);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Playlist order").clicked() {
                self.playlist_order = true;
                self.gather();
                self.scroll_to_top = true;
            }
        }
        for (by, name, rect, align) in heads {
            if rect.width() < 1.0 {
                continue;
            }
            let active = self.config.sort == by && !own_order;
            let anchor = align.pos_in_rect(&rect);
            let galley = ui.painter().layout_no_wrap(name.into(), FontId::proportional(12.5), Color32::PLACEHOLDER);
            let r = align.anchor_size(anchor, galley.size());
            let resp = ui.interact(r.expand2(vec2(8.0, 7.0)), ui.scope_id().with(name), Sense::click());
            label_for(&resp, &format!("Sort by {name}"));
            let color = if active || resp.hovered() { TEXT } else { DIM };
            ui.painter().galley(r.min, galley, color);
            if active {
                let x = if align == Align2::RIGHT_CENTER { r.left() - 9.0 } else { r.right() + 9.0 };
                let d = if self.config.descending { 2.5 } else { -2.5 };
                ui.painter().add(egui::Shape::convex_polygon(
                    vec![pos2(x - 4.0, r.center().y - d), pos2(x + 4.0, r.center().y - d), pos2(x, r.center().y + d)],
                    ACCENT,
                    Stroke::NONE,
                ));
            }
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                if active {
                    self.config.descending = !self.config.descending;
                } else {
                    self.config.sort = by;
                    self.config.descending = by == SortBy::Added;
                }
                self.playlist_order = false;
                self.resort();
                self.scroll_to_top = true;
                self.touch();
            }
        }
        ui.painter().hline(row.x_range().shrink(PAD), row.bottom(), Stroke::new(1.0, Color32::from_white_alpha(18)));
    }

    /// With merging off, copies of the playing song are songs of their own.
    fn is_current(&self, state: &State, song: &Song) -> bool {
        state.song.as_ref().is_some_and(|c| c.audio == song.audio || (self.config.merge && c.is(song)))
    }

    fn list(&mut self, ui: &mut Ui, state: &State) {
        if self.shown.is_empty() {
            return self.empty(ui);
        }
        let mut area = egui::ScrollArea::vertical().id_salt("songs").auto_shrink(false);
        if std::mem::take(&mut self.scroll_to_top) {
            area = area.vertical_scroll_offset(0.0);
        }
        if std::mem::take(&mut self.scroll_to_current)
            && let Some(row) = self.shown.iter().position(|&i| self.is_current(state, &self.songs[i]))
        {
            area = area.vertical_scroll_offset((row as f32 * ROW - ui.available_height() / 2.0 + ROW / 2.0).max(0.0));
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let time = ui.input(|i| i.time);
        area.show_rows(ui, ROW, self.shown.len(), |ui, range| {
            for n in range {
                let song = self.songs[self.shown[n]].clone();
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                label_for(&resp, &format!("{} by {}", song.title, song.artist));
                let here = self.is_current(state, &song);
                let c = Columns::of(rect);
                let hot = resp.hovered();
                if hot {
                    ui.painter().rect_filled(rect.shrink2(vec2(PAD - 10.0, 1.0)), 6.0, HOVER);
                }
                let mid = c.number.center();
                if hot {
                    let icon = if here && state.playing { Icon::Pause } else { Icon::Play };
                    icons::draw(ui.painter(), icon, mid, 15.0, TEXT);
                } else if here {
                    icons::equalizer(ui.painter(), mid, state.playing.then_some(time), ACCENT);
                } else {
                    ui.painter().text(mid, Align2::CENTER_CENTER, n + 1, FontId::proportional(12.5), DIM);
                }

                let art = Rect::from_min_size(pos2(c.title.left(), rect.center().y - 20.0), Vec2::splat(40.0));
                cover(ui, &mut self.covers, &song, art, 4.0);
                let text = Rect::from_min_max(pos2(art.right() + 12.0, rect.top()), pos2(c.title.right() - 16.0, rect.bottom()));
                title(ui, &song, text.left(), rect.center().y - 9.0, text.width(), 14.5, if here { ACCENT } else { TEXT });
                line(ui, &song.artist, text.left(), rect.center().y + 11.0, text.width(), 12.5, DIM);
                if c.mapper.width() > 1.0 {
                    line(ui, &song.mapper, c.mapper.left(), rect.center().y, c.mapper.width() - 16.0, 13.0, DIM);
                }
                if c.added.width() > 1.0 {
                    line(ui, &date(song.added), c.added.left(), rect.center().y, c.added.width(), 13.0, DIM);
                }
                let length = if song.secs > 0.0 { clock(song.secs) } else { "–".into() };
                ui.painter().text(c.length.right_center(), Align2::RIGHT_CENTER, length, FontId::proportional(13.0), DIM);

                let mut resp = resp;
                if song.copies.len() > 1 && ui.rect_contains_pointer(c.mapper) {
                    resp = resp.on_hover_text(format!("{} maps by {}", song.copies.len(), song.mapper));
                }
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.player.send(if here { Cmd::Toggle } else { Cmd::PlaySong(song) });
                }
            }
        });
    }

    fn empty(&mut self, ui: &mut Ui) {
        let (head, body, button) = if self.scan.is_some() {
            ("Reading your songs".to_string(), "This takes a moment the first time.".to_string(), false)
        } else if let Some(e) = &self.scan_error {
            ("That folder can't be read".into(), e.clone(), true)
        } else if !self.search.trim().is_empty() && !self.songs.is_empty() {
            (format!("Nothing matches \"{}\"", self.search.trim()), "Try fewer words, or part of a name.".into(), false)
        } else if self.playlist().is_some() {
            ("Nothing to play here".into(), "None of this playlist's songs are downloaded.".into(), false)
        } else if let Some(dir) = &self.config.songs_folder {
            ("No songs here".into(), format!("{} has no playable maps.", dir.display()), true)
        } else {
            ("Where are your songs?".into(), "Tell SaberTunes where Beat Saber is installed.".into(), true)
        };
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.3).max(20.0));
            ui.label(RichText::new(head).font(bold(20.0)).color(TEXT));
            ui.add_space(6.0);
            ui.label(RichText::new(body).size(14.0).color(DIM));
            ui.add_space(16.0);
            if button {
                let b = egui::Button::new(RichText::new("Open settings").font(bold(14.0)).color(Color32::BLACK)).fill(TEXT).corner_radius(18.0).min_size(vec2(140.0, 36.0));
                if ui.add(b).clicked() {
                    self.open_settings();
                }
            }
        });
    }

    fn open_settings(&mut self) {
        let folder = self.config.songs_folder.as_deref().map(|f| library::game_folder(f).display().to_string()).unwrap_or_default();
        let fade = self.config.fade;
        self.settings = Some(Settings {
            old_folder: folder.clone(),
            folder,
            problem: None,
            fading: fade != Fade::Off,
            kind: if fade == Fade::Fixed { Fade::Fixed } else { Fade::Auto },
            secs: self.config.fade_secs,
            overlap: self.config.fade_overlap,
            merge: self.config.merge,
        });
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let Some(mut settings) = self.settings.take() else { return };
        let (mut save, mut cancel) = (false, false);
        let frame = egui::Frame::NONE.fill(Color32::from_rgb(26, 26, 32)).corner_radius(12.0).inner_margin(24.0);
        let modal = egui::Modal::new(egui::Id::unique("settings window")).frame(frame).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.label(RichText::new("Settings").font(bold(20.0)).color(TEXT));
            ui.add_space(16.0);
            ui.label(RichText::new("Beat Saber folder").font(bold(14.0)).color(TEXT));
            ui.add_space(2.0);
            ui.label(RichText::new("The folder with Beat Saber.exe in it. Songs and playlists are read from here, and nothing in it is changed.").size(13.0).color(DIM));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let field = egui::Frame::NONE.fill(BG).corner_radius(8.0).inner_margin(egui::Margin::symmetric(12, 9)).show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut settings.folder)
                            .hint_text(RichText::new("C:\\...\\Beat Saber").color(TRACK))
                            .frame(egui::Frame::NONE)
                            .text_color(TEXT)
                            .font(FontId::proportional(13.5))
                            .desired_width(409.0),
                    )
                });
                if field.inner.changed() {
                    settings.problem = None;
                }
                if field.inner.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    save = true;
                }
                if ui.add(dialog_button("Browse", false)).clicked() {
                    self.pick_folder(ui.ctx());
                }
            });
            ui.add_space(6.0);
            match &settings.problem {
                Some(problem) => ui.label(RichText::new(problem).size(13.0).color(ACCENT)),
                None => ui.label(RichText::new(" ").size(13.0)),
            };
            ui.add_space(8.0);
            switch(ui, "Merge maps of the same song", &mut settings.merge);
            ui.add_space(2.0);
            ui.label(RichText::new("Finds copies by name and by sound, on this computer.").size(13.0).color(DIM));
            ui.add_space(20.0);
            fade_settings(ui, &mut settings);
            ui.add_space(24.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                save |= ui.add(dialog_button("Save", true)).clicked();
                cancel = ui.add(dialog_button("Cancel", false)).clicked();
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if ui.add(dialog_button("Find it for me", false)).clicked() {
                        match library::detect() {
                            Some(found) => {
                                settings.folder = library::game_folder(&found).display().to_string();
                                settings.problem = None;
                            }
                            None => settings.problem = Some("Couldn't find an installation with custom songs.".into()),
                        }
                    }
                });
            });
        });
        if save {
            let fade = if settings.fading { settings.kind } else { Fade::Off };
            let new = (fade, settings.secs, settings.overlap);
            if new != (self.config.fade, self.config.fade_secs, self.config.fade_overlap) {
                (self.config.fade, self.config.fade_secs, self.config.fade_overlap) = new;
                self.player.send(Cmd::Fade(new.0, new.1, new.2));
                self.touch();
            }
            if settings.merge != self.config.merge {
                self.config.merge = settings.merge;
                self.compare = None;
                self.regroup();
                self.start_compare(ctx);
                self.scroll_to_current = true;
                self.touch();
            }
            if settings.folder == settings.old_folder {
                return;
            }
            match library::resolve(&settings.folder) {
                Ok(songs) => return self.use_folder(ctx, songs),
                Err(problem) => settings.problem = Some(problem),
            }
        } else if cancel || modal.should_close() {
            return;
        }
        self.settings = Some(settings);
    }

    fn use_folder(&mut self, ctx: &egui::Context, songs: PathBuf) {
        if self.config.songs_folder.as_ref() != Some(&songs) {
            self.config.songs_folder = Some(songs);
            self.config.playlist = None;
            self.compare = None;
            self.library.clear();
            self.playlists.clear();
            self.gather();
            self.touch();
        }
        self.start_scan(ctx, false);
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.add_space(16.0);
        let all = self.playlist().is_none();
        if side_row(ui, "all", "All songs", Some(self.all), 14.0, all, None).clicked() && !all {
            self.choose_playlist(None);
        }
        if self.playlists.is_empty() {
            return;
        }
        ui.add_space(14.0);
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
        ui.painter().text(pos2(r.left() + 20.0, r.center().y), Align2::LEFT_CENTER, "Playlists", bold(13.0), DIM);
        let mut chosen = None;
        let mut toggled = None;
        egui::ScrollArea::vertical().id_salt("playlists").auto_shrink(false).show(ui, |ui| {
            let mut folder = "";
            let mut open = true;
            for (list, count) in &self.playlists {
                if list.folder != folder {
                    folder = &list.folder;
                    open = self.config.open_folders.contains(&list.folder);
                    if side_row(ui, folder, folder, None, 14.0, false, Some(open)).clicked() {
                        toggled = Some(folder.to_string());
                    }
                }
                if open {
                    let here = self.config.playlist.as_ref() == Some(&list.path);
                    let indent = if folder.is_empty() { 14.0 } else { 32.0 };
                    let resp = side_row(ui, &list.path, &list.title, Some(*count), indent, here, None);
                    if resp.on_hover_text(&list.title).clicked() && !here {
                        chosen = Some(list.path.clone());
                    }
                }
            }
            ui.add_space(12.0);
        });
        if let Some(path) = chosen {
            self.choose_playlist(Some(path));
        }
        if let Some(folder) = toggled {
            let list = &mut self.config.open_folders;
            match list.iter().position(|f| *f == folder) {
                Some(i) => drop(list.remove(i)),
                None => list.push(folder),
            }
            self.touch();
        }
    }

    fn player_bar(&mut self, ui: &mut Ui, state: &State) {
        let r = ui.max_rect();
        let side = (r.width() * 0.3).clamp(170.0, 380.0);
        let cy = r.center().y;

        // Left: what's playing. Click to find it in the list.
        if let Some(song) = &state.song {
            let art = Rect::from_min_size(pos2(r.left() + 16.0, cy - 28.0), Vec2::splat(56.0));
            let area = Rect::from_min_max(art.min, pos2(r.left() + side, art.max.y));
            let resp = ui.interact(area, ui.scope_id().with("now"), Sense::click());
            label_for(&resp, "Show the current song in the list");
            cover(ui, &mut self.covers, song, art, 5.0);
            let (x, w) = (art.right() + 12.0, area.right() - art.right() - 20.0);
            title(ui, song, x, cy - 10.0, w, 14.5, TEXT);
            line(ui, &song.artist, x, cy + 11.0, w, 12.5, DIM);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                if self.playlist().is_some() && !self.songs.iter().any(|s| s.is(song)) {
                    self.choose_playlist(None);
                    self.scroll_to_top = false;
                } else if !self.search.is_empty() {
                    self.search.clear();
                    self.filter();
                }
                self.scroll_to_current = true;
            }
        }

        // Middle: buttons and seek bar.
        let has_songs = !self.songs.is_empty();
        let cx = r.center().x;
        let by = r.top() + 32.0;
        let tint = |on: bool| if on { ACCENT } else { DIM };
        let shuffle = icon_button(ui, "shuffle", pos2(cx - 104.0, by), 34.0, 17.0, Icon::Shuffle, tint(state.shuffle), if state.shuffle { "Shuffle is on" } else { "Shuffle is off" });
        if state.shuffle {
            ui.painter().circle_filled(pos2(cx - 104.0, by + 15.0), 2.0, ACCENT);
        }
        if shuffle.clicked() {
            self.toggle_shuffle();
        }
        if icon_button(ui, "previous", pos2(cx - 54.0, by), 36.0, 18.0, Icon::Previous, DIM, "Previous").clicked() {
            self.player.send(Cmd::Previous);
        }
        let play = Rect::from_center_size(pos2(cx, by), Vec2::splat(38.0));
        let resp = ui.interact(play, ui.scope_id().with("play"), Sense::click());
        label_for(&resp, if state.playing { "Pause" } else { "Play" });
        let radius = if resp.hovered() { 20.0 } else { 19.0 };
        ui.painter().circle_filled(play.center(), radius, if has_songs { TEXT } else { TRACK });
        icons::draw(ui.painter(), if state.playing { Icon::Pause } else { Icon::Play }, play.center(), 17.0, Color32::BLACK);
        if resp.has_focus() {
            icons::focus_ring(ui.painter(), play, ACCENT);
        }
        if resp.on_hover_text(if state.playing { "Pause" } else { "Play" }).clicked() {
            self.player.send(Cmd::Toggle);
        }
        if icon_button(ui, "next", pos2(cx + 54.0, by), 36.0, 18.0, Icon::Next, DIM, "Next").clicked() {
            self.player.send(Cmd::Next);
        }
        let (icon, hint) = match state.repeat {
            Repeat::Off => (Icon::Repeat, "Loop is off"),
            Repeat::All => (Icon::Repeat, "Looping all songs"),
            Repeat::One => (Icon::RepeatOne, "Looping this song"),
        };
        if icon_button(ui, "repeat", pos2(cx + 104.0, by), 34.0, 18.0, icon, tint(state.repeat != Repeat::Off), hint).clicked() {
            self.cycle_repeat();
        }
        if state.repeat != Repeat::Off {
            ui.painter().circle_filled(pos2(cx + 104.0, by + 15.0), 2.0, ACCENT);
        }

        let half = ((r.width() - side * 2.0) / 2.0 - 60.0).clamp(80.0, 300.0);
        let sy = r.top() + 68.0;
        let bar = Rect::from_center_size(pos2(cx, sy), vec2(half * 2.0, 18.0));
        let known = state.song.is_some() && state.secs > 0.0;
        let shown = self.seeking.unwrap_or_else(|| if known { state.position() / state.secs } else { 0.0 });
        let resp = slider(ui, "seek", bar, shown, known);
        label_for(&resp, "Seek");
        if known {
            if (resp.dragged() || resp.is_pointer_button_down_on())
                && let Some(p) = resp.interact_pointer_pos()
            {
                self.seeking = Some(((p.x - bar.left()) / bar.width()).clamp(0.0, 1.0));
            } else if resp.clicked()
                && let Some(p) = resp.interact_pointer_pos()
            {
                // Pressed and released within one frame.
                self.seeking = None;
                self.player.send(Cmd::SeekTo((p.x - bar.left()) / bar.width() * state.secs));
            } else if let Some(f) = self.seeking.take() {
                self.player.send(Cmd::SeekTo(f * state.secs));
            }
        }
        let small = FontId::proportional(12.0);
        let now = if known { clock(shown * state.secs) } else { "0:00".into() };
        ui.painter().text(bar.left_center() - vec2(10.0, 0.0), Align2::RIGHT_CENTER, now, small.clone(), DIM);
        ui.painter().text(bar.right_center() + vec2(10.0, 0.0), Align2::LEFT_CENTER, clock(state.secs), small, DIM);

        // Right: volume.
        let vol = Rect::from_center_size(pos2(r.right() - 24.0 - 55.0, cy), vec2(110.0, 18.0));
        let v = self.config.volume;
        let level = if v <= 0.0 { 0 } else if v < 0.5 { 1 } else { 2 };
        if icon_button(ui, "mute", pos2(vol.left() - 24.0, cy), 32.0, 18.0, Icon::Volume(level), DIM, if level == 0 { "Unmute" } else { "Mute" }).clicked() {
            self.toggle_mute();
        }
        let resp = slider(ui, "volume", vol, v, true);
        label_for(&resp, "Volume");
        if (resp.dragged() || resp.is_pointer_button_down_on() || resp.clicked())
            && let Some(p) = resp.interact_pointer_pos()
        {
            let new = ((p.x - vol.left()) / vol.width()).clamp(0.0, 1.0);
            if new != v {
                self.set_volume(new);
            }
        }
        let over = Rect::from_min_max(pos2(vol.left() - 40.0, r.top()), r.max);
        if ui.rect_contains_pointer(over) {
            let scroll = ui.input(|i| i.smooth_scroll_delta().y);
            if scroll != 0.0 {
                self.set_volume(v + scroll / 1000.0);
            }
        }
    }
}

impl eframe::App for App {
    /// Runs even while minimised, so the settings and window title stay right.
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        // Windows resets the title bar when its own colours change.
        let focused = ctx.input(|i| i.focused);
        if focused != self.focused {
            self.focused = focused;
            if let Some(window) = frame.winit_window() {
                crate::dark_title_bar(&**window);
            }
        }
        self.poll(ctx);
        let state = self.player.state();
        if state.song.as_ref().map(|s| &s.audio) != self.config.last_song.as_ref() && state.song.is_some() {
            self.config.last_song = state.song.as_ref().map(|s| s.audio.clone());
            self.touch();
        }
        let title = match &state.song {
            Some(s) if state.playing && s.artist.is_empty() => s.title.clone(),
            Some(s) if state.playing => format!("{} – {}", s.artist, s.title),
            _ => "SaberTunes".into(),
        };
        if title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
        if let Some(size) = ctx.input(|i| (!i.viewport().minimized.unwrap_or(false) && !i.viewport().maximized.unwrap_or(false)).then(|| i.viewport().inner_rect).flatten())
            && size.width() > 100.0
        {
            self.config.window = Some([size.width(), size.height()]);
        }
        if let Some(since) = self.dirty_since {
            if since.elapsed() > Duration::from_secs(1) {
                self.save(&state);
            } else {
                ctx.request_repaint_after(Duration::from_secs(1));
            }
        }
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.covers.begin_frame(&ctx);
        let search_id = egui::Id::unique("search");
        if self.settings.is_none() {
            self.shortcuts(&ctx, search_id);
        }
        self.settings_window(&ctx);
        let state = self.player.state();

        egui::Panel::bottom("player").exact_size(96.0).resizable(false).show_separator_line(false).frame(egui::Frame::NONE.fill(BAR)).show(ui, |ui| self.player_bar(ui, &state));
        egui::Panel::left("playlists").exact_size(SIDEBAR).resizable(false).show_separator_line(false).frame(egui::Frame::NONE.fill(SIDE)).show(ui, |ui| self.sidebar(ui));
        if let Some(problem) = state.error.as_ref().or(self.media_error.as_ref()) {
            let frame = egui::Frame::NONE.fill(Color32::from_rgb(70, 24, 34)).inner_margin(egui::Margin::symmetric(16, 7));
            egui::Panel::bottom("problem").resizable(false).show_separator_line(false).frame(frame).show(ui, |ui| {
                ui.label(RichText::new(problem).size(13.0).color(TEXT));
            });
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(BG)).show(ui, |ui| {
            // A soft wash of the current cover's colour behind the header.
            let tint = state.song.as_ref().and_then(|s| s.cover.as_ref()).and_then(|c| self.covers.get(c)).map(|a| a.tint);
            let tint = tint.unwrap_or(Color32::from_rgb(60, 60, 80));
            let strength = ctx.animate_bool_with_time(egui::Id::unique("tinted"), state.song.is_some(), 0.4);
            wash(ui, tint, strength);
            ui.spacing_mut().item_spacing.y = 0.0;
            let full = ui.available_rect_before_wrap();
            let (top, _) = ui.allocate_exact_size(vec2(full.width(), 88.0), Sense::hover());
            ui.scope_builder(egui::UiBuilder::new().max_rect(top).id_salt("header"), |ui| self.header(ui, search_id));
            ui.advance_cursor_after_rect(top);
            self.columns(ui);
            self.list(ui, &state);
        });

        // Only redraw on a timer while there's something moving to show.
        let (minimised, focused) = ctx.input(|i| (i.viewport().minimized.unwrap_or(false), i.focused));
        if state.playing && !minimised {
            ctx.request_repaint_after(Duration::from_millis(if focused { 100 } else { 500 }));
        }
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        let state = self.player.state();
        self.save(&state);
        self.player.send(Cmd::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Columns {
    number: Rect,
    title: Rect,
    mapper: Rect,
    added: Rect,
    length: Rect,
}

impl Columns {
    fn of(row: Rect) -> Self {
        let r = row.shrink2(vec2(PAD, 0.0));
        let part = |a: f32, b: f32| Rect::from_min_max(pos2(a, r.top()), pos2(b.max(a), r.bottom()));
        let length = r.right() - 8.0;
        let added_w = if r.width() > 760.0 { 120.0 } else { 0.0 };
        let mapper_w = if r.width() > 560.0 { r.width() * 0.22 } else { 0.0 };
        let added = length - 70.0 - added_w;
        let mapper = added - mapper_w;
        Self {
            number: part(r.left(), r.left() + 40.0),
            title: part(r.left() + 48.0, mapper),
            mapper: part(mapper, mapper + mapper_w),
            added: part(added, added + added_w),
            length: part(length - 60.0, length),
        }
    }
}

/// The playlist's songs that are downloaded, in its order.
fn pick(list: &Playlist, by_hash: &HashMap<String, Arc<Song>>) -> Vec<Arc<Song>> {
    list.hashes.iter().filter_map(|h| by_hash.get(h).cloned()).collect()
}

/// One line of the sidebar: a playlist with its song count, or a folder.
fn side_row(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, text: &str, count: Option<usize>, indent: f32, selected: bool, folder: Option<bool>) -> Response {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
    let resp = ui.interact(r, ui.scope_id().with(("side", &id)), Sense::click());
    label_for(&resp, text);
    if !ui.is_rect_visible(r) {
        return resp;
    }
    let back = r.shrink2(vec2(6.0, 1.0));
    if selected || resp.hovered() {
        ui.painter().rect_filled(back, 6.0, if selected { Color32::from_rgb(42, 42, 51) } else { HOVER });
    }
    if resp.has_focus() {
        icons::focus_ring(ui.painter(), back.shrink(2.0), ACCENT);
    }
    let mut x = r.left() + indent + 6.0;
    let mut right = r.right() - 18.0;
    if let Some(open) = folder {
        icons::draw(ui.painter(), Icon::Chevron(open), pos2(x + 5.0, r.center().y), 12.0, DIM);
        x += 18.0;
    }
    if let Some(n) = count {
        let n = ui.painter().text(pos2(right, r.center().y), Align2::RIGHT_CENTER, commas(n), FontId::proportional(12.0), if n == 0 { TRACK } else { DIM });
        right = n.left() - 10.0;
    }
    let color = match count {
        _ if selected => TEXT,
        Some(0) => Color32::from_rgb(112, 112, 124),
        _ => Color32::from_rgb(208, 208, 216),
    };
    let font = if selected { bold(13.5) } else { FontId::proportional(13.5) };
    let short = shorten(ui, text, &font, right - x);
    job(ui, LayoutJob::simple_singleline(short, font, color), x, r.center().y, right - x + 1.0);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Cut from the middle: series like "… - Lvl 12" differ only at the end.
fn shorten(ui: &Ui, text: &str, font: &FontId, width: f32) -> String {
    let fits = |t: &str| ui.painter().layout_no_wrap(t.into(), font.clone(), TEXT).size().x <= width;
    if fits(text) {
        return text.into();
    }
    let chars: Vec<char> = text.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(7)..].iter().collect();
    let (mut lo, mut hi) = (0, chars.len().saturating_sub(7));
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let head: String = chars[..mid].iter().collect();
        if fits(&format!("{}…{tail}", head.trim_end())) { lo = mid } else { hi = mid - 1 }
    }
    let head: String = chars[..lo].iter().collect();
    format!("{}…{tail}", head.trim_end())
}

fn wash(ui: &Ui, tint: Color32, strength: f32) {
    let r = ui.max_rect();
    let r = Rect::from_min_max(r.min, pos2(r.right(), r.top() + 190.0));
    let top = BG.lerp_to_gamma(tint, 0.38 * strength);
    let mut mesh = egui::Mesh::default();
    for (p, c) in [(r.left_top(), top), (r.right_top(), top), (r.right_bottom(), BG), (r.left_bottom(), BG)] {
        mesh.colored_vertex(p, c);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    ui.painter().add(mesh);
}

fn cover(ui: &Ui, covers: &mut Covers, song: &Song, r: Rect, radius: f32) {
    match song.cover.as_ref().and_then(|c| covers.get(c)) {
        Some(art) => {
            egui::Image::new(&art.texture).corner_radius(radius).paint_at(ui, r);
        }
        None => {
            ui.painter().rect_filled(r, radius, FIELD);
            icons::draw(ui.painter(), Icon::Note, r.center(), r.width() * 0.5, TRACK);
        }
    }
}

/// One line of text, vertically centred on `y`, cut off with … when too long.
fn line(ui: &Ui, text: &str, x: f32, y: f32, width: f32, size: f32, color: Color32) {
    job(ui, LayoutJob::simple_singleline(text.into(), FontId::proportional(size), color), x, y, width);
}

fn title(ui: &Ui, song: &Song, x: f32, y: f32, width: f32, size: f32, color: Color32) {
    let mut j = LayoutJob::simple_singleline(song.title.clone(), bold(size), color);
    if !song.subtitle.is_empty() {
        j.append(&song.subtitle, 6.0, TextFormat::simple(FontId::proportional(size - 1.5), DIM));
    }
    job(ui, j, x, y, width);
}

fn job(ui: &Ui, mut job: LayoutJob, x: f32, y: f32, width: f32) {
    if width < 8.0 {
        return;
    }
    job.break_on_newline = false;
    job.wrap = TextWrapping::truncate_at_width(width);
    let galley = ui.painter().layout_job(job);
    // Titles with stacked accents would otherwise spill over their neighbours.
    let half = galley.size().y / 2.0 + 3.0;
    let clip = ui.clip_rect().intersect(Rect::from_min_max(pos2(x - 4.0, y - half), pos2(x + width + 4.0, y + half)));
    ui.painter().with_clip_rect(clip).galley(pos2(x, y - galley.size().y / 2.0), galley, TEXT);
}

#[allow(clippy::too_many_arguments)]
fn icon_button(ui: &Ui, id: &str, c: egui::Pos2, hit: f32, size: f32, icon: Icon, color: Color32, hint: &str) -> Response {
    let r = Rect::from_center_size(c, Vec2::splat(hit));
    let resp = ui.interact(r, ui.scope_id().with(id), Sense::click());
    label_for(&resp, hint);
    let color = if resp.hovered() { if color == ACCENT { ACCENT.lerp_to_gamma(Color32::WHITE, 0.3) } else { TEXT } } else { color };
    icons::draw(ui.painter(), icon, c, size, color);
    if resp.has_focus() {
        icons::focus_ring(ui.painter(), r, ACCENT);
    }
    resp.on_hover_text(hint)
}

fn slider(ui: &Ui, id: &str, r: Rect, value: f32, enabled: bool) -> Response {
    let resp = ui.interact(r, ui.scope_id().with(id), if enabled { Sense::click_and_drag() } else { Sense::hover() });
    let hot = enabled && (resp.hovered() || resp.dragged());
    let track = Rect::from_center_size(r.center(), vec2(r.width(), 4.0));
    ui.painter().rect_filled(track, 2.0, TRACK);
    let x = r.left() + r.width() * value.clamp(0.0, 1.0);
    ui.painter().rect_filled(Rect::from_min_max(track.min, pos2(x, track.max.y)), 2.0, if hot { ACCENT } else { TEXT });
    if hot {
        ui.painter().circle_filled(pos2(x, r.center().y), 6.0, TEXT);
    }
    resp
}

/// A labelled on/off switch across the whole width.
fn switch(ui: &mut Ui, text: &str, on: &mut bool) {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
    ui.painter().text(row.left_center(), Align2::LEFT_CENTER, text, bold(14.0), TEXT);
    let r = Rect::from_min_max(pos2(row.right() - 42.0, row.top()), row.max);
    let resp = ui.interact(r, ui.scope_id().with(text), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, *on, text));
    let shown = ui.ctx().animate_bool(resp.id, *on);
    ui.painter().rect_filled(r, 12.0, TRACK.lerp_to_gamma(ACCENT, shown));
    ui.painter().circle_filled(pos2(egui::lerp(r.left() + 12.0..=r.right() - 12.0, shown), r.center().y), 9.0, TEXT);
    if resp.has_focus() {
        icons::focus_ring(ui.painter(), r, TEXT);
    }
    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        *on = !*on;
    }
}

fn fade_settings(ui: &mut Ui, settings: &mut Settings) {
    switch(ui, "Fade between songs", &mut settings.fading);
    ui.add_space(8.0);
    ui.add_enabled_ui(settings.fading, |ui| {
        ui.horizontal(|ui| {
            for (kind, name) in [(Fade::Auto, "Automatic"), (Fade::Fixed, "Fixed length")] {
                if ui.add(dialog_button(name, settings.kind == kind)).clicked() {
                    settings.kind = kind;
                }
            }
        });
        ui.add_space(8.0);
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
        let bar = Rect::from_min_max(area.min + vec2(6.0, 3.0), area.max - vec2(104.0, 3.0));
        let auto = settings.kind == Fade::Auto;
        let (least, most) = if auto { (2.0, 10.0) } else { (1.0, 20.0) };
        let secs = if auto { &mut settings.overlap } else { &mut settings.secs };
        let part = (*secs - least) / (most - least);
        let resp = slider(ui, "fade slider", bar, part, settings.fading);
        label_for(&resp, if auto { "Overlap" } else { "Fade length" });
        if (resp.dragged() || resp.is_pointer_button_down_on() || resp.clicked())
            && let Some(p) = resp.interact_pointer_pos()
        {
            let part = ((p.x - bar.left()) / bar.width()).clamp(0.0, 1.0);
            *secs = ((least + part * (most - least)) * 2.0).round() / 2.0;
        }
        let value = format!("{secs} {}", if *secs == 1.0 { "second" } else { "seconds" });
        let about = if auto {
            format!("The next song joins in {value} before the last one goes quiet.")
        } else {
            format!("Fades one song out and the next one in over {value}.")
        };
        let color = if settings.fading { TEXT } else { DIM };
        ui.painter().text(area.right_center(), Align2::RIGHT_CENTER, value, FontId::proportional(13.0), color);
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
        line(ui, &about, row.left(), row.center().y, row.width(), 13.0, DIM);
    });
}

fn dialog_button(text: &str, primary: bool) -> egui::Button<'_> {
    let (fill, color) = if primary { (TEXT, Color32::BLACK) } else { (Color32::from_rgb(48, 48, 58), TEXT) };
    egui::Button::new(RichText::new(text).font(bold(13.5)).color(color)).fill(fill).corner_radius(8.0).min_size(vec2(78.0, 34.0))
}

fn label_for(resp: &Response, text: &str) {
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, text));
}

fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

fn style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::empty();
    for (name, data) in [
        ("regular", &include_bytes!("../assets/Inter-Regular.otf")[..]),
        ("bold", &include_bytes!("../assets/Inter-SemiBold.otf")[..]),
    ] {
        fonts.font_data.insert(name.into(), Arc::new(egui::FontData::from_static(data)));
    }
    fonts.families.insert(FontFamily::Proportional, vec!["regular".into()]);
    fonts.families.insert(FontFamily::Monospace, vec!["regular".into()]);
    fonts.families.insert(FontFamily::Name("bold".into()), vec!["bold".into()]);
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        s.visuals.panel_fill = BG;
        s.visuals.window_fill = FIELD;
        s.visuals.selection.bg_fill = ACCENT.gamma_multiply(0.45);
        s.visuals.selection.stroke = Stroke::new(1.0, TEXT);
        s.interaction.selectable_labels = false;
        s.spacing.scroll = egui::style::ScrollStyle::solid();
        s.spacing.scroll.bar_width = 10.0;
        s.visuals.extreme_bg_color = BG;
    });
}

fn clock(secs: f32) -> String {
    let s = secs.max(0.0) as u32;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

fn span(secs: f64) -> String {
    if secs < 5400.0 { format!("{} min", (secs / 60.0).ceil() as u32) } else { format!("{} hours", commas((secs / 3600.0).round() as usize)) }
}

fn commas(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "29 Dec 2026" from unix seconds.
fn date(unix: u64) -> String {
    if unix == 0 {
        return String::new();
    }
    // Days-to-civil, Howard Hinnant's algorithm.
    let z = (unix / 86_400) as i64 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    const NAMES: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{day} {} {year}", NAMES[month as usize - 1])
}

#[cfg(test)]
mod tests {
    #[test]
    fn formats() {
        assert_eq!(super::date(1_798_546_516), "29 Dec 2026");
        assert_eq!(super::date(951_782_400), "29 Feb 2000");
        assert_eq!(super::commas(1_234_567), "1,234,567");
        assert_eq!(super::clock(3725.0), "1:02:05");
    }
}
