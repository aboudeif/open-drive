//! Images page: thumbnail grid + lightbox (doc 02 FR-D3/FR-D4).

use leptos::prelude::*;

use crate::components::file_browser::FileBrowser;

/// Image gallery (grid + lightbox).
#[component]
pub fn ImagesPage() -> impl IntoView {
    view! { <FileBrowser category="image" trash=false gallery=true /> }
}
