//! Shared sort-pill control (review-fix round item 8).
//!
//! Replaces the native `<select>` + separate ↑/↓ button in all four
//! toolbars (Files, Images, Videos, Music) with the reference pill:
//! the current option's label with a direction arrow, opening a
//! dropdown with the option list. Clicking the active option flips
//! the direction; picking another option applies that option with
//! its natural direction (Name → ascending, everything else →
//! descending). The option list is the four keys the server sorts
//! by — data, not code, in the sense that the labels come from the
//! locale files (`files.sort_*`) and the keys from the list API.

use leptos::prelude::*;

use crate::click_outside::use_click_outside;
use crate::components::icons::Icon;
use crate::i18n::tr;

/// Sort options in display order: key + locale key of the label.
pub const SORT_OPTIONS: [(&str, &str); 4] = [
    ("modified", "files.sort_modified"),
    ("name", "files.sort_name"),
    ("size", "files.sort_size"),
    ("created", "files.sort_created"),
];

/// Label of the current sort option (pure, for tests).
pub fn sort_option_label(sort: &str) -> &'static str {
    SORT_OPTIONS
        .iter()
        .find(|(key, _)| *key == sort)
        .map(|(_, label)| *label)
        .unwrap_or("files.sort_modified")
}

/// Natural direction for an option (pure): Name sorts ascending,
/// everything else descending.
pub fn sort_default_ascending(sort: &str) -> bool {
    sort == "name"
}

/// Reference sort pill: a button showing the current option +
/// direction, opening the option dropdown.
#[component]
pub fn SortPill(
    sort: RwSignal<String>,
    ascending: RwSignal<bool>,
    #[prop(into)] on_change: Callback<()>,
) -> impl IntoView {
    let open: RwSignal<bool> = RwSignal::new(false);
    use_click_outside(
        open.into(),
        &[".sort-pill-wrap"],
        Callback::new(move |_| open.set(false)),
    );

    view! {
        <div class="sort-pill-wrap">
            <button
                type="button"
                class="btn sort-pill"
                data-testid="sort-pill"
                aria-haspopup="true"
                aria-expanded=move || open.get().to_string()
                title=move || tr(sort_option_label(&sort.get()))
                on:click=move |_| open.update(|o| *o = !*o)
            >
                <span>{move || tr(sort_option_label(&sort.get()))}</span>
                <span aria-hidden="true">{move || if ascending.get() { "↑" } else { "↓" }}</span>
                <Icon kind="chevron-down" />
            </button>
            <Show when=move || open.get() fallback=|| view! { <></> }>
                <div class="dropdown-menu sort-pill-menu" role="menu">
                    <For each=move || SORT_OPTIONS key=|(key, _)| *key let:item>
                        {move || {
                            let (key, label_key) = item;
                            let option_key = key;
                            let is_active = move || sort.get() == option_key;
                            view! {
                                <button
                                    type="button"
                                    role="menuitem"
                                    class:chip-active=is_active
                                    data-testid=format!("sort-option-{option_key}")
                                    on:click=move |_| {
                                        if sort.get_untracked() == option_key {
                                            ascending.update(|a| *a = !*a);
                                        } else {
                                            sort.set(option_key.to_string());
                                            ascending.set(sort_default_ascending(option_key));
                                        }
                                        open.set(false);
                                        on_change.run(());
                                    }
                                >
                                    <span>{move || tr(label_key)}</span>
                                    <Show when=is_active fallback=|| view! { <></> }>
                                        <Icon kind="check" />
                                    </Show>
                                </button>
                            }
                        }}
                    </For>
                </div>
            </Show>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_labels_and_directions() {
        assert_eq!(sort_option_label("modified"), "files.sort_modified");
        assert_eq!(sort_option_label("name"), "files.sort_name");
        assert_eq!(sort_option_label("size"), "files.sort_size");
        assert_eq!(sort_option_label("created"), "files.sort_created");
        assert_eq!(sort_option_label("bogus"), "files.sort_modified");
        assert!(sort_default_ascending("name"));
        assert!(!sort_default_ascending("modified"));
        assert!(!sort_default_ascending("size"));
        assert!(!sort_default_ascending("created"));
    }
}
