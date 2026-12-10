//! File-name rendering (FL-09): stem as primary text + muted
//! `.ext` suffix on the same line. Display-only — no server rename.
//! The full name stays in the `title` / accessible name.

use leptos::prelude::*;

use crate::format::split_file_name;

/// A file name rendered as stem + muted extension, e.g. `photo`
/// + `.jpg` (muted). Dotfiles and extension-less names render whole.
#[component]
pub fn FileName(name: String) -> impl IntoView {
    let (stem, ext) = split_file_name(&name);
    let stem = stem.to_string();
    let ext = ext.map(str::to_string);
    let full = name.clone();
    view! {
        <span class="file-name-text" title=full>
            <span class="file-stem">{stem}</span>
            {ext.map(|extension| {
                view! { <span class="file-ext">{format!(".{extension}")}</span> }
            })}
        </span>
    }
}
