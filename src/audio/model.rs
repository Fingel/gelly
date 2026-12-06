use gtk::{
    gio,
    glib::{self, Object, Properties},
    prelude::*,
    subclass::prelude::*,
};
use log::warn;
use std::cell::{Cell, RefCell};
use std::sync::OnceLock;

use super::shuffle::ShuffleState;

use crate::{
    audio::error::AudioError,
    audio::player::{AudioPlayer, PlayerEvent, PlayerState},
    config,
    models::SongModel,
    reporting::{PlaybackEvent, ReportingManager},
    ui::playback_mode::PlaybackMode,
};

glib::wrapper! {
    pub struct AudioModel(ObjectSubclass<imp::AudioModel>);
}

impl AudioModel {
    pub fn new() -> Self {
        let obj: Self = Object::builder().build();
        obj.initialize_player();
        obj.connect_queue_store_signals();
        obj.set_queue_index(-1);
        obj.set_volume(config::get_volume());
        obj.set_playback_mode(config::get_playback_mode());
        obj.set_muted(false);
        obj.refresh_queue_metrics();
        obj
    }

    fn initialize_player(&self) {
        let (player, event_reciever) = AudioPlayer::new();
        self.imp()
            .player
            .set(player)
            .expect("Player should only be initialized once");

        let obj_weak = self.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(event) = event_reciever.recv().await {
                let Some(obj) = obj_weak.upgrade() else { break };

                match event {
                    PlayerEvent::StateChanged(state) => {
                        let playing = matches!(state, PlayerState::Playing);
                        // During internal gstreamer pipeline transitions, it emits a bunch of state changes
                        // It seems safe to suppress them for mpris, reporting, and ui purposes.
                        // TODO The real fix to this is to introduce a higher level state machine
                        let transition_in_progress = obj.imp().track_transition_in_progress.get();
                        if transition_in_progress && !playing {
                            continue;
                        }
                        if transition_in_progress && playing {
                            obj.imp().track_transition_in_progress.set(false);
                        }

                        let paused = matches!(state, PlayerState::Paused);

                        obj.set_property("playing", playing);
                        obj.set_property("paused", paused);
                        obj.set_property("loading", false);

                        obj.report_event(PlaybackEvent::StateChanged {
                            playing,
                            paused,
                            position: obj.position() as u64,
                            can_play: !obj.queue().is_empty(),
                            can_pause: obj.playing(),
                        });

                        match state {
                            PlayerState::Playing => obj.emit_by_name::<()>("play", &[]),
                            PlayerState::Paused => obj.emit_by_name::<()>("pause", &[]),
                            PlayerState::Stopped => obj.emit_by_name::<()>("stop", &[]),
                        }
                    }
                    PlayerEvent::PositionChanged(position) => {
                        obj.set_property("position", position as u32);
                        obj.report_event(PlaybackEvent::PositionChanged { position });
                    }
                    PlayerEvent::DurationChanged(dur) => {
                        obj.set_property("duration", dur as u32);
                    }
                    PlayerEvent::Error(err) => {
                        obj.player().stop();
                        obj.imp().track_transition_in_progress.set(false);
                        obj.set_property("loading", false);
                        obj.emit_error(&AudioError::from(err));
                    }
                    PlayerEvent::AboutToFinish => {
                        if let Some(next_index) = obj.imp().prefetched_next_index.take()
                            && let Some(song) = obj
                                .imp()
                                .queue
                                .item(next_index as u32)
                                .and_downcast::<SongModel>()
                        {
                            obj.emit_by_name::<()>("song-finished", &[]);
                            obj.advance_shuffle_cursor();
                            obj.update_current_song(
                                next_index,
                                song,
                                obj.imp().prefetched_next_uri.take(),
                            );
                        }
                    }
                    PlayerEvent::StreamStarted => {
                        obj.apply_volume();
                    }
                    PlayerEvent::EndOfStream => {
                        if obj.imp().gapless_playback_active.get() {
                            obj.emit_by_name::<()>("song-finished", &[]);
                            obj.stop();
                            obj.emit_by_name::<()>("queue-finished", &[]);
                        } else {
                            obj.next();
                            obj.emit_by_name::<()>("song-finished", &[]);
                        }
                    }
                }
            }
        });
    }

    pub fn initialize_reporting(&self) {
        let reporting_manager = ReportingManager::new(self);
        self.imp()
            .reporting_manager
            .set(reporting_manager)
            .expect("Reporting manager should only be set once");
    }

    fn report_event(&self, event: PlaybackEvent) {
        let reporting_manager = self
            .imp()
            .reporting_manager
            .get()
            .expect("Reporting manager should be initialized");
        reporting_manager.report_event(event);
    }

    pub fn application(&self) -> Option<crate::application::Application> {
        gio::Application::default()
            .and_then(|app| app.downcast::<crate::application::Application>().ok())
    }

    fn player(&self) -> &AudioPlayer {
        self.imp()
            .player
            .get()
            .expect("Player should be initialized")
    }

    fn stream_uri(&self, song_id: &str) -> Option<String> {
        self.application()
            .expect("Application must be available to resolve URIs")
            .playback_uri(song_id)
    }

    fn apply_volume(&self) {
        let normalize_enabled = config::get_normalize_audio_enabled();
        let user_volume = self.volume();
        let user_linear = user_volume.powi(3).clamp(0.0, 1.0);
        let multiplier = if normalize_enabled && let Some(song) = self.current_song() {
            10f64.powf(song.normalization_gain() / 20.0)
        } else {
            1.0
        };
        let volume = (user_linear * multiplier).clamp(0.0, 10.0); // upper bound above one in case replaygain boosts volume

        self.player().set_volume(volume);
    }

    pub fn queue(&self) -> Vec<SongModel> {
        let queue = &self.imp().queue;
        (0..queue.n_items())
            .filter_map(|i| queue.item(i).and_downcast::<SongModel>())
            .collect()
    }

    pub fn queue_store(&self) -> gio::ListStore {
        self.imp().queue.clone()
    }

    pub fn queue_len(&self) -> i32 {
        self.imp().queue.n_items() as i32
    }

    pub fn queue_duration(&self) -> u64 {
        self.queue().iter().map(|s| s.duration()).sum()
    }

    fn connect_queue_store_signals(&self) {
        let queue = self.imp().queue.clone();
        queue.connect_items_changed(glib::clone!(
            #[weak(rename_to = audio_model)]
            self,
            move |_, _, _, _| {
                audio_model.refresh_queue_metrics();
                audio_model.new_shuffle_cycle();
                audio_model.prefetch_next_uri();
            }
        ));
    }

    fn refresh_queue_metrics(&self) {
        let queue_size = self.imp().queue.n_items();
        let queue_total_duration = self.queue_duration();
        self.imp().queue_size.set(queue_size);
        self.imp().queue_total_duration.set(queue_total_duration);
        self.notify("queue-size");
        self.notify("queue-total-duration");
    }

    fn report_navigation_changed(&self, can_go_next: bool, can_go_previous: bool, can_play: bool) {
        let shuffle_repeat =
            self.playback_mode() == PlaybackMode::ShuffleRepeat as u32 && self.queue_len() > 0;
        self.report_event(PlaybackEvent::NavigationChanged {
            can_go_next: shuffle_repeat || can_go_next,
            can_go_previous: shuffle_repeat || can_go_previous,
            can_play,
        });
    }

    pub fn set_queue(&self, songs: Vec<SongModel>, start_index: usize, ignore_shuffle: bool) {
        let song_len = songs.len();
        let queue = &self.imp().queue;
        queue.remove_all();
        queue.extend_from_slice(&songs);
        self.report_navigation_changed(song_len > 0, start_index > 0, song_len > 0);
        self.new_shuffle_cycle();
        if song_len > 0 {
            let index = if self.is_shuffle_enabled() && !ignore_shuffle {
                self.next_index().unwrap_or(0)
            } else {
                start_index as i32
            };
            self.load_and_play_song(index);
        } else {
            self.stop();
        }
    }

    pub fn replace_queue(&self, songs: Vec<SongModel>) {
        let queue = &self.imp().queue;
        queue.remove_all();
        queue.extend_from_slice(&songs);
    }

    pub fn append_to_queue(&self, songs: Vec<SongModel>) {
        let songs_len = songs.len();
        self.imp().queue.extend_from_slice(&songs);
        let current_index = self.queue_index();
        self.report_navigation_changed(songs_len > 0, current_index > 0, true);
    }

    pub fn prepend_to_queue(&self, songs: Vec<SongModel>) {
        let current_index = self.imp().queue_index.get();
        let index = if current_index < 1 && !self.player().is_playing() {
            0
        } else {
            current_index + 1
        } as usize;
        let queue = &self.imp().queue;
        queue.splice(index as u32, 0, &songs);
        self.report_navigation_changed(index < self.queue_len() as usize, current_index > 0, true);
    }

    pub fn clear_queue(&self) {
        if self.playing()
            && let Some(song) = self.current_song()
        {
            let queue = &self.imp().queue;
            queue.splice(0, queue.n_items(), &[song]);
            self.set_queue_index(0);
            self.prefetch_next_uri();
            self.report_navigation_changed(false, false, true);
        } else {
            self.clear_entire_queue();
        }
    }

    fn clear_entire_queue(&self) {
        self.imp().queue.remove_all();
        self.set_queue_index(-1);
        self.report_navigation_changed(false, false, false);
    }

    pub fn play_song(&self, index: usize) {
        self.load_and_play_song(index as i32);
    }

    fn load_and_play_song(&self, index: i32) {
        self.clear_prefetched_next_uri();
        if let Some(song) = self
            .imp()
            .queue
            .item(index as u32)
            .and_downcast::<SongModel>()
            && let Some(stream_uri) = self.stream_uri(&song.id())
        {
            let player = self.player();
            self.imp().track_transition_in_progress.set(true);
            self.set_property("loading", true);
            player.stop();
            player.set_uri(&stream_uri);
            self.update_current_song(index, song, Some(stream_uri));
            self.play();
        } else {
            self.imp().track_transition_in_progress.set(false);
            self.stop();
            self.set_property("loading", false);
            warn!("Failed to load song at index {}", index);
        }
    }

    fn update_current_song(&self, index: i32, song: SongModel, uri: Option<String>) {
        self.report_event(PlaybackEvent::Stopped {
            position: self.position() as u64,
        });
        self.imp()
            .gapless_playback_active
            .set(config::get_gapless_playback_enabled());
        self.imp().uri.replace(uri);
        self.set_queue_index(index);
        self.set_property("position", 0u32);
        self.set_property("duration", song.duration_seconds() as u32);
        self.emit_by_name::<()>("song-changed", &[&song.id()]);
        let queue_len = self.queue_len();
        let shuffle_repeat = self.playback_mode() == PlaybackMode::ShuffleRepeat as u32;
        self.report_event(PlaybackEvent::TrackChanged {
            song: Some(song),
            position: 0,
            can_go_next: shuffle_repeat || (index + 1) < queue_len,
            can_go_previous: shuffle_repeat || index > 0,
        });
        self.prefetch_next_uri();
    }

    fn clear_prefetched_next_uri(&self) {
        self.imp().prefetched_next_index.set(None);
        self.imp().prefetched_next_uri.replace(None);
        if let Some(player) = self.imp().player.get() {
            player.clear_next_uri_cache();
        }
    }

    fn prefetch_next_uri(&self) {
        if !self.imp().gapless_playback_active.get()
            || self.imp().uri.borrow().is_none()
            || self.current_song().is_none()
        {
            self.clear_prefetched_next_uri();
            return;
        }

        if let Some(next_index) = self.peek_next_index()
            && let Some(song) = self
                .imp()
                .queue
                .item(next_index as u32)
                .and_downcast::<SongModel>()
            && let Some(uri) = self.stream_uri(&song.id())
        {
            self.imp().prefetched_next_index.set(Some(next_index));
            self.imp().prefetched_next_uri.replace(Some(uri.clone()));
            self.player().cache_next_uri(uri);
        } else {
            self.clear_prefetched_next_uri();
        }
    }

    pub fn next(&self) {
        if let Some(next_index) = self.next_index() {
            self.load_and_play_song(next_index);
        } else {
            self.stop();
            self.emit_by_name::<()>("queue-finished", &[]);
        }
    }

    pub fn prev(&self) {
        if let Some(prev_index) = self.prev_index() {
            self.load_and_play_song(prev_index);
        } else {
            self.stop();
        }
    }

    pub fn next_index(&self) -> Option<i32> {
        self.next_index_impl(false)
    }

    pub fn peek_next_index(&self) -> Option<i32> {
        self.next_index_impl(true)
    }

    fn next_index_impl(&self, peek: bool) -> Option<i32> {
        let mode = PlaybackMode::try_from(self.playback_mode()).unwrap_or(PlaybackMode::Normal);
        match mode {
            PlaybackMode::Normal => {
                let next_index = self.queue_index() + 1;
                if next_index < self.imp().queue.n_items() as i32 {
                    Some(next_index)
                } else {
                    None
                }
            }
            PlaybackMode::Shuffle | PlaybackMode::ShuffleRepeat => {
                self.imp().shuffle.borrow_mut().next(
                    self.queue_len() as usize,
                    matches!(mode, PlaybackMode::ShuffleRepeat),
                    peek,
                )
            }
            PlaybackMode::Repeat => {
                let next_index = self.queue_index() + 1;
                if next_index < self.imp().queue.n_items() as i32 {
                    Some(next_index)
                } else {
                    Some(0)
                }
            }
            PlaybackMode::RepeatOne => Some(self.queue_index()),
        }
    }

    pub fn prev_index(&self) -> Option<i32> {
        let mode = PlaybackMode::try_from(self.playback_mode()).unwrap_or(PlaybackMode::Normal);
        match mode {
            PlaybackMode::Normal => {
                let index = if self.get_position() > 3 {
                    self.queue_index()
                } else {
                    (self.queue_index() - 1).max(0)
                };
                Some(index)
            }
            PlaybackMode::Shuffle | PlaybackMode::ShuffleRepeat => {
                self.imp().shuffle.borrow_mut().previous(
                    self.queue_len() as usize,
                    self.queue_index(),
                    self.get_position(),
                    matches!(mode, PlaybackMode::ShuffleRepeat),
                )
            }
            PlaybackMode::Repeat => {
                let index = if self.get_position() > 3 {
                    self.queue_index()
                } else {
                    let prev_index = self.queue_index() - 1;
                    if prev_index >= 0 {
                        prev_index
                    } else {
                        (self.imp().queue.n_items() as i32) - 1
                    }
                };
                Some(index)
            }
            PlaybackMode::RepeatOne => Some(self.queue_index()),
        }
    }

    pub fn play(&self) {
        self.player().play();
    }

    pub fn pause(&self) {
        self.player().pause();
    }

    pub fn stop(&self) {
        self.report_event(PlaybackEvent::Stopped {
            position: self.position() as u64,
        });
        self.imp().track_transition_in_progress.set(false);
        self.player().stop();
        self.set_property("position", 0u32);
        self.set_property("duration", 0u32);
    }

    pub fn reset_playback(&self) {
        self.stop();
        self.clear_prefetched_next_uri();
        self.imp().uri.replace(None);
        self.clear_entire_queue();
        self.set_loading(false);
        self.emit_by_name::<()>("queue-finished", &[]);
    }

    pub fn seek(&self, position: u32) {
        if self.player().seek(position as u64).is_ok() {
            self.set_property("position", position);
            self.report_event(PlaybackEvent::Seeked {
                position: position.into(),
            });
        } else {
            self.emit_error(&AudioError::SeekFailed);
        }
    }

    pub fn seek_forward(&self) {
        let position = self.position().saturating_add(10).min(self.duration());
        self.seek(position);
    }

    pub fn seek_backward(&self) {
        let position = self.position().saturating_sub(10);
        self.seek(position);
    }

    pub fn get_uri(&self) -> Option<String> {
        self.imp().uri.borrow().clone()
    }

    pub fn get_position(&self) -> u64 {
        self.player().get_position().unwrap_or(0)
    }

    pub fn toggle_play_pause(&self) {
        if self.playing() {
            self.pause();
        } else {
            self.play();
        }
    }

    pub fn current_song(&self) -> Option<SongModel> {
        let index = self.imp().queue_index.get();
        if index >= 0 {
            self.imp()
                .queue
                .item(index as u32)
                .and_downcast::<SongModel>()
        } else {
            None
        }
    }

    pub fn current_song_title(&self) -> String {
        self.current_song().map(|s| s.title()).unwrap_or_default()
    }

    pub fn current_song_artists(&self) -> Vec<String> {
        self.current_song().map(|s| s.artists()).unwrap_or_default()
    }

    pub fn current_song_album(&self) -> String {
        self.current_song().map(|s| s.album()).unwrap_or_default()
    }

    pub fn current_song_id(&self) -> String {
        self.current_song().map(|s| s.id()).unwrap_or_default()
    }

    pub fn current_song_album_id(&self) -> String {
        self.current_song()
            .map(|s| s.album_id())
            .unwrap_or_default()
    }

    fn is_shuffle_enabled(&self) -> bool {
        matches!(
            PlaybackMode::try_from(self.playback_mode()),
            Ok(PlaybackMode::Shuffle | PlaybackMode::ShuffleRepeat)
        )
    }

    fn advance_shuffle_cursor(&self) {
        if self.is_shuffle_enabled() {
            let _ = self.next_index();
        }
    }

    fn new_shuffle_cycle(&self) {
        self.imp().shuffle.borrow_mut().reset();
    }

    fn emit_error(&self, error: &AudioError) {
        self.emit_by_name::<()>("error", &[error]);
    }
}

impl Default for AudioModel {
    fn default() -> Self {
        Self::new()
    }
}

mod imp {
    use std::cell::OnceCell;

    use mpris_server::LocalServer;

    use crate::{audio::player::AudioPlayer, models::SongModel};

    use super::*;

    #[derive(Properties)]
    #[properties(wrapper_type = super::AudioModel)]
    pub struct AudioModel {
        #[property(get, set = Self::set_queue_index)]
        pub queue_index: Cell<i32>,

        #[property(get)]
        pub queue_size: Cell<u32>,

        #[property(get)]
        pub queue_total_duration: Cell<u64>,

        #[property(get, set)]
        pub playing: Cell<bool>,

        #[property(get, set)]
        pub paused: Cell<bool>,

        #[property(get, set)]
        pub loading: Cell<bool>,

        #[property(get, set)]
        pub position: Cell<u32>,

        #[property(get, set)]
        pub duration: Cell<u32>,

        #[property(get, set = Self::set_volume)]
        pub volume: Cell<f64>,

        #[property(get, set)]
        pub muted: Cell<bool>,

        #[property(get, set = Self::set_playback_mode)]
        pub playback_mode: Cell<u32>,

        pub player: OnceCell<AudioPlayer>,
        pub queue: gio::ListStore,
        pub mpris_server: OnceCell<LocalServer<super::AudioModel>>,
        pub reporting_manager: OnceCell<ReportingManager>,
        pub shuffle: RefCell<ShuffleState>,
        pub uri: RefCell<Option<String>>,
        pub prefetched_next_index: Cell<Option<i32>>,
        pub prefetched_next_uri: RefCell<Option<String>>,
        pub track_transition_in_progress: Cell<bool>,
        pub gapless_playback_active: Cell<bool>,
    }

    impl Default for AudioModel {
        fn default() -> Self {
            Self {
                queue_index: Cell::new(0),
                queue_size: Cell::new(0),
                queue_total_duration: Cell::new(0),
                playing: Cell::new(false),
                paused: Cell::new(false),
                loading: Cell::new(false),
                position: Cell::new(0),
                duration: Cell::new(0),
                volume: Cell::new(1.0),
                muted: Cell::new(false),
                playback_mode: Cell::new(0),
                player: OnceCell::new(),
                queue: gio::ListStore::new::<SongModel>(),
                mpris_server: OnceCell::new(),
                reporting_manager: OnceCell::new(),
                shuffle: RefCell::new(ShuffleState::default()),
                uri: RefCell::new(None),
                prefetched_next_index: Cell::new(None),
                prefetched_next_uri: RefCell::new(None),
                track_transition_in_progress: Cell::new(false),
                gapless_playback_active: Cell::new(true),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for AudioModel {
        const NAME: &'static str = "GellyAudioModel";
        type Type = super::AudioModel;
        type ParentType = Object;
    }

    #[glib::derived_properties]
    impl ObjectImpl for AudioModel {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: OnceLock<Vec<glib::subclass::Signal>> = OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("play").build(),
                    glib::subclass::Signal::builder("pause").build(),
                    glib::subclass::Signal::builder("stop").build(),
                    glib::subclass::Signal::builder("song-finished").build(),
                    glib::subclass::Signal::builder("song-changed")
                        .param_types([String::static_type()])
                        .build(),
                    glib::subclass::Signal::builder("queue-finished").build(),
                    glib::subclass::Signal::builder("error")
                        .param_types([AudioError::static_type()])
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            self.obj().initialize_reporting();
        }
    }

    impl AudioModel {
        pub fn set_shuffle_enabled(&self, enabled: bool) {
            self.set_playback_mode(if enabled {
                PlaybackMode::Shuffle as u32
            } else {
                PlaybackMode::Normal as u32
            });
        }

        pub fn set_queue_index(&self, queue_index: i32) {
            self.queue_index.set(queue_index);
            self.obj().refresh_queue_metrics();
        }

        pub fn set_volume(&self, volume: f64) {
            let clamped_volume = volume.clamp(0.0, 1.0);
            self.volume.set(clamped_volume);
            config::set_volume(clamped_volume);

            // Replaygain and normalization
            self.obj().apply_volume();

            self.obj()
                .report_event(PlaybackEvent::VolumeChanged { volume });
        }

        pub fn set_muted(&self, muted: bool) {
            self.muted.set(muted);

            if let Some(player) = self.player.get() {
                player.set_mute(muted);
            }
        }

        pub fn set_playback_mode(&self, mode: u32) {
            if self.playback_mode.get() == mode {
                return;
            }
            self.playback_mode.set(mode);
            config::set_playback_mode(mode);
            if mode == PlaybackMode::Shuffle as u32 || mode == PlaybackMode::ShuffleRepeat as u32 {
                self.obj().new_shuffle_cycle();
            }
            let obj = self.obj();
            obj.report_event(PlaybackEvent::PlaybackModeChanged { mode });
            let queue_len = obj.queue_len();
            let index = self.queue_index.get();
            obj.report_navigation_changed(
                index >= 0 && index + 1 < queue_len,
                index > 0,
                queue_len > 0,
            );
            obj.prefetch_next_uri();
        }
    }
}
