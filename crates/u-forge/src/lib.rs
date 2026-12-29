pub mod actions;
pub mod app_view;
mod assets;
mod avatar;
pub mod chat_history;
pub mod chat_message;
pub mod chat_panel;
mod confirmation_modal;
mod dock_state;
mod editable;
mod form_dialog;
pub mod graph_canvas;
pub mod node_editor;
pub mod node_panel;
mod panel_contracts;
pub mod path_picker;
mod pdf_library;
pub mod search_panel;
pub mod selection_model;
mod settings_view;
mod setup_panel;
pub mod startup;
pub mod ui;
pub mod window_chrome;
mod world_setup;

#[cfg(test)]
mod startup_tests;

/// Install before constructing AppView to keep the development driver offline.
#[cfg(any(test, feature = "ui-driver"))]
pub struct GraphOnlyDriver;

#[cfg(feature = "ui-driver")]
#[path = "ui_driver/fixture.rs"]
mod driver_fixture;

#[cfg(any(test, feature = "ui-driver"))]
impl gpui::Global for GraphOnlyDriver {}

pub use actions::*;
pub use app_view::AppView;
pub use assets::Assets;
pub use ui::theme::UiTheme;
