//! DOM helpers for `?select=` highlighting and focus restore
//! (FL-03, FL-08).
//!
//! `select_param` is pure and unit-tested; the flash/focus helpers
//! are thin wrappers over `document.get_element_by_id` so the
//! callers stay declarative. The highlight ring uses the same accent
//! treatment as `.selected` but a distinct class
//! (`.select-highlight`) so it never reads as a selection; it clears
//! itself after [`SELECT_HIGHLIGHT_MS`] and any component can clear
//! it sooner on the next user interaction via
//! [`clear_select_highlight`].

use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::constants::SELECT_HIGHLIGHT_MS;

/// Read the `select` query parameter out of a location search
/// string (`"?select=<id>&..."`), percent-decoding it. `None` when
/// absent or empty. Item ids are UUIDs in practice, so decoding is
/// a safety net, not the common path.
pub fn select_param(search: &str) -> Option<String> {
    let query = search.strip_prefix('?').unwrap_or(search);
    query.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        if name != "select" || value.is_empty() {
            return None;
        }
        Some(percent_decode(value))
    })
}

/// Minimal percent-decoding for a query value: `%XX` bytes and `+`
/// (form-encoding for a space). Malformed `%` sequences are left
/// as-is instead of failing the whole lookup.
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = |byte: u8| match byte {
                    b'0'..=b'9' => Some(byte - b'0'),
                    b'a'..=b'f' => Some(byte - b'a' + 10),
                    b'A'..=b'F' => Some(byte - b'A' + 10),
                    _ => None,
                };
                match (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                    (Some(high), Some(low)) => {
                        out.push(high * 16 + low);
                        index += 3;
                    }
                    _ => {
                        out.push(b'%');
                        index += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Scroll the element with this DOM id into view and flash the
/// temporary select-highlight ring on it (FL-03). No-op when the
/// element is not in the document yet (the caller retries on the
/// next render pass). The ring clears itself after
/// [`SELECT_HIGHLIGHT_MS`].
pub fn flash_element_by_id(id: &str) {
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    let Some(element) = document.get_element_by_id(id) else {
        return;
    };
    element.scroll_into_view();
    let _ = element.class_list().add_1("select-highlight");
    let id = id.to_string();
    spawn_local(async move {
        crate::api::sleep_ms(SELECT_HIGHLIGHT_MS).await;
        if let Some(document) = web_sys::window().and_then(|window| window.document())
            && let Some(element) = document.get_element_by_id(&id)
        {
            let _ = element.class_list().remove_1("select-highlight");
        }
    });
}

/// Remove the select-highlight ring from every element that has it
/// (FL-03: clears on the next user interaction).
pub fn clear_select_highlight() {
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    let Ok(nodes) = document.query_selector_all(".select-highlight") else {
        return;
    };
    for index in 0..nodes.length() {
        if let Some(node) = nodes.get(index)
            && let Ok(element) = node.dyn_into::<web_sys::Element>()
        {
            let _ = element.class_list().remove_1("select-highlight");
        }
    }
}

/// Read the non-standard `webkitRelativePath` property of a picked
/// file (FL-35 folder upload): web-sys has no binding for it, so read
/// it through `Reflect`. Empty when the browser does not set it (a
/// plain file pick, or a browser without folder uploads).
pub fn webkit_relative_path(file: &web_sys::File) -> String {
    js_sys::Reflect::get(
        file.unchecked_ref(),
        &wasm_bindgen::JsValue::from_str("webkitRelativePath"),
    )
    .ok()
    .and_then(|value| value.as_string())
    .unwrap_or_default()
}

/// Move keyboard focus to the element with this DOM id (FL-08:
/// returning focus to the originating list item when a panel
/// closes). No-op when the element is absent or not focusable.
pub fn focus_element_by_id(id: &str) {
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    if let Some(element) = document.get_element_by_id(id)
        && let Ok(focusable) = element.dyn_into::<web_sys::HtmlElement>()
    {
        let _ = focusable.focus();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_param_reads_the_id_and_ignores_other_params() {
        assert_eq!(
            select_param("?select=file-123&sort=updated_at"),
            Some("file-123".to_string())
        );
        assert_eq!(select_param("?sort=updated_at"), None);
        assert_eq!(select_param(""), None);
        assert_eq!(select_param("?select="), None);
        // No leading question mark.
        assert_eq!(select_param("select=file-9"), Some("file-9".to_string()));
    }

    #[test]
    fn select_param_percent_decodes_the_value() {
        assert_eq!(
            select_param("?select=file%20name"),
            Some("file name".to_string())
        );
        assert_eq!(select_param("?select=a+b"), Some("a b".to_string()));
        // Malformed escapes survive as-is.
        assert_eq!(select_param("?select=100%zz"), Some("100%zz".to_string()));
    }
}
