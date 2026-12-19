//! Private steps of --streaming-chat, not additional Kit commands.
use anyhow::{Context, Result, bail, ensure};
use gpui::{App, Bounds, ClipboardItem, Entity, Pixels, Window, base::text::TextViewState, px};
use u_forge::{AppView, GraphOnlyDriver};

const SELECTED: &str = "Café at dusk";

#[derive(Default)]
pub(super) struct Stream {
    source: String,
    tail: Option<Bounds<Pixels>>,
    reader: Option<(Pixels, Bounds<Pixels>)>,
}

impl Stream {
    pub(super) fn step(
        &mut self,
        line: &str,
        view: &Entity<AppView>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<()> {
        let delta = match line {
            "stream-start" => Some("**Café at dusk**".to_owned()),
            "stream-append" => Some(" beside the bell tower.".to_owned()),
            "stream-grow" => Some(
                (1..=32)
                    .map(|n| format!("\n\n**Watch {n}.** Mist rolls over the old bridge."))
                    .collect(),
            ),
            "stream-bells" => Some("\n\nThe bells ring twice.".to_owned()),
            "stream-owl" => Some("\n\nA white owl takes flight.".to_owned()),
            _ => None,
        };
        if let Some(delta) = delta {
            self.source.push_str(&delta);
            GraphOnlyDriver::stream_delta(view, &delta, cx);
            return Ok(());
        }

        let doc = GraphOnlyDriver::streaming_document(view, cx).context("missing live document")?;
        ensure!(
            !doc.read(cx).is_parsing() && doc.read(cx).rendered_text().source() == self.source,
            "{line}: stale parse"
        );
        let top = GraphOnlyDriver::stream_scroll_top(view, cx);
        let bounds = doc.read(cx).bounds();
        match line {
            "stream-focus" => {
                // Ask Kit for source-to-caret geometry for the paint probes.
                doc.update(cx, |state, cx| state.set_hit_testable(true, cx));
                doc.read(cx).focus_handle().clone().focus(window, cx);
                return Ok(());
            }
            "stream-check" => (),
            "stream-bottom" => {
                // Bottom-aligned list with just the question and live reply.
                ensure!(
                    top.item_ix == 2 && bounds.size.height > window.viewport_size().height,
                    "not pinned at the end: {top:?}, {bounds:?}"
                );
                if let Some(previous) = self.tail.replace(bounds) {
                    ensure!(
                        bounds.size.height > previous.size.height
                            && (bounds.bottom() - previous.bottom()).abs() < px(1.),
                        "tail did not follow growth: {previous:?} -> {bounds:?}"
                    );
                }
                eprintln!("{line}: {top:?}, document {bounds:?}");
                return Ok(());
            }
            "stream-reader-before" | "stream-reader-middle" | "stream-reader-after" => {
                ensure!(
                    top.item_ix == 0 && top.offset_in_item > px(0.),
                    "expected partial first row: {top:?}"
                );
                if line != "stream-reader-before" {
                    let (offset, previous) =
                        self.reader.context("missing initial reader position")?;
                    ensure!(
                        offset == top.offset_in_item
                            && previous.origin == bounds.origin
                            && bounds.size.height > previous.size.height,
                        "{line}: expected growth without moving reader: {offset:?} {previous:?} -> {top:?} {bounds:?}"
                    );
                }
                eprintln!("{line}: {top:?}, document {bounds:?}");
                self.reader = Some((top.offset_in_item, bounds));
            }
            _ => bail!("unknown streaming step: {line}"),
        }
        check_selection(&doc, &self.source, window, cx)
    }
}

fn check_selection(
    doc: &Entity<TextViewState>,
    source: &str,
    window: &Window,
    cx: &mut App,
) -> Result<()> {
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    ensure!(
        copied.as_deref() == Some(SELECTED),
        "unexpected clipboard: {copied:?}"
    );
    // A no-op second Copy must not pass on the first Copy's bytes.
    cx.write_to_clipboard(ClipboardItem::new_string("stale".into()));
    let color = gpui::base::Theme::global(cx).tokens.colors.selection;
    let quads = window.painted_quads();
    let painted = |offset| -> Result<bool> {
        let point = doc
            .read(cx)
            .bounds_for_source_offset(offset, Default::default())
            .context("missing caret bounds")?
            .center()
            .scale(window.scale_factor());
        Ok(quads.iter().any(|quad| {
            quad.background.as_solid() == Some(color)
                && quad.bounds.contains(&point)
                && quad.content_mask.bounds.contains(&point)
        }))
    };
    ensure!(
        painted("**Ca".len())? && painted("**Café at du".len())?,
        "original words not highlighted"
    );
    if let Some(offset) = source.find("side") {
        ensure!(!painted(offset)?, "highlight extended into appended text");
    }
    Ok(())
}
