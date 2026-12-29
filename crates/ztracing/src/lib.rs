//! gpui and its `sum_tree` are Apache-licensed, but mark functions for Zed's profiler
//! with an attribute from `ztracing`, which is GPL-licensed. muxel is also sold under a
//! commercial licence, so the `[patch]` in the workspace's `Cargo.toml` puts this crate
//! in its place. It was written from how gpui uses the attribute, not from Zed's code.
//! If a new gpui needs more of it, add that here in the same way.

use proc_macro::TokenStream;

/// Leaves the function as it is: muxel has no profiler to tell about it.
#[proc_macro_attribute]
pub fn instrument(_how: TokenStream, function: TokenStream) -> TokenStream {
    function
}
