//! Shared select-all checkbox (review-fix round item 6).
//!
//! One control for every bulk-selection view (Files, Images, Videos,
//! Music — grid and list): it selects or deselects all currently
//! loaded items on the page, never the whole server-side library
//! (the honest scope of the existing Music list-view control it
//! generalises). The checkbox shows the indeterminate state when
//! some — but not all — loaded items are selected.

use std::collections::HashSet;

use leptos::prelude::*;

use crate::api::FileItem;
use crate::i18n::tr;

/// Selection state for a loaded list (pure, for tests): whether all
/// items are selected, and whether the selection is partial.
pub fn selection_state(ids: &HashSet<String>, items: &[FileItem]) -> (bool, bool) {
    if items.is_empty() {
        return (false, false);
    }
    let selected = items.iter().filter(|item| ids.contains(&item.id)).count();
    (
        selected == items.len(),
        selected > 0 && selected < items.len(),
    )
}

/// Select-all checkbox for the currently loaded items.
#[component]
pub fn SelectAllCheckbox(
    items: RwSignal<Vec<FileItem>>,
    selected_ids: RwSignal<HashSet<String>>,
    #[prop(optional)] testid: Option<&'static str>,
) -> impl IntoView {
    let testid = testid.unwrap_or("select-all");
    view! {
        <label class="select-all-control" title=move || tr("files.select_all")>
            <span class="visually-hidden">{move || tr("files.select_all")}</span>
            <input
                type="checkbox"
                aria-label=move || tr("files.select_all")
                data-testid=testid
                prop:checked=move || selection_state(&selected_ids.get(), &items.get()).0
                prop:indeterminate=move || selection_state(&selected_ids.get(), &items.get()).1
                on:change=move |_| {
                    let list = items.get();
                    let (all, _) = selection_state(&selected_ids.get(), &list);
                    selected_ids.update(|ids| {
                        if all {
                            for item in &list {
                                ids.remove(&item.id);
                            }
                        } else {
                            for item in &list {
                                ids.insert(item.id.clone());
                            }
                        }
                    });
                }
            />
        </label>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::FileItem;

    fn item(id: &str) -> FileItem {
        FileItem {
            id: id.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn selection_state_covers_empty_all_partial() {
        let items = vec![item("a"), item("b")];
        let none: HashSet<String> = HashSet::new();
        assert_eq!(selection_state(&none, &items), (false, false));
        let one: HashSet<String> = ["a".to_string()].into_iter().collect();
        assert_eq!(selection_state(&one, &items), (false, true));
        let all: HashSet<String> = ["a".to_string(), "b".to_string()].into_iter().collect();
        assert_eq!(selection_state(&all, &items), (true, false));
        assert_eq!(selection_state(&all, &[]), (false, false));
    }
}
