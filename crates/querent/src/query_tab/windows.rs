//! The editor's window: the block cursor at the end of the text.

use gpui_kit::component::input::EditorState;
use gpui_kit::{
    Bounds, ContentMask, Entity, IntoElement, ParentElement as _, Styled as _, canvas, div, fill,
    point, size,
};

/// The share of the monospace font's size one character is wide.
const CHARACTER_WIDTH: f32 = 0.6;

/// The block cursor at the end of the text, where no character takes a range decoration.
pub(super) fn end_block_cursor(editor: &Entity<EditorState>) -> impl IntoElement + use<> {
    let editor = editor.clone();
    div().absolute().inset_0().child(
        canvas(
            |_, _, _| {},
            move |_, (), window, cx| {
                let theme = gpui_kit::component::Theme::global(cx);
                let (color, width) = (theme.caret, theme.mono_font_size * CHARACTER_WIDTH);
                let Some(geometry) = editor.read(cx).prepaint_caret_geometry() else {
                    return;
                };
                let caret = geometry.cursor_bounds();
                let height = geometry.line_height();
                // Vertical scrolling is not part of the caret's bounds; horizontal scrolling is.
                let top =
                    caret.top() + geometry.scroll_offset().y - (height - caret.size.height) / 2.;
                let cell = Bounds::new(point(caret.left(), top), size(width, height));
                let mask = ContentMask {
                    bounds: geometry.input_bounds(),
                };
                window.with_content_mask(Some(mask), |window| {
                    window.paint_quad(fill(cell, color));
                });
            },
        )
        .size_full(),
    )
}
