//! DioxusLabs' headless components, the two the hub uses (radio group, collapsible), and the helpers they share.

use std::sync::atomic::{AtomicUsize, Ordering};

use dioxus::prelude::*;
use dioxus_core::AttributeValue::Text;

pub use dioxus_attributes;

pub mod collapsible;
mod collection;
pub mod radio_group;

/// Generate a runtime-unique id.
fn use_unique_id() -> Signal<String> {
    static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

    #[allow(unused_mut)]
    let mut initial_value = use_hook(|| {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let id_str = format!("dxc-{id}");
        id_str
    });

    fullstack! {
        let server_id = dioxus::prelude::use_server_cached(move || {
            initial_value.clone()
        });
        initial_value = server_id;
    }
    use_signal(|| initial_value)
}

// Elements can only have one id so if the user provides their own, we must use it as the aria id.
fn use_id_or<T: Clone + PartialEq + 'static>(
    mut gen_id: Signal<T>,
    user_id: ReadSignal<Option<T>>,
) -> Memo<T> {
    // First, check if we have a user-provided ID
    let has_user_id = use_memo(move || user_id().is_some());

    // If we have a user ID, update the gen_id in an effect
    use_effect(move || {
        if let Some(id) = user_id() {
            gen_id.set(id);
        }
    });

    // Return the appropriate ID
    use_memo(move || {
        if has_user_id() {
            user_id().unwrap()
        } else {
            gen_id.peek().clone()
        }
    })
}

/// Allows some state to be either controlled or uncontrolled.
pub fn use_controlled<T: Clone + PartialEq + 'static>(
    prop: ReadSignal<Option<T>>,
    default: T,
    on_change: Callback<T>,
) -> (Memo<T>, Callback<T>) {
    let mut internal_value = use_signal(|| prop.cloned().unwrap_or(default));
    let value = use_memo(move || prop.cloned().unwrap_or_else(&*internal_value));

    let set_value = use_callback(move |x: T| {
        internal_value.set(x.clone());
        on_change.call(x);
    });

    (value, set_value)
}

/// Run some cleanup code when the component is unmounted if the effect was run.
fn use_effect_cleanup<F: FnOnce() + 'static>(#[allow(unused)] cleanup: F) {
    client!(crate::dioxus_core::use_drop(cleanup))
}

/// Run some cleanup code when the component is unmounted if the effect was run.
fn use_effect_with_cleanup<F: FnMut() -> C + 'static, C: FnOnce() + 'static>(mut effect: F) {
    let mut cleanup = use_hook(|| CopyValue::new(None as Option<C>));
    use_effect(move || {
        if let Some(cleanup) = cleanup.take() {
            cleanup();
        }
        cleanup.set(Some(effect()));
    });
    client!(crate::dioxus_core::use_drop(move || {
        if let Some(cleanup) = cleanup.take() {
            cleanup();
        }
    }))
}

/// Merge multiple attribute vectors.
///
/// Rules:
/// - Later lists win for the same (name, namespace) pair.
/// - `class` is concatenated with a single space separator (trimmed); last wins for volatility flag.
/// - Other attributes are overwritten by the last occurrence.
///
/// TODO: event handler attributes are not merged/combined yet.
pub fn merge_attributes(mut lists: Vec<Vec<Attribute>>) -> Vec<Attribute> {
    let mut merged = Vec::new();
    // The inputs are usually sorted by name, so we can do a k-way merge cheaply
    for list in &mut lists {
        list.sort_by_key(|a| a.name);
    }
    let mut iters: Vec<_> = lists
        .into_iter()
        .map(|l| l.into_iter().peekable())
        .collect();

    loop {
        // Find the minimum name among all current heads
        let min_name = iters
            .iter_mut()
            .filter_map(|it| it.peek().map(|a| a.name))
            .min();

        let Some(min_name) = min_name else {
            break;
        };

        // Collect all attributes with this name, grouped by namespace
        let mut by_namespace: Vec<Attribute> = Vec::new();

        for iter in &mut iters {
            while iter.peek().map(|a| a.name) == Some(min_name) {
                let attr = iter.next().unwrap();
                if let Some(existing) = by_namespace
                    .iter_mut()
                    .find(|a| a.namespace == attr.namespace)
                {
                    if attr.name == "class" {
                        let was_volatile = existing.volatile;
                        *existing = match (&existing.value, &attr.value) {
                            (Text(a), Text(b)) => Attribute {
                                name: attr.name,
                                namespace: attr.namespace,
                                volatile: was_volatile || attr.volatile,
                                value: Text(join_class(a, b)),
                            },
                            _ => attr,
                        };
                    } else {
                        *existing = attr;
                    }
                } else {
                    by_namespace.push(attr);
                }
            }
        }

        merged.extend(by_namespace);
    }

    merged
}

fn join_class(a: &str, b: &str) -> String {
    let (a, b) = (a.trim(), b.trim());
    if !a.is_empty() && !b.is_empty() {
        format!("{a} {b}")
    } else {
        format!("{a}{b}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attr(name: &'static str, value: &str) -> Attribute {
        Attribute {
            name,
            namespace: None,
            volatile: false,
            value: Text(value.to_string()),
        }
    }

    fn get_value(attr: &Attribute) -> &str {
        match &attr.value {
            Text(s) => s,
            _ => panic!("expected Text"),
        }
    }

    #[test]
    fn merge_empty_lists() {
        let result = merge_attributes(vec![]);
        assert!(result.is_empty());
    }

    #[test]
    fn merge_single_list() {
        let result = merge_attributes(vec![vec![attr("a", "1"), attr("b", "2")]]);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].name, "a");
        assert_eq!(result[1].name, "b");
    }

    #[test]
    fn merge_preserves_sorted_order() {
        let result = merge_attributes(vec![
            vec![attr("a", "1"), attr("c", "3")],
            vec![attr("b", "2"), attr("d", "4")],
        ]);
        assert_eq!(result.len(), 4);
        assert_eq!(result[0].name, "a");
        assert_eq!(result[1].name, "b");
        assert_eq!(result[2].name, "c");
        assert_eq!(result[3].name, "d");
    }

    #[test]
    fn later_list_overwrites() {
        let result = merge_attributes(vec![vec![attr("a", "first")], vec![attr("a", "second")]]);
        assert_eq!(result.len(), 1);
        assert_eq!(get_value(&result[0]), "second");
    }

    #[test]
    fn class_attributes_are_merged() {
        let result = merge_attributes(vec![vec![attr("class", "foo")], vec![attr("class", "bar")]]);
        assert_eq!(result.len(), 1);
        assert_eq!(get_value(&result[0]), "foo bar");
    }

    #[test]
    fn class_merge_trims_whitespace() {
        let result = merge_attributes(vec![
            vec![attr("class", "  foo  ")],
            vec![attr("class", "  bar  ")],
        ]);
        assert_eq!(get_value(&result[0]), "foo bar");
    }

    #[test]
    fn class_merge_handles_empty() {
        let result = merge_attributes(vec![vec![attr("class", "")], vec![attr("class", "bar")]]);
        assert_eq!(get_value(&result[0]), "bar");
    }

    #[test]
    fn mixed_attributes() {
        let result = merge_attributes(vec![
            vec![attr("class", "a"), attr("id", "x")],
            vec![attr("class", "b"), attr("id", "y")],
        ]);
        assert_eq!(result.len(), 2);
        // Should be sorted by name
        assert_eq!(result[0].name, "class");
        assert_eq!(result[1].name, "id");
        // class merged, id overwritten
        assert_eq!(get_value(&result[0]), "a b");
        assert_eq!(get_value(&result[1]), "y");
    }

    #[test]
    fn unsorted_input_still_works() {
        // Even if inputs aren't sorted, the function should handle it
        let result = merge_attributes(vec![
            vec![attr("z", "1"), attr("a", "2")],
            vec![attr("m", "3")],
        ]);
        assert_eq!(result.len(), 3);
        // Output should be sorted
        assert_eq!(result[0].name, "a");
        assert_eq!(result[1].name, "m");
        assert_eq!(result[2].name, "z");
    }

    #[test]
    fn volatile_flag_preserved_on_class_merge() {
        let mut a1 = attr("class", "foo");
        a1.volatile = true;
        let a2 = attr("class", "bar");

        let result = merge_attributes(vec![vec![a1], vec![a2]]);
        assert!(result[0].volatile);
    }
}
