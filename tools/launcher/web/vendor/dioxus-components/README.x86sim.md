# DioxusLabs components, vendored

`primitives/` (dioxus-primitives) and `dioxus-attributes/` from https://github.com/DioxusLabs/components at commit
2551f9c4b4dfc305a75e03ac59a647b087899397, MIT OR Apache-2.0 (LICENSE-MIT, LICENSE-APACHE). The crates aren't on
crates.io.

Changes for x86Sim:
- Only the two components the hub uses are kept: the radio group (`radio_group.rs`, ui.rs `Seg`) and the collapsible
  (`collapsible.rs`, ui.rs `Fold`), with what they need: `collection.rs` (roving focus) less the parts only other
  components called, and in `lib.rs` the id, controlled-state, cleanup and `merge_attributes` helpers. The other
  components run JavaScript strings through `document::eval` or set an inline style, which the page's CSP refuses;
  the hub uses native dialogs, popovers, `<select>` and range inputs instead. Take a component back from the commit
  above when one is needed.
- The workspace-inherited dependency versions (dioxus) are written out, and `dioxus` has no default features:
  otherwise they turn on the logger, manganis, devtools and more for the whole page.
- Nothing may use manganis `asset!()`: it bakes the absolute path of its source file into the WebAssembly, so the
  page's bytes would depend on where cargo keeps the sources, and CI's `build/web.sh --check` couldn't match the
  committed build (upstream's focus-trap script was one).
