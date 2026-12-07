//! The scrollable viewer widget and its state.

use std::sync::Arc;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Text;
use ratatui::widgets::{Block, StatefulWidget, Widget};

use crate::info::FileInfo;
use crate::view::{FormatView, ViewRegistry};

/// Retained state for a [`TuiView`]: the source bytes, its chosen view, what
/// is known about the file, the cached render, and the scroll position.
///
/// Content is kept as raw bytes so views that care about them — the hex view —
/// see the file exactly as it is on disk; text views decode it themselves.
///
/// The state re-renders lazily: the [`FormatView`] is only invoked when the
/// available width changes (first draw or terminal resize), so scrolling is
/// cheap. Scroll offsets are clamped against the viewport height recorded on
/// the previous draw.
pub struct ViewState {
    content: Vec<u8>,
    view: Arc<dyn FormatView>,
    info: Option<FileInfo>,
    cache: Option<Cached>,
    scroll: usize,
    /// Text rows visible on the last draw, used to clamp paging/scrolling.
    viewport: u16,
}

struct Cached {
    width: u16,
    text: Text<'static>,
    header: Option<Text<'static>>,
}

/// Content rows a header must leave free to be drawn at all.
const MIN_CONTENT_ROWS: usize = 3;

impl ViewState {
    /// Build state from raw `content` rendered by an explicit `view`.
    pub fn new(content: impl Into<String>, view: Arc<dyn FormatView>) -> Self {
        Self::from_bytes(content.into().into_bytes(), view)
    }

    /// Build state from raw `bytes` rendered by an explicit `view`.
    ///
    /// Unlike [`new`](Self::new) this imposes no encoding, so binary content
    /// reaches the view intact.
    pub fn from_bytes(bytes: impl Into<Vec<u8>>, view: Arc<dyn FormatView>) -> Self {
        Self {
            content: bytes.into(),
            view,
            info: None,
            cache: None,
            scroll: 0,
            viewport: 0,
        }
    }

    /// Build state by looking `path` up in `registry` to pick a view.
    ///
    /// Returns `None` if no registered view matches the path's extension. Use
    /// [`from_file_bytes`](Self::from_file_bytes) instead when the content may
    /// be binary: it also consults the bytes, so binary files reach the hex
    /// view.
    pub fn from_path(
        path: &std::path::Path,
        content: impl Into<String>,
        registry: &ViewRegistry,
    ) -> Option<Self> {
        let view = registry.find(path)?;
        Some(Self::new(content, view))
    }

    /// Build state for a file from its raw `bytes`, picking the view with
    /// [`ViewRegistry::find_for`].
    ///
    /// Binary content goes to whichever view claims it — the hex view, with
    /// the default registry — regardless of the path's extension. Returns
    /// `None` if nothing matches.
    ///
    /// The file's metadata is read from `path` into a [`FileInfo`], for views
    /// that show a [`file_header`](FormatView::file_header); a path that
    /// cannot be read leaves it unset.
    pub fn from_file_bytes(
        path: &std::path::Path,
        bytes: impl Into<Vec<u8>>,
        registry: &ViewRegistry,
    ) -> Option<Self> {
        let bytes = bytes.into();
        let view = registry.find_for(path, &bytes)?;
        let info = FileInfo::from_path(path).ok();
        Some(Self {
            info,
            ..Self::from_bytes(bytes, view)
        })
    }

    /// Attach what is known about the file, for the view's
    /// [`file_header`](FormatView::file_header).
    #[must_use]
    pub fn with_file_info(mut self, info: FileInfo) -> Self {
        self.set_file_info(Some(info));
        self
    }

    /// Replace (or, with `None`, drop) the file info. Invalidates the cache.
    pub fn set_file_info(&mut self, info: Option<FileInfo>) {
        self.info = info;
        self.cache = None;
    }

    /// What is known about the file, if anything.
    #[must_use]
    pub fn file_info(&self) -> Option<&FileInfo> {
        self.info.as_ref()
    }

    /// The view rendering this content.
    #[must_use]
    pub fn view(&self) -> &Arc<dyn FormatView> {
        &self.view
    }

    /// Replace the content, keeping the same view. Invalidates the cache and
    /// resets scroll to the top.
    pub fn set_content(&mut self, content: impl Into<String>) {
        self.set_bytes(content.into().into_bytes());
    }

    /// Replace the content with raw bytes, keeping the same view. Invalidates
    /// the cache and resets scroll to the top. The [file info](Self::file_info)
    /// is kept; update it with [`set_file_info`](Self::set_file_info) when the
    /// bytes come from a different file.
    pub fn set_bytes(&mut self, bytes: impl Into<Vec<u8>>) {
        self.content = bytes.into();
        self.cache = None;
        self.scroll = 0;
    }

    /// The raw content being viewed.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.content
    }

    /// Swap the view used to render the current content. Invalidates the cache.
    pub fn set_view(&mut self, view: Arc<dyn FormatView>) {
        self.view = view;
        self.cache = None;
    }

    /// Current scroll offset, in rendered rows from the top.
    #[must_use]
    pub fn scroll(&self) -> usize {
        self.scroll
    }

    /// Total rendered rows, or `0` before the first draw.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.cache.as_ref().map_or(0, |c| c.text.height())
    }

    /// Largest valid scroll offset given the last viewport height.
    #[must_use]
    pub fn max_scroll(&self) -> usize {
        self.line_count().saturating_sub(self.viewport as usize)
    }

    /// Scroll up by `n` rows.
    pub fn scroll_up(&mut self, n: usize) {
        self.scroll = self.scroll.saturating_sub(n);
    }

    /// Scroll down by `n` rows, clamped to [`max_scroll`](Self::max_scroll).
    pub fn scroll_down(&mut self, n: usize) {
        self.scroll = (self.scroll + n).min(self.max_scroll());
    }

    /// Scroll up by one viewport height.
    pub fn page_up(&mut self) {
        self.scroll_up(self.viewport as usize);
    }

    /// Scroll down by one viewport height.
    pub fn page_down(&mut self) {
        self.scroll_down(self.viewport as usize);
    }

    /// Jump to the top.
    pub fn scroll_to_top(&mut self) {
        self.scroll = 0;
    }

    /// Jump to the bottom.
    pub fn scroll_to_bottom(&mut self) {
        self.scroll = self.max_scroll();
    }

    /// Ensure the cache matches `width`, rendering via the view if needed.
    fn ensure(&mut self, width: u16) -> &Cached {
        let stale = self.cache.as_ref().is_none_or(|c| c.width != width);
        if stale {
            let text = self.view.render_bytes(&self.content, width);
            let header = self
                .info
                .as_ref()
                .and_then(|info| self.view.file_header(info, width));
            self.cache = Some(Cached {
                width,
                text,
                header,
            });
        }
        self.cache.as_ref().unwrap()
    }
}

/// A scrollable viewer widget.
///
/// The widget is stateless configuration; content, render cache and scroll
/// live in [`ViewState`]. Draw it with
/// [`StatefulWidget`](ratatui::widgets::StatefulWidget):
///
/// ```no_run
/// # use ratatui::{widgets::{Block, StatefulWidget}, layout::Rect, buffer::Buffer};
/// # use tui_view::{TuiView, ViewState, ViewRegistry};
/// # use std::sync::Arc;
/// # let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
/// # let reg = ViewRegistry::with_defaults();
/// # let view = reg.views()[0].clone();
/// let mut state = ViewState::new("# Hello", view);
/// TuiView::new()
///     .block(Block::bordered().title("README.md"))
///     .render(Rect::new(0, 0, 80, 24), &mut buf, &mut state);
/// ```
#[derive(Default)]
pub struct TuiView<'a> {
    block: Option<Block<'a>>,
}

impl<'a> TuiView<'a> {
    /// A viewer with no surrounding block.
    #[must_use]
    pub fn new() -> Self {
        Self { block: None }
    }

    /// Wrap the content in a [`Block`] (borders, title, padding).
    #[must_use]
    pub fn block(mut self, block: Block<'a>) -> Self {
        self.block = Some(block);
        self
    }
}

impl StatefulWidget for TuiView<'_> {
    type State = ViewState;

    fn render(self, area: Rect, buf: &mut Buffer, state: &mut ViewState) {
        // Resolve the drawing area inside the optional block.
        let inner = match &self.block {
            Some(b) => b.inner(area),
            None => area,
        };
        if let Some(block) = self.block {
            block.render(area, buf);
        }
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        // Render (or reuse) the wrapped text for this width.
        let cached = state.ensure(inner.width);

        // Pin the header, if any, over the content — unless it would crowd
        // the content out.
        let mut content = inner;
        if let Some(header) = &cached.header {
            let rows = header.lines.len();
            if rows + MIN_CONTENT_ROWS <= inner.height as usize {
                for (line, y) in header.lines.iter().zip(inner.y..) {
                    buf.set_line(inner.x, y, line, inner.width);
                }
                // `rows` fits in `inner.height`, a u16, per the check above.
                let rows = u16::try_from(rows).unwrap_or(inner.height);
                content.y += rows;
                content.height -= rows;
            }
        }

        // Clamp scroll against the rows left for content.
        let total = cached.text.height();
        state.viewport = content.height;
        let max = total.saturating_sub(content.height as usize);
        if state.scroll > max {
            state.scroll = max;
        }

        let text = &state.cache.as_ref().unwrap().text;
        let start = state.scroll;
        let end = (start + content.height as usize).min(text.lines.len());
        for (line, y) in text.lines[start..end]
            .iter()
            .zip(content.y..content.bottom())
        {
            buf.set_line(content.x, y, line, content.width);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::text::Line;

    /// Shows its file header as one line holding the path.
    struct Headed;
    impl FormatView for Headed {
        fn name(&self) -> &'static str {
            "Headed"
        }
        fn extensions(&self) -> &[&str] {
            &[]
        }
        fn render(&self, content: &str, _width: u16) -> Text<'static> {
            Text::from(content.to_owned())
        }
        fn file_header(&self, info: &FileInfo, _width: u16) -> Option<Text<'static>> {
            Some(Text::from(Line::from(info.path().display().to_string())))
        }
    }

    fn rows(buf: &Buffer) -> Vec<String> {
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    fn draw(state: &mut ViewState, height: u16) -> Vec<String> {
        let area = Rect::new(0, 0, 10, height);
        let mut buf = Buffer::empty(area);
        TuiView::new().render(area, &mut buf, state);
        rows(&buf)
    }

    #[test]
    fn header_is_pinned_above_scrolling_content() {
        let mut state = ViewState::new("a\nb\nc\nd\ne\nf", Arc::new(Headed))
            .with_file_info(FileInfo::new("f.bin", 1));
        assert_eq!(draw(&mut state, 4), ["f.bin", "a", "b", "c"]);
        state.scroll_down(2);
        assert_eq!(draw(&mut state, 4), ["f.bin", "c", "d", "e"]);
        // The viewport excludes the header, so the last row is reachable.
        state.scroll_to_bottom();
        assert_eq!(draw(&mut state, 4), ["f.bin", "d", "e", "f"]);
    }

    #[test]
    fn header_yields_to_a_short_viewport() {
        let mut state =
            ViewState::new("a\nb", Arc::new(Headed)).with_file_info(FileInfo::new("f.bin", 1));
        assert_eq!(draw(&mut state, 3), ["a", "b", ""]);
    }

    #[test]
    fn no_header_without_file_info() {
        let mut state = ViewState::new("a\nb", Arc::new(Headed));
        assert_eq!(draw(&mut state, 5), ["a", "b", "", "", ""]);
    }
}
