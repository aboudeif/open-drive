//! Files page: the default browser (D1: Files = everything).
//! The trash view lives at `/trash`.

use leptos::prelude::*;

use crate::components::file_browser::FileBrowser;

/// All files, list mode.
#[component]
pub fn FilesPage() -> impl IntoView {
    view! { <FileBrowser category="" trash=false gallery=false /> }
}

/// Trash view: restore + permanent delete.
#[component]
pub fn TrashPage() -> impl IntoView {
    view! { <FileBrowser category="" trash=true gallery=false /> }
}

/// Favorites is backed by the Favorites API, rather than a placeholder.
#[component]
pub fn FavoritesPage() -> impl IntoView {
    view! { <FileBrowser category="" trash=false gallery=false favorites=true /> }
}
