//! Scripts injected into content WebViews.

/// Initialization script for content pages: window resize strips, keyboard shortcuts,
/// mouse back/forward handling and the saved-login autofill pill.
pub fn content_init_script() -> String {
    include_str!("../ui/inject.js").to_string()
}
