//! Files, Folder, Recent, Favorites, Shared-with-me, Documents, and
//! Trash pages — all powered by the shared [`FileBrowser`] component
//! (redesign §6).

use leptos::prelude::*;
use leptos_router::hooks::use_params_map;

use crate::components::file_browser::FileBrowser;

/// Root Files view.
#[component]
pub fn FilesPage() -> impl IntoView {
    view! { <FileBrowser category="" trash=false gallery=false /> }
}

/// Nested Folder view (`/folders/:id`).
#[component]
pub fn FolderPage() -> impl IntoView {
    let params = use_params_map();
    let folder_id = Signal::derive(move || params.get().get("id").filter(|id| !id.is_empty()));
    view! {
        <FileBrowser
            category=""
            trash=false
            gallery=false
            initial_folder_id=folder_id
        />
    }
}

/// Recent files across all folders, sorted by modified time.
#[component]
pub fn RecentPage() -> impl IntoView {
    view! { <FileBrowser category="" trash=false gallery=false recent=true /> }
}

/// Favorites view, backed by the Favorites API.
#[component]
pub fn FavoritesPage() -> impl IntoView {
    view! { <FileBrowser category="" trash=false gallery=false favorites=true /> }
}

/// Shared-with-me view (FL-20/21): files and folders others shared
/// with the signed-in user, backed by `GET /api/v1/shared-with-me`.
#[component]
pub fn SharedPage() -> impl IntoView {
    view! { <FileBrowser category="" trash=false gallery=false shared=true /> }
}

/// Documents view (FL-43): non-folder, non-media files across the
/// drive, filtered client-side like Recent.
#[component]
pub fn DocumentsPage() -> impl IntoView {
    view! { <FileBrowser category="" trash=false gallery=false documents=true /> }
}

/// Trash view: restore + permanent delete.
#[component]
pub fn TrashPage() -> impl IntoView {
    view! { <FileBrowser category="" trash=true gallery=false /> }
}
