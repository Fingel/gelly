use crate::i18n::tr;
use adw::prelude::*;
use gtk::glib;

pub fn yes_no(value: Option<bool>) -> String {
    match value {
        Some(true) => tr("Yes"),
        Some(false) => tr("No"),
        None => tr("Unknown"),
    }
}

pub fn create_listbox(properties: &[(String, String)]) -> gtk::ListBox {
    let list_box = gtk::ListBox::new();
    list_box.set_css_classes(&["boxed-list"]);
    list_box.set_selection_mode(gtk::SelectionMode::None);
    for (key, value) in properties.iter() {
        let row = create_property_row(key, value);
        list_box.append(&row);
    }
    list_box
}

fn create_property_row(key: &str, value: &str) -> adw::ActionRow {
    let row = adw::ActionRow::new();
    row.set_use_markup(false);
    row.set_title(key);
    row.set_subtitle(value);
    row.set_css_classes(&["property"]);
    let copy_btn = gtk::Button::from_icon_name("edit-copy-symbolic");
    copy_btn.set_css_classes(&["flat"]);
    let copy_value = value.to_string();
    copy_btn.connect_clicked(glib::clone!(
        #[weak(rename_to = btn)]
        row,
        move |_| {
            btn.clipboard().set_text(&copy_value);
        }
    ));
    row.set_activatable_widget(Some(&copy_btn));
    row.add_suffix(&copy_btn);
    row
}
