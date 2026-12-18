use application::Application;
use gtk::CssProvider;
use gtk::gdk::Display;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use log::info;
use ui::window::Window;

mod application;
mod async_utils;
mod audio;
mod backend;
mod cache;
mod cli;
mod config;
mod i18n;
mod jellyfin;
mod library;
mod library_utils;
mod models;
mod reporting;
mod subsonic;
mod ui;

fn main() -> glib::ExitCode {
    // Work around libsoup HTTP/2 playback stalls. See https://github.com/Fingel/gelly/issues/247
    // Revert this one libsoup is fixed.
    // SAFETY: Must be set before initializing libsoup.
    unsafe {
        std::env::set_var("SOUP_FORCE_HTTP1", "1");
    }
    env_logger::init();
    i18n::init();
    gio::resources_register_include!("gelly.gresource").expect("Failed to register resources");
    let app = Application::new();
    app.connect_startup(|_| load_css());
    app.connect_activate(build_ui);
    app.set_accels_for_action("win.refresh-library", &["<Ctrl>r"]);
    app.set_accels_for_action("win.request-library-rescan", &["<Ctrl><Shift>r"]);
    app.set_accels_for_action("win.search", &["<Ctrl>f"]);
    app.set_accels_for_action("win.favorites", &["<Ctrl>s"]);
    app.set_accels_for_action("win.play-selected", &["<Ctrl>space"]);
    app.set_accels_for_action("win.shortcuts", &["<Ctrl>question"]);
    app.set_accels_for_action("win.preferences", &["<Ctrl>comma"]);
    app.set_accels_for_action("win.show-album-list", &["<Ctrl>1"]);
    app.set_accels_for_action("win.show-artist-list", &["<Ctrl>2"]);
    app.set_accels_for_action("win.show-playlist-list", &["<Ctrl>3"]);
    app.set_accels_for_action("win.show-song-list", &["<Ctrl>4"]);
    app.set_accels_for_action("window.close", &["<Ctrl>q"]);
    app.set_accels_for_action("app.play-pause", &["<Ctrl>p", "space"]);
    app.set_accels_for_action("app.previous", &["<Ctrl>b"]);
    app.set_accels_for_action("app.next", &["<Ctrl>n"]);
    app.set_accels_for_action("app.seek-backward", &["<Ctrl>Left"]);
    app.set_accels_for_action("app.seek-forward", &["<Ctrl>Right"]);
    info!("Application started");
    app.run()
}

fn build_ui(app: &Application) {
    if let Some(window) = app.active_window() {
        window.present();
        return;
    }
    let window = Window::new(app);
    window.present();
}

fn load_css() {
    let provider = CssProvider::new();
    provider.load_from_resource("/io/m51/Gelly/style.css");
    gtk::style_context_add_provider_for_display(
        &Display::default().expect("Could not connect to a display"),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}
