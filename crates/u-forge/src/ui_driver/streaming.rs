//! Private steps of --streaming-chat, not additional Kit commands.
use anyhow::{Context, Result, bail, ensure};
use gpui::{App, ClipboardItem, Entity, Window};
use u_forge::{AppView, GraphOnlyDriver};

const SELECTED: &str = "Café at dusk";

#[derive(Default)]
pub(super) struct Stream {
    source: String,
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
            "stream-start" => Some("**Café at dusk**"),
            "stream-append" => Some(" beside the bell tower."),
            _ => None,
        };
        if let Some(delta) = delta {
            self.source.push_str(delta);
            GraphOnlyDriver::stream_delta(view, delta, cx);
            return Ok(());
        }

        let doc = GraphOnlyDriver::streaming_document(view, cx).context("missing live document")?;
        ensure!(
            doc.read(cx).rendered_text().source() == self.source,
            "{line}: stale parse"
        );
        match line {
            "stream-focus" => {
                // Ask Kit for source-to-caret geometry for the paint probes.
                doc.update(cx, |state, cx| state.set_hit_testable(true, cx));
                doc.read(cx).focus_handle().clone().focus(window, cx);
            }
            "stream-check" => {
                let copied = cx.read_from_clipboard().and_then(|item| item.text());
                ensure!(
                    copied.as_deref() == Some(SELECTED),
                    "unexpected clipboard: {copied:?}"
                );
                // A no-op second Copy must not pass on the first Copy's bytes.
                cx.write_to_clipboard(ClipboardItem::new_string("stale".into()));
                let color = gpui::base::Theme::global(cx).tokens.colors.selection;
                let painted = |offset| -> Result<bool> {
                    let point = doc
                        .read(cx)
                        .bounds_for_source_offset(offset, Default::default())
                        .context("missing caret bounds")?
                        .center()
                        .scale(window.scale_factor());
                    Ok(window.painted_quads().iter().any(|quad| {
                        quad.background.as_solid() == Some(color)
                            && quad.bounds.contains(&point)
                            && quad.content_mask.bounds.contains(&point)
                    }))
                };
                ensure!(
                    painted("**Ca".len())? && painted("**Café at du".len())?,
                    "original words not highlighted"
                );
                if let Some(offset) = self.source.find("side") {
                    ensure!(!painted(offset)?, "highlight extended into appended text");
                }
            }
            _ => bail!("unknown streaming step: {line}"),
        }
        Ok(())
    }
}
