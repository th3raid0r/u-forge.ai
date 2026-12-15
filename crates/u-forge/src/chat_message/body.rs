//! Selectable, streaming chat bodies. No editor or input handler.
use std::{ops::Range, sync::Arc};

use gpui::{
    Anchor, App, Bounds, ClipboardItem, Context, FocusHandle, Focusable, Hsla, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, SharedString,
    TextAlign, TextRun, Window, WrappedLine, WrappedLineLayout, anchored, canvas, deferred, div,
    fill, font, point, prelude::*, px, rgb, rgba, size,
};
/// Vertical padding inside text fields (px).
const TEXT_FIELD_PAD_Y: f32 = 4.0;
/// Cached shaped text layout from the most recent paint, used for click-to-cursor mapping.
/// One shared layout per explicit '\n'-delimited line, paired with the byte offset where
/// that line starts in the content string. All fields use wrapped text for dynamic sizing.
struct BodyLayout(Vec<(usize, Arc<WrappedLineLayout>)>);

struct PreparedTextLine {
    byte_start: usize,
    byte_len: usize,
    y_offset: Pixels,
    layout: WrappedLine,
}

struct PreparedBodyPaint {
    lines: Vec<PreparedTextLine>,
    text_origin: Point<Pixels>,
    inner_width: Pixels,
    line_height: Pixels,
    selection: Option<Range<usize>>,
}
pub(super) struct MessageBody {
    content: String,
    /// Optional selection range (start..end) in UTF-8 byte offsets.
    selection: Option<Range<usize>>,
    focus: FocusHandle,
    /// Tracks the focused state from the previous render, so we can detect changes.
    was_focused: bool,
    /// Actual line height measured from font metrics, updated each paint.
    measured_line_h: f32,
    /// Element origin X in window coordinates, updated each paint.
    field_origin_x: f32,
    /// Element origin Y in window coordinates, updated each paint.
    field_origin_y: f32,
    /// Cached shaped layout from the most recent paint frame — used for click mapping.
    shaped_layout: Option<BodyLayout>,
    /// Total content height (in pixels) from the most recent paint — used to size the field div.
    content_height: f32,
    /// Byte offset where the current mouse drag started (for selection anchoring).
    drag_anchor: Option<usize>,
    text_color: Hsla,
    /// Window-coord position of an open right-click context menu, if any.
    /// Rendered via `deferred(anchored(...))` so it floats above siblings.
    context_menu_pos: Option<Point<Pixels>>,
}

impl MessageBody {
    pub(super) fn new(text: &str, color: Hsla, cx: &mut Context<Self>) -> Self {
        Self {
            content: text.to_string(),
            selection: None,
            focus: cx.focus_handle(),
            was_focused: false,
            measured_line_h: 29.0,
            field_origin_x: 0.0,
            field_origin_y: 0.0,
            shaped_layout: None,
            content_height: 0.0,
            drag_anchor: None,
            text_color: color,
            context_menu_pos: None,
        }
    }

    fn hit_test(&self, p: Point<Pixels>) -> usize {
        self.byte_for_click(
            f32::from(p.x) - self.field_origin_x - 6.,
            f32::from(p.y) - self.field_origin_y - TEXT_FIELD_PAD_Y,
        )
    }
    /// Map a click position (local to text area, after subtracting element origin
    /// and padding) to a UTF-8 byte offset into `self.content`.
    /// Uses the cached shaped layout from the most recent paint for exact glyph mapping.
    fn byte_for_click(&self, local_x: f32, local_y: f32) -> usize {
        let line_h = px(self.measured_line_h);
        match &self.shaped_layout {
            Some(BodyLayout(lines)) => {
                // Determine which explicit line was clicked by accumulating
                // the visual height of each WrappedLine.
                let mut y_acc = px(0.0);
                for (byte_start, wl) in lines {
                    let visual_rows = (wl.wrap_boundaries().len() + 1) as f32;
                    let line_visual_h = line_h * visual_rows;
                    if px(local_y) < y_acc + line_visual_h
                        || *byte_start == lines.last().map(|(b, _)| *b).unwrap_or(0)
                    {
                        let rel_y = px(local_y) - y_acc;
                        let pos = point(px(local_x), rel_y);
                        let idx = wl
                            .closest_index_for_position(pos, line_h)
                            .unwrap_or_else(|i| i);
                        return byte_start + idx;
                    }
                    y_acc += line_visual_h;
                }
                self.content.len()
            }
            None => {
                // No layout yet (first frame); clamp to content length.
                self.content
                    .len()
                    .min((local_x / self.measured_line_h.max(1.0) * 2.0) as usize)
            }
        }
    }

    /// Returns the selected substring, or None if there is no non-empty selection.
    pub(super) fn selected_text(&self) -> Option<String> {
        let sel = self.selection.as_ref()?;
        let start = sel.start.min(sel.end).min(self.content.len());
        let end = sel.start.max(sel.end).min(self.content.len());
        if start == end {
            return None;
        }
        Some(self.content[start..end].to_string())
    }

    /// Update content without resetting the selection — used during streaming so
    /// a user's active selection is not disrupted by each incoming token.
    pub(super) fn replace_content_preserving_selection(
        &mut self,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref mut sel) = self.selection {
            sel.start = sel.start.min(text.len());
            sel.end = sel.end.min(text.len());
        }
        self.content = text.to_string();
        cx.notify();
    }
}

impl Focusable for MessageBody {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Render for MessageBody {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let prepare_entity = cx.entity().clone();
        if focused != self.was_focused {
            self.was_focused = focused;
            self.context_menu_pos = None;
        }
        let display = self.content.clone();
        let text_hsla = self.text_color;
        let selection = self.selection.clone();
        let text_canvas = canvas(
            move |bounds, window, cx| {
                let rem_size = window.rem_size();
                let font_size = rem_size; // text_base = 1.0rem
                let line_height = (font_size * std::f32::consts::GOLDEN_RATIO).round();
                let mono_font = font(".SystemUIMonospacedFont");

                let pad_x = px(6.0);
                let pad_y = px(TEXT_FIELD_PAD_Y);
                let inner_w = bounds.size.width - pad_x * 2.0;
                let text_origin = bounds.origin + point(pad_x, pad_y);
                let wrap_width = Some(inner_w);
                let raw_lines: Vec<&str> = if display.is_empty() {
                    vec![""]
                } else {
                    display.split('\n').collect()
                };

                let mut byte_offset: usize = 0;
                let mut y_acc = px(0.0);

                let mut stored_lines = Vec::new();
                let mut prepared_lines = Vec::new();

                // Normalised selection range (start <= end).
                let sel_range = selection.as_ref().map(|s| {
                    let a = s.start.min(s.end);
                    let b = s.start.max(s.end);
                    a..b
                });

                for (line_idx, raw_line) in raw_lines.iter().enumerate() {
                    if !raw_line.is_empty() {
                        let line_text: SharedString = (*raw_line).to_string().into();
                        let run = TextRun {
                            len: raw_line.len(),
                            font: mono_font.clone(),
                            color: text_hsla,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        if let Ok(wrapped) = window.text_system().shape_text(
                            line_text,
                            font_size,
                            &[run],
                            wrap_width,
                            None,
                        ) {
                            for wl in wrapped {
                                let visual_rows = (wl.wrap_boundaries().len() + 1) as f32;
                                stored_lines.push((byte_offset, Arc::clone(&wl)));
                                prepared_lines.push(PreparedTextLine {
                                    byte_start: byte_offset,
                                    byte_len: raw_line.len(),
                                    y_offset: y_acc,
                                    layout: wl,
                                });
                                y_acc += line_height * visual_rows;
                            }
                        }
                    } else {
                        // Push an empty shaped line for click mapping.
                        let run = TextRun {
                            len: 0,
                            font: mono_font.clone(),
                            color: text_hsla,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        if let Ok(wrapped) = window.text_system().shape_text(
                            SharedString::from(""),
                            font_size,
                            &[run],
                            Some(inner_w),
                            None,
                        ) {
                            for wl in wrapped {
                                stored_lines.push((byte_offset, Arc::clone(&wl)));
                                prepared_lines.push(PreparedTextLine {
                                    byte_start: byte_offset,
                                    byte_len: 0,
                                    y_offset: y_acc,
                                    layout: wl,
                                });
                            }
                        }
                        y_acc += line_height;
                    }

                    byte_offset += raw_line.len();
                    if line_idx < raw_lines.len() - 1 {
                        byte_offset += 1; // '\n'
                    }
                }

                // Store hit-test state and measurements during prepaint.
                // Round content_height to whole pixels to prevent sub-pixel oscillation.
                let lh_f = f32::from(line_height);
                let origin_x = f32::from(bounds.origin.x);
                let origin_y = f32::from(bounds.origin.y);
                let total_content_h = (f32::from(y_acc) + TEXT_FIELD_PAD_Y * 2.0).round();
                prepare_entity.update(cx, |this, cx| {
                    let height_changed = (this.content_height - total_content_h).abs() >= 1.0;
                    this.shaped_layout = Some(BodyLayout(stored_lines));
                    this.field_origin_x = origin_x;
                    this.field_origin_y = origin_y;
                    this.measured_line_h = lh_f.max(1.0);
                    this.content_height = total_content_h;
                    if height_changed {
                        cx.notify();
                    }
                });

                PreparedBodyPaint {
                    lines: prepared_lines,
                    text_origin,
                    inner_width: inner_w,
                    line_height,
                    selection: sel_range,
                }
            },
            move |_, prepared, window, cx| {
                for line in prepared.lines {
                    let line_end = line.byte_start + line.byte_len;
                    if let Some(ref selection) = prepared.selection
                        && selection.start < line_end
                        && selection.end > line.byte_start
                    {
                        let in_start = selection.start.saturating_sub(line.byte_start);
                        let in_end = (selection.end - line.byte_start).min(line.byte_len);
                        let start_pos = line
                            .layout
                            .position_for_index(in_start, prepared.line_height);
                        let end_pos = line.layout.position_for_index(in_end, prepared.line_height);
                        if let (Some(start), Some(end)) = (start_pos, end_pos) {
                            let start_row = (f32::from(start.y) / f32::from(prepared.line_height))
                                .floor() as usize;
                            let end_row = (f32::from(end.y) / f32::from(prepared.line_height))
                                .floor() as usize;
                            for row in start_row..=end_row {
                                let row_y = prepared.line_height * row as f32;
                                let x0 = if row == start_row { start.x } else { px(0.0) };
                                let x1 = if row == end_row {
                                    end.x
                                } else {
                                    prepared.inner_width
                                };
                                if x1 > x0 {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(
                                                prepared.text_origin.x + x0,
                                                prepared.text_origin.y + line.y_offset + row_y,
                                            ),
                                            size(x1 - x0, prepared.line_height),
                                        ),
                                        rgba(0x585b7088),
                                    ));
                                }
                            }
                        }
                    }

                    let paint_origin = prepared.text_origin + point(px(0.0), line.y_offset);
                    let _ = line.layout.paint(
                        paint_origin,
                        prepared.line_height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
            },
        )
        .size_full();

        let dynamic_h = self.content_height.max(0.0);
        let field = div()
            .id(SharedString::from(format!(
                "tf-{}",
                cx.entity_id().as_u64()
            )))
            .relative()
            .w_full()
            .h(px(dynamic_h))
            .overflow_hidden()
            .track_focus(&self.focus);
        field
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    // Any left click inside the field dismisses an open context menu.
                    this.context_menu_pos = None;
                    // Convert window coordinates to text-area-local coordinates.
                    let byte = this.hit_test(event.position);
                    this.drag_anchor = Some(byte);
                    this.selection = Some(byte..byte);
                    cx.notify();
                }),
            )
            // With no selection, bubble to the whole-message menu.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    let has_selection = this.selection.as_ref().is_some_and(|s| s.start != s.end);
                    if !has_selection {
                        return;
                    }
                    window.focus(&this.focus, cx);
                    this.context_menu_pos = Some(event.position);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            // Clicking outside the field dismisses the menu. Using `on_mouse_down_out`
            // (capture phase, hit-test outside this element) means any click elsewhere
            // in the window — even on a neighbouring text field — closes this menu
            // before that click is handled.
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                if this.context_menu_pos.is_some() {
                    this.context_menu_pos = None;
                    cx.notify();
                }
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                if !event.dragging() || this.drag_anchor.is_none() {
                    return;
                }
                let anchor = this.drag_anchor.unwrap();
                let byte = this.hit_test(event.position);
                this.selection = Some(anchor..byte);
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseUpEvent, _window, cx| {
                    this.drag_anchor = None;
                    if let Some(ref sel) = this.selection
                        && sel.start == sel.end
                    {
                        this.selection = None;
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseUpEvent, _window, cx| {
                    this.drag_anchor = None;
                    if let Some(ref sel) = this.selection
                        && sel.start == sel.end
                    {
                        this.selection = None;
                    }
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                let key = event.keystroke.key.as_str();
                let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;

                // Escape closes an open context menu first (if any).
                if key == "escape" && this.context_menu_pos.is_some() {
                    this.context_menu_pos = None;
                    cx.notify();
                    return;
                }

                // Ctrl+A — select all.
                if key == "a" && ctrl {
                    this.selection = Some(0..this.content.len());
                    cx.notify();
                    return;
                }

                // Ctrl+C — copy selection.
                if key == "c"
                    && ctrl
                    && let Some(text) = this.selected_text()
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }))
            .child(text_canvas)
            .when_some(self.context_menu_pos, |el, pos| {
                let has_selection = self.selection.as_ref().is_some_and(|s| s.start != s.end);
                el.child(deferred(
                    anchored().position(pos).anchor(Anchor::TopLeft).child(
                        div()
                            .id("tf-ctx-menu")
                            .w(px(140.0))
                            .bg(rgb(0x313244))
                            .border_1()
                            .border_color(rgb(0x45475a))
                            .rounded(px(3.0))
                            .when(has_selection, |m| {
                                m.child(
                                    div()
                                        .id("tf-ctx-copy")
                                        .flex()
                                        .items_center()
                                        .h(px(24.0))
                                        .px_3()
                                        .text_xs()
                                        .text_color(rgba(0xcdd6f4ff))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgba(0x45475a88)))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _: &MouseDownEvent, _w, cx| {
                                                if let Some(text) = this.selected_text() {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(text),
                                                    );
                                                }
                                                this.context_menu_pos = None;
                                                cx.stop_propagation();
                                                cx.notify();
                                            }),
                                        )
                                        .child("Copy"),
                                )
                            }),
                    ),
                ))
            })
    }
}
