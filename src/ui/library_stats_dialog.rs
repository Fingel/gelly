use adw::prelude::*;
use gtk::{Window, glib};

use crate::i18n::tr;
use crate::jellyfin::utils::format_duration;
use crate::library::Library;

use crate::ui::dialog_common::create_listbox;

pub fn show(parent: Option<&Window>, library: &Library) {
    let total_runtime_ticks = library.total_runtime_ticks();
    let total_runtime = format_duration(total_runtime_ticks);
    let total_play_count = library.total_play_count();
    let library_created = if let Some(date) = library.library_created() {
        glib::DateTime::from_iso8601(&date, None)
            .and_then(|d| d.to_local())
            .and_then(|d| d.format("%c"))
            .map(|s| s.into())
            .unwrap_or_else(|_| date)
    } else {
        tr("Unknown")
    };
    let props = vec![
        (tr("Songs"), library.library_size().to_string()),
        (
            tr("Albums"),
            library.albums_from_library().len().to_string(),
        ),
        (
            tr("Artsts"),
            library.artists_from_library().len().to_string(),
        ),
        (tr("Playlists"), library.playlist_count().to_string()),
        (tr("Runtime"), total_runtime),
        (tr("Total Play Count"), total_play_count.to_string()),
        (tr("Library Created"), library_created),
    ];

    let header_bar = adw::HeaderBar::new();
    header_bar.set_title_widget(Some(&adw::WindowTitle::new(&tr("Library Statistics"), "")));
    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    let whats_in_the_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
    whats_in_the_box.set_margin_top(12);
    whats_in_the_box.set_margin_bottom(12);
    whats_in_the_box.set_margin_start(12);
    whats_in_the_box.set_margin_end(12);

    let props_list_box = create_listbox(&props);
    whats_in_the_box.append(&props_list_box);

    toolbar_view.set_content(Some(&whats_in_the_box));

    let dialog = adw::Dialog::builder()
        .can_close(true)
        .child(&toolbar_view)
        .build();
    dialog.present(parent);
}
