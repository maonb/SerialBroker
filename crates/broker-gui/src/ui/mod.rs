//! Modular UI components for SerialBroker GUI v2.

pub mod dialogs;
pub mod dock;
pub mod sidebar;
pub mod status_bar;
pub mod terminal_view;

pub use dialogs::render_dialogs;
pub use dock::render_bottom_dock;
pub use sidebar::render_sidebar_and_rail;
pub use status_bar::{render_menu_and_tab_bar, render_status_bar, render_toasts};
pub use terminal_view::render_central_workspace;
