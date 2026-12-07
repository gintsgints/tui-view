//! # tui-view
//!
//! A [ratatui](https://ratatui.rs) widget library for viewing text files
//! through **pluggable, per-format views**.
//!
//! The crate splits into three pieces:
//!
//! - [`FormatView`] — the plugin trait. Implement it to teach the viewer a new
//!   file format. It turns raw content into styled, width-wrapped [`Text`].
//! - [`ViewRegistry`] — an ordered set of views; picks one for a file by
//!   extension, or by sniffing its bytes.
//! - [`TuiView`] + [`ViewState`] — a scrollable widget that renders whatever a
//!   view produced and remembers scroll position and a render cache.
//!
//! A [Markdown view](plugins::markdown::MarkdownView) ships behind the default
//! `markdown` feature and is the reference plugin. The
//! [hex view](plugins::hex::HexView) is the fallback for binary files: with
//! [`ViewRegistry::find_for`] it claims any content that is not text, so no
//! file is unopenable. Opened with [`ViewState::from_file_bytes`], it shows a
//! small header over the dump with what the OS knows about the file — the
//! application that opens it, its size and its dates — see [`FileInfo`].
//!
//! ## Source code
//!
//! The Tree-sitter view (`plugins::treesitter::TreeSitterView`) highlights
//! source files from the language's own grammar. It is opt-in — a grammar is a
//! C parser — with one `lang-*` cargo feature per language and `languages` for
//! all of them:
//!
//! ```toml
//! tui-view = { version = "0.1", features = ["lang-rust", "lang-python"] }
//! ```
//!
//! Enabled languages are registered by [`ViewRegistry::with_defaults`], and a
//! language that is not bundled can be added from any grammar crate without
//! touching this crate — see the `plugins::treesitter` module docs.
//!
//! ## Archives
//!
//! The ZIP view (`plugins::zip::ZipView`) is opt-in behind the `zip` feature.
//! It lists an archive's first level — the files and directories under its
//! root, nested entries folded into the directory that holds them — reading
//! only the central directory, so nothing is decompressed:
//!
//! ```toml
//! tui-view = { version = "0.1", features = ["zip"] }
//! ```
//!
//! ## Binary files
//!
//! ```no_run
//! use std::path::Path;
//! use tui_view::{ViewRegistry, ViewState};
//!
//! let registry = ViewRegistry::with_defaults();
//! let path = Path::new("logo.png");
//! let bytes = std::fs::read(path).unwrap();
//! // Picks the hex view: the content is binary, whatever the extension says.
//! let state = ViewState::from_file_bytes(path, bytes, &registry).unwrap();
//! assert_eq!(state.view().name(), "Hex");
//! ```
//!
//! ## Quick start
//!
//! ```no_run
//! use std::path::Path;
//! use tui_view::{TuiView, ViewState, ViewRegistry};
//! use ratatui::widgets::Block;
//!
//! let registry = ViewRegistry::with_defaults();
//! let content = std::fs::read_to_string("README.md").unwrap();
//! let mut state =
//!     ViewState::from_path(Path::new("README.md"), content, &registry).unwrap();
//!
//! // In your draw loop:
//! # let mut terminal: ratatui::Terminal<ratatui::backend::TestBackend> = todo!();
//! terminal.draw(|f| {
//!     let widget = TuiView::new().block(Block::bordered().title("README.md"));
//!     f.render_stateful_widget(widget, f.area(), &mut state);
//! }).unwrap();
//!
//! // On key events:
//! state.scroll_down(1);
//! state.page_up();
//! ```
//!
//! ## Adding a format
//!
//! ```
//! use std::sync::Arc;
//! use ratatui::text::Text;
//! use tui_view::{FormatView, ViewRegistry};
//!
//! struct PlainText;
//! impl FormatView for PlainText {
//!     fn name(&self) -> &'static str { "Plain text" }
//!     fn extensions(&self) -> &[&str] { &["txt", "log"] }
//!     fn render(&self, content: &str, _width: u16) -> Text<'static> {
//!         Text::from(content.to_owned())
//!     }
//! }
//!
//! let mut registry = ViewRegistry::with_defaults();
//! registry.register(Arc::new(PlainText));
//! ```

pub mod info;
mod view;
mod widget;

#[cfg(any(feature = "plaintext", feature = "treesitter"))]
mod wrap;

pub mod plugins;

pub use info::FileInfo;
pub use view::{is_binary, FormatView, ViewRegistry};
pub use widget::{TuiView, ViewState};

// Re-export for convenience so downstream code needn't depend on ratatui's
// exact version to name the render output type.
pub use ratatui::text::Text;
