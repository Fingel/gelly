use crate::{
    async_utils::spawn_tokio,
    audio::{model::AudioModel, stream_info::discover_stream_info},
    config,
    i18n::tr,
    jellyfin::api::ItemType,
    library_utils::play_similar,
    ui::{
        album_art::AlbumArt,
        lyrics::Lyrics,
        music_context_menu::{
            ContextActions, add_to_playlist_dialog, add_to_playlist_dup_check, construct_menu,
        },
        stream_info_dialog,
        widget_ext::WidgetApplicationExt,
    },
};
use adw::prelude::*;
use glib::{WeakRef, object::ObjectSubclassIs, subclass::prelude::*};
use gtk::{gio, glib, subclass::prelude::WidgetClassExt};
use log::warn;
use std::cell::RefCell;

pub fn format_time(seconds: u32) -> String {
    let minutes = seconds / 60;
    let seconds = seconds % 60;
    format!("{}:{:02}", minutes, seconds)
}

pub trait PlayerImp:
    ObjectSubclassExt + gtk::subclass::prelude::WidgetImpl + glib::clone::Downgrade + 'static
where
    Self::Type: IsA<gtk::Widget>,
    Self::Type: ObjectSubclassIs<Subclass = Self>,
{
    // state
    fn audio_model(&self) -> &AudioModel;
    fn lyrics_window(&self) -> &RefCell<Option<WeakRef<adw::Dialog>>>;
    fn seek_debounce_id(&self) -> &RefCell<Option<glib::SourceId>>;
    fn position_storage(&self) -> &RefCell<u32>;
    fn duration_storage(&self) -> &RefCell<u32>;
    fn favorite_binding(&self) -> &RefCell<Option<glib::Binding>>;

    // widgets
    fn play_pause_button(&self) -> &gtk::Button;
    fn next_button(&self) -> &gtk::Button;
    fn prev_button(&self) -> &gtk::Button;
    fn volume_control(&self) -> &gtk::ScaleButton;
    fn position_scale(&self) -> &gtk::Scale;
    fn position_label(&self) -> &gtk::Label;
    fn duration_label(&self) -> &gtk::Label;
    fn lyrics_button(&self) -> &gtk::Button;
    fn title_label(&self) -> &gtk::Label;
    fn artist_label(&self) -> Option<&gtk::Label>;
    fn album_label(&self) -> Option<&gtk::Label>;
    fn album_art(&self) -> &AlbumArt;
    fn favorite_button(&self) -> &gtk::ToggleButton;
    fn action_menu(&self) -> &gtk::MenuButton;

    fn snapshot_background(&self, snapshot: &gtk::Snapshot) {
        let obj = self.obj();
        let root = obj.get_root_window();
        let root_w = root.width();
        let root_h = root.height();
        root.snapshot_blur_background(
            snapshot,
            root_w as f64,
            root_h as f64,
            Some((
                (obj.width() - root_w) as f32,
                (obj.height() - root_h) as f32,
            )),
        );
    }

    fn update_play_pause_button(&self, playing: bool) {
        let btn = self.play_pause_button();
        if playing {
            btn.set_icon_name("media-playback-pause-symbolic");
            btn.set_tooltip_text(Some(&tr("Pause")));
        } else {
            btn.set_icon_name("media-playback-start-symbolic");
            btn.set_tooltip_text(Some(&tr("Play")));
        }
    }

    fn update_song_info(&self) {
        let audio_model = self.audio_model();
        let title = audio_model.current_song_title();
        let artists = audio_model.current_song_artists();
        let album = audio_model.current_song_album();
        let artist_str = if artists.is_empty() {
            tr("Unknown Artist")
        } else {
            artists.join(", ")
        };
        self.title_label().set_text(&title);
        match (self.artist_label(), self.album_label()) {
            // Bars with separate labels have artist and album on their own lines.
            (Some(artist), Some(album_widget)) => {
                artist.set_text(&artist_str);
                album_widget.set_text(&album);
            }
            // Bars with only one label have a single "Artist - Album" line.
            (Some(label), None) | (None, Some(label)) => {
                let mut subtitle = String::new();
                if !artist_str.is_empty() {
                    subtitle.push_str(&artist_str);
                }
                if !album.is_empty() {
                    if !subtitle.is_empty() {
                        subtitle.push_str(" - ");
                    }
                    subtitle.push_str(&album);
                }
                label.set_text(&subtitle);
            }
            (None, None) => {}
        }
        if let Some(song) = audio_model.current_song() {
            self.toggle_lyrics(song.has_lyrics());
            self.load_album_art(&song.album_id(), &song.id());
        }
        self.update_favorite_binding();
    }

    fn update_favorite_binding(&self) {
        if let Some(song) = self.audio_model().current_song() {
            let binding = song
                .bind_property("favorite", self.favorite_button(), "active")
                .sync_create()
                .build();
            self.favorite_binding().replace(Some(binding));
        } else {
            self.favorite_binding().replace(None);
            self.favorite_button().set_active(false);
            self.favorite_button().set_icon_name("non-starred-symbolic");
        }
    }

    fn toggle_favorite(&self, is_favorite: bool) {
        let Some(song) = self.audio_model().current_song() else {
            return;
        };
        let app = self.obj().get_application();
        if !app.require_online(None) {
            self.favorite_button().set_active(song.favorite());
            return;
        }
        song.set_favorite(is_favorite);
        let item_id = song.id();
        let backend = app.backend();
        let weak = self.obj().downgrade();
        let song_weak = song.downgrade();
        spawn_tokio(
            async move {
                backend
                    .set_favorite(&item_id, &ItemType::Audio, is_favorite)
                    .await
            },
            move |result| {
                let Some(obj) = weak.upgrade() else { return };
                match result {
                    Ok(()) => obj.get_application().refresh_favorites(true),
                    Err(err) => {
                        warn!("Failed to set favorite: {err}");
                        if let Some(song) = song_weak.upgrade() {
                            song.set_favorite(!is_favorite);
                        }
                    }
                }
            },
        );
    }

    fn toggle_lyrics(&self, has_lyrics: bool) {
        self.lyrics_button().set_sensitive(has_lyrics);
    }

    fn load_album_art(&self, album_id: &str, song_id: &str) {
        self.album_art().set_item_id(song_id, Some(album_id));
    }

    // These functions are called after the common position and duration updates,
    // allowing subclasses to do additional updates or logic.
    fn extra_position_update(&self, _position: u32) {}
    fn extra_duration_update(&self, _duration: u32) {}

    fn show_info_dialog(&self) {
        let app = self.obj().get_application();
        if !app.require_online(None) {
            return;
        }
        if let Some(uri) = self.audio_model().get_uri()
            && let Some(song_model) = self.audio_model().current_song()
        {
            let backend = app.backend();
            let library = app.library();
            let weak = self.obj().downgrade();
            discover_stream_info(&uri, &song_model, &backend, &library, move |info| {
                if let Some(obj) = weak.upgrade() {
                    stream_info_dialog::show(obj.get_gtk_window().as_ref(), info);
                }
            });
        } else {
            warn!("Could not get current stream URI");
        }
    }

    fn show_lyrics(&self) {
        if let Some(window) = self
            .lyrics_window()
            .borrow()
            .as_ref()
            .and_then(|w| w.upgrade())
        {
            window.present(self.obj().get_gtk_window().as_ref());
        } else {
            let lyrics_widget = Lyrics::new();
            let backend = self.obj().get_application().backend();
            lyrics_widget.set_jellyfin(&backend);
            lyrics_widget.bind_to_audio_model(self.audio_model());

            let window = adw::Dialog::new();
            window.set_content_width(500);
            window.set_content_height(600);
            window.set_child(Some(&lyrics_widget));

            let weak = self.obj().downgrade();
            window.connect_closed(move |_| {
                if let Some(obj) = weak.upgrade() {
                    obj.imp().lyrics_window().replace(None);
                }
            });

            self.lyrics_window()
                .replace(Some(ObjectExt::downgrade(&window)));
            window.present(self.obj().get_gtk_window().as_ref());

            let item_id = self.audio_model().current_song_id();
            lyrics_widget.fetch_lyrics(&item_id);
        }
    }

    fn on_go_to_artist(&self) {
        let song_id = self.audio_model().current_song_id();
        let window = self.obj().get_root_window();
        if let Some(artist_model) = self
            .obj()
            .get_application()
            .library()
            .artist_for_item(&song_id)
        {
            window.show_artist_detail(&artist_model);
            window.imp().player_bar.close_sheet();
        }
    }

    fn on_go_to_album(&self) {
        let song_id = self.audio_model().current_song_id();
        let window = self.obj().get_root_window();
        if let Some(album_model) = self
            .obj()
            .get_application()
            .library()
            .album_for_item(&song_id)
        {
            window.show_album_detail(&album_model);
            window.imp().player_bar.close_sheet();
        }
    }

    fn add_song_to_playlist(&self, playlist_id: String, song_id: String) {
        let app = self.obj().get_application();
        if !app.require_online(None) {
            return;
        }
        let backend = app.backend();
        let weak = self.obj().downgrade();
        spawn_tokio(
            async move {
                backend
                    .add_playlist_items(&playlist_id, &[song_id])
                    .await
                    .map(|()| playlist_id)
            },
            move |result| {
                if let Some(player) = weak.upgrade() {
                    match result {
                        Ok(playlist_id) => {
                            player.toast(&tr("Added song to playlist"), None);
                            app.refresh_playlist(&playlist_id, true);
                        }
                        Err(e) => {
                            player.toast(&tr("Failed to add song to playlist"), None);
                            warn!("Failed to add song to playlist: {}", e);
                        }
                    }
                }
            },
        );
    }

    fn on_add_to_playlist(&self, playlist_id: String) {
        if !self.obj().get_application().require_online(None) {
            return;
        }
        let song_id = self.audio_model().current_song_id();
        let backend = self.obj().get_application().backend();
        let weak = self.obj().downgrade();

        add_to_playlist_dup_check(
            backend,
            playlist_id,
            song_id,
            self.obj().get_gtk_window(),
            move |playlist_id, song_id| {
                if let Some(player) = weak.upgrade() {
                    player.imp().add_song_to_playlist(playlist_id, song_id);
                }
            },
        );
    }

    fn on_add_to_playlist_dialog(&self) {
        let playlists = self.obj().get_application().library().playlist_choices();
        let weak = self.obj().downgrade();
        add_to_playlist_dialog(
            self.obj().get_gtk_window().as_ref(),
            playlists,
            move |playlist_id| {
                if let Some(playlist_id) = playlist_id
                    && let Some(player) = weak.upgrade()
                {
                    player.imp().on_add_to_playlist(playlist_id);
                }
            },
        );
    }

    fn on_queue_next(&self) {
        if let Some(song_model) = self.audio_model().current_song() {
            self.audio_model().prepend_to_queue(vec![song_model]);
        }
    }

    fn on_queue_last(&self) {
        if let Some(song_model) = self.audio_model().current_song() {
            self.audio_model().append_to_queue(vec![song_model]);
        }
    }

    fn on_play_similar(&self) {
        if let Some(song_model) = self.audio_model().current_song() {
            let app = self.obj().get_application();
            play_similar(&song_model.id(), &app);
        }
    }

    fn on_download(&self) {
        if let Some(song_model) = self.audio_model().current_song() {
            self.obj()
                .get_application()
                .download_media(&[song_model.id()]);
        }
    }

    fn on_remove_download(&self) {
        if let Some(song_model) = self.audio_model().current_song() {
            self.obj()
                .get_application()
                .remove_media(&[song_model.id()]);
        }
    }

    fn setup_menu(&self) {
        let options = ContextActions {
            can_remove_from_playlist: false,
            in_queue: false,
            action_prefix: "song".to_string(),
            go_to_artist: true,
            go_to_album: true,
            show_info_dialog: true,
        };
        let menu = construct_menu(&options);
        self.action_menu().set_popover(Some(&menu));
    }

    fn install_actions(klass: &mut Self::Class) {
        klass.install_action(
            "song.add_to_playlist",
            Some(glib::VariantTy::STRING),
            |player, _, playlist_id| {
                if let Some(playlist_id) = playlist_id.and_then(|id| id.get::<String>()) {
                    player.imp().on_add_to_playlist(playlist_id);
                }
            },
        );
        klass.install_action("song.queue_next", None, |player, _, _| {
            player.imp().on_queue_next();
        });
        klass.install_action("song.queue_last", None, |player, _, _| {
            player.imp().on_queue_last();
        });
        klass.install_action("song.play_similar", None, |player, _, _| {
            player.imp().on_play_similar();
        });
        klass.install_action("song.go_to_album", None, |player, _, _| {
            player.imp().on_go_to_album();
        });
        klass.install_action("song.go_to_artist", None, |player, _, _| {
            player.imp().on_go_to_artist();
        });
        klass.install_action("song.add_to_playlist_dialog", None, |player, _, _| {
            player.imp().on_add_to_playlist_dialog();
        });
        klass.install_action("song.show_info_dialog", None, |player, _, _| {
            player.imp().show_info_dialog();
        });
        klass.install_action("song.download", None, |player, _, _| {
            player.imp().on_download();
        });
        klass.install_action("song.remove_download", None, |player, _, _| {
            player.imp().on_remove_download();
        });
    }

    fn setup_volume_icons(&self) {
        self.volume_control()
            .minus_button()
            .set_icon_name("audio-volume-low-symbolic");
        self.volume_control()
            .plus_button()
            .set_icon_name("audio-volume-high-symbolic");
        self.volume_control().set_icons(&[
            "audio-volume-muted-symbolic",
            "audio-volume-high-symbolic",
            "audio-volume-low-symbolic",
            "audio-volume-medium-symbolic",
        ]);
    }

    fn setup_common_signals(&self) {
        let weak = self.obj().downgrade();

        self.play_pause_button().connect_clicked({
            let weak = weak.clone();
            move |_| {
                if let Some(obj) = weak.upgrade() {
                    obj.imp().audio_model().toggle_play_pause();
                }
            }
        });

        self.next_button().connect_clicked({
            let weak = weak.clone();
            move |_| {
                if let Some(obj) = weak.upgrade() {
                    obj.imp().audio_model().next();
                }
            }
        });

        self.prev_button().connect_clicked({
            let weak = weak.clone();
            move |_| {
                if let Some(obj) = weak.upgrade() {
                    obj.imp().audio_model().prev();
                }
            }
        });

        let middle_click = gtk::GestureClick::new();
        middle_click.set_button(gtk::gdk::BUTTON_MIDDLE);
        middle_click.connect_pressed({
            let weak = weak.clone();
            move |_, _, _, _| {
                if let Some(obj) = weak.upgrade() {
                    let vol = obj.imp().volume_control();
                    vol.set_value(if vol.value() == 0.0 { 1.0 } else { 0.0 });
                }
            }
        });
        self.volume_control().add_controller(middle_click);

        self.position_scale().connect_change_value({
            let weak = weak.clone();
            move |_, _, value| {
                let Some(obj) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                let imp = obj.imp();
                if let Some(source_id) = imp.seek_debounce_id().take() {
                    source_id.remove();
                }
                let position = value as u32;
                imp.position_label().set_text(&format_time(position));

                let source_id = glib::timeout_add_local(std::time::Duration::from_millis(150), {
                    let weak = weak.clone();
                    move || {
                        if let Some(obj) = weak.upgrade() {
                            let imp = obj.imp();
                            imp.audio_model().seek(position);
                            imp.position_scale()
                                .set_value(imp.audio_model().position() as f64);
                            imp.seek_debounce_id().replace(None);
                        }
                        glib::ControlFlow::Break
                    }
                });
                imp.seek_debounce_id().replace(Some(source_id));
                glib::Propagation::Proceed
            }
        });

        self.lyrics_button().connect_clicked({
            let weak = weak.clone();
            move |_| {
                if let Some(obj) = weak.upgrade() {
                    obj.imp().show_lyrics();
                }
            }
        });

        self.favorite_button()
            .connect_notify_local(Some("active"), move |btn, _| {
                btn.set_icon_name(if btn.is_active() {
                    "starred-symbolic"
                } else {
                    "non-starred-symbolic"
                });
            });

        self.favorite_button().connect_clicked({
            let weak = weak.clone();
            move |btn| {
                if let Some(obj) = weak.upgrade() {
                    obj.imp().toggle_favorite(btn.is_active());
                }
            }
        });

        config::settings()
            .bind("offline", self.favorite_button(), "sensitive")
            .flags(gio::SettingsBindFlags::GET | gio::SettingsBindFlags::INVERT_BOOLEAN)
            .build();

        self.obj().connect_notify_local(Some("position"), {
            let weak = weak.clone();
            move |_, _| {
                if let Some(obj) = weak.upgrade() {
                    let imp = obj.imp();
                    let position: u32 = *imp.position_storage().borrow();
                    let duration: u32 = *imp.duration_storage().borrow();
                    imp.position_label().set_text(&format_time(position));
                    imp.extra_position_update(position);
                    if duration > 0 {
                        imp.position_scale().set_value(position as f64);
                    }
                }
            }
        });

        self.obj().connect_notify_local(Some("duration"), {
            let weak = weak.clone();
            move |_, _| {
                if let Some(obj) = weak.upgrade() {
                    let imp = obj.imp();
                    let duration: u32 = *imp.duration_storage().borrow();
                    imp.duration_label().set_text(&format_time(duration));
                    imp.extra_duration_update(duration);
                    if duration > 0 {
                        imp.position_scale().adjustment().set_upper(duration as f64);
                    }
                }
            }
        });
    }
}
