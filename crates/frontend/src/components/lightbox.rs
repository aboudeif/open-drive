//! Gallery lightbox (doc 02 FR-D3, NFR-I1).
//!
//! Focus-trapped `role="dialog"` with `aria-modal`; arrow keys move to
//! the previous/next image, Home/End jump to first/last, Enter/Space
//! open (handled by the thumbnail button), Escape closes, and focus is
//! restored to the originating thumbnail on close. Touch swipe moves
//! between images. The lightbox shows the separate 1280 px image, not
//! the 256 px grid thumbnail (doc 02 FR-D4). Images lazy-load in the grid.

use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::api::FileItem;
use crate::components::file_name::FileName;
use crate::components::icons::Icon;
use crate::constants::{FOCUSABLE_SELECTOR, LIGHTBOX_SWIPE_THRESHOLD_PX, THUMBNAIL_LIGHTBOX_PX};
use crate::i18n::{tr, tr_params};

/// Lightbox for a gallery. `origin_id` is the DOM id of the thumbnail
/// that opened it, so focus returns there on close.
#[component]
pub fn Lightbox(
    images: Vec<FileItem>,
    start_index: usize,
    origin_id: String,
    #[prop(into)] on_close: Callback<()>,
) -> impl IntoView {
    // Plain `Vec` clones (not `Rc`): the `Show` closures below must be
    // `Fn + Send + Sync`, and `Rc` is neither `Send` nor `Sync`, so each
    // closure owns its own clone of the list.
    let index: RwSignal<usize> = RwSignal::new(start_index.min(images.len().saturating_sub(1)));
    let touch_start_x: RwSignal<Option<i32>> = RwSignal::new(None);
    let total = images.len();

    // Handlers are shared by keyboard, buttons and swipe, so each is an
    // `Rc` closure cloned into every `move` handler that needs it.
    let close = std::rc::Rc::new(move || {
        on_close.run(());
        // Restore focus to the originating thumbnail (FR-D3).
        if let Some(document) = web_sys::window().and_then(|window| window.document())
            && let Some(element) = document.get_element_by_id(&origin_id)
            && let Ok(focusable) = element.dyn_into::<web_sys::HtmlElement>()
        {
            let _ = focusable.focus();
        }
    });
    let close_for_key = close.clone();
    let close_for_button = close.clone();
    let close_for_overlay = close.clone();

    let go_prev = std::rc::Rc::new(move || {
        if total == 0 {
            return;
        }
        index.update(|current| {
            *current = if *current == 0 {
                total - 1
            } else {
                *current - 1
            };
        });
    });
    let go_next = std::rc::Rc::new(move || {
        if total == 0 {
            return;
        }
        index.update(|current| {
            *current = if *current + 1 >= total {
                0
            } else {
                *current + 1
            };
        });
    });
    let go_first = std::rc::Rc::new(move || index.set(0));
    let go_last = std::rc::Rc::new(move || index.set(total.saturating_sub(1)));
    let prev_for_key = go_prev.clone();
    let next_for_key = go_next.clone();
    let first_for_key = go_first.clone();
    let last_for_key = go_last.clone();
    let prev_for_touch = go_prev.clone();
    let next_for_touch = go_next.clone();
    let prev_for_button = go_prev.clone();
    let next_for_button = go_next.clone();

    // Focus the dialog itself on mount so keyboard input lands here.
    Effect::new(move |_| {
        if let Some(document) = web_sys::window().and_then(|window| window.document())
            && let Some(element) = document.get_element_by_id("lightbox-dialog")
            && let Ok(focusable) = element.dyn_into::<web_sys::HtmlElement>()
        {
            let _ = focusable.focus();
        }
    });

    let on_keydown = move |ev: leptos::ev::KeyboardEvent| {
        match ev.key().as_str() {
            "Escape" => {
                ev.prevent_default();
                close_for_key();
            }
            "ArrowLeft" => {
                ev.prevent_default();
                prev_for_key();
            }
            "ArrowRight" => {
                ev.prevent_default();
                next_for_key();
            }
            "Home" => {
                ev.prevent_default();
                first_for_key();
            }
            "End" => {
                ev.prevent_default();
                last_for_key();
            }
            "Tab" => {
                // Focus trap: cycle within the dialog (FR-D3).
                if let Some(document) = web_sys::window().and_then(|window| window.document())
                    && let Some(dialog) = document.get_element_by_id("lightbox-dialog")
                    && let Ok(list) = dialog.query_selector_all(FOCUSABLE_SELECTOR)
                    && list.length() > 0
                {
                    let first = list
                        .get(0)
                        .and_then(|node| node.dyn_into::<web_sys::HtmlElement>().ok());
                    let last = list
                        .get(list.length() - 1)
                        .and_then(|node| node.dyn_into::<web_sys::HtmlElement>().ok());
                    let active = document.active_element();
                    let shift = ev.shift_key();
                    let at_first = active
                        .as_ref()
                        .zip(first.as_ref())
                        .is_some_and(|(a, f)| a.is_same_node(Some(f)));
                    let at_last = active
                        .as_ref()
                        .zip(last.as_ref())
                        .is_some_and(|(a, l)| a.is_same_node(Some(l)));
                    if shift && at_first {
                        ev.prevent_default();
                        if let Some(last) = last {
                            let _ = last.focus();
                        }
                    } else if !shift && at_last {
                        ev.prevent_default();
                        if let Some(first) = first {
                            let _ = first.focus();
                        }
                    }
                }
            }
            _ => {}
        }
    };

    let on_touch_start = move |ev: leptos::ev::TouchEvent| {
        if let Some(touch) = ev.touches().get(0) {
            touch_start_x.set(Some(touch.client_x()));
        }
    };
    let on_touch_end = move |ev: leptos::ev::TouchEvent| {
        if let (Some(start), Some(touch)) = (touch_start_x.get(), ev.changed_touches().get(0)) {
            let delta = touch.client_x() - start;
            if delta > LIGHTBOX_SWIPE_THRESHOLD_PX {
                prev_for_touch();
            } else if delta < -LIGHTBOX_SWIPE_THRESHOLD_PX {
                next_for_touch();
            }
        }
        touch_start_x.set(None);
    };

    let images_for_view = images.clone();
    let images_for_name = images.clone();
    view! {
        <div class="lightbox-overlay" on:click=move |_| close_for_overlay()>
            <div
                id="lightbox-dialog"
                class="lightbox"
                role="dialog"
                aria-modal="true"
                aria-label=move || tr("images.lightbox_title")
                tabindex="-1"
                data-testid="lightbox"
                on:click=move |ev| ev.stop_propagation()
                on:keydown=on_keydown
                on:touchstart=on_touch_start
                on:touchend=on_touch_end
            >
                <div class="lightbox-bar">
                    <span aria-live="polite" data-testid="lightbox-counter">
                        {move || tr_params(
                            "images.lightbox_counter",
                            &[
                                ("current", &(index.get() + 1).to_string()),
                                ("total", &total.to_string()),
                            ],
                        )}
                    </span>
                    <button
                        type="button"
                        class="btn"
                        data-testid="lightbox-close"
                        aria-label=move || tr("images.lightbox_close")
                        on:click=move |_| close_for_button()
                    ><Icon kind="close" /></button>
                </div>
                <div class="lightbox-image-wrap">
                    <button
                        type="button"
                        class="btn lightbox-nav"
                        data-testid="lightbox-prev"
                        aria-label=move || tr("images.lightbox_previous")
                        on:click=move |_| prev_for_button()
                    ><Icon kind="chevron-left" /></button>
                    <Show
                        when={
                            let images = images.clone();
                            move || !images.is_empty()
                        }
                        fallback=|| view! { <p>{move || tr("images.empty")}</p> }
                    >
                        {let images_for_view = images_for_view.clone(); move || {
                            let current = images_for_view.get(index.get()).cloned();
                            current.map(|image| {
                                let alt = image.name.clone();
                                let src = image.lightbox_url();
                                view! {
                                    <img
                                        src=src
                                        alt=alt
                                        data-testid="lightbox-image"
                                        width=THUMBNAIL_LIGHTBOX_PX.to_string()
                                    />
                                }
                            })
                        }}
                    </Show>
                    <button
                        type="button"
                        class="btn lightbox-nav"
                        data-testid="lightbox-next"
                        aria-label=move || tr("images.lightbox_next")
                        on:click=move |_| next_for_button()
                    ><Icon kind="chevron-right" /></button>
                </div>
                <p class="lightbox-name">
                    {let images_for_name = images_for_name.clone(); move || images_for_name.get(index.get()).map(|image| view! { <FileName name=image.name.clone() /> }.into_any()).unwrap_or_else(|| ().into_any())}
                </p>
            </div>
        </div>
    }
}
