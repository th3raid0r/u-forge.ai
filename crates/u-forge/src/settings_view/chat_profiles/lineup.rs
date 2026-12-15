//! A draft preference, not a device selection or a cache request.
use super::*;
use u_forge_core::config::ChatLineup;

impl SettingsView {
    fn set_lineup(&mut self, lineup: ChatLineup, cx: &mut Context<Self>) {
        // Freeze an empty logical list before clearing the last exact entry;
        // removing a saved list isn't a request to install the factory presets.
        if lineup.ids().is_empty() {
            let mut pair = self.draft.backend_profiles();
            pair.picker_mut(pair.active);
            self.draft = pair.project(&self.draft);
        }
        self.draft.models.chat_lineup = lineup;
        self.rebuild_chat_choices();
        self.mark_dirty(cx);
    }

    fn add_to_lineup(&mut self, cx: &mut Context<Self>) {
        let mut ids = self.draft.models.chat_lineup.ids().to_vec();
        ids.push(
            self.chooser
                .lineup_input
                .read(cx)
                .value(cx)
                .trim()
                .to_owned(),
        );
        match ChatLineup::try_from(ids) {
            Ok(lineup) => {
                self.set_lineup(lineup, cx);
                self.chooser
                    .lineup_input
                    .update(cx, |field, cx| field.set_content("", cx));
            }
            Err(error) => {
                self.status = Some(error.into());
                cx.notify();
            }
        }
    }

    pub(super) fn lineup_controls(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let ids = self.draft.models.chat_lineup.ids();
        let chat = &self.draft.chat;
        let profiles = self.chat_choices();
        let mut section = div().flex_none().flex().flex_col().gap_2()
            .child(format!("Auto lineup · {}/{}", ids.len(), ChatLineup::LIMIT))
            .child("Unpinned Auto tries runnable favorites on each device in order, then uses the usual recommendations. Missing entries stay saved and never request downloads.");
        if !chat.unpinned_auto() {
            section = section.child("Lineup paused by your chat choice. Select Auto to use it.");
        }
        for (i, id) in ids.iter().enumerate() {
            let status = match profiles {
                None => "Not verified",
                Some(p)
                    if p.choices().iter().any(|choice| {
                        choice.model == *id
                            && !(chat.mode().defers_gpu() && choice.device() == ChatDevice::Gpu)
                    }) =>
                {
                    "Runnable"
                }
                Some(_) => "Unavailable in this profile",
            };
            let mut row = div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .child(format!("{}. {id}", i + 1)),
                )
                .child(status);
            for (action, label, target) in [
                ("up", "Up", i.checked_sub(1)),
                ("down", "Down", (i + 1 < ids.len()).then_some(i + 1)),
                ("remove", "Remove", Some(i)),
            ] {
                let key = format!("lineup-{action}-{i}");
                let mut button = Button::new(key.clone())
                    .label(label)
                    .disabled(target.is_none());
                if let Some(target) = target {
                    let mut next = ids.to_vec();
                    if target == i {
                        next.remove(i);
                    } else {
                        next.swap(i, target);
                    }
                    let lineup = ChatLineup::try_from(next)
                        .expect("reordering or removing preserves valid IDs");
                    button = button.on_click(
                        cx.listener(move |view, _, _, cx| view.set_lineup(lineup.clone(), cx)),
                    );
                }
                row = row.child(div().debug_selector(move || key.clone()).child(button));
            }
            section = section.child(row);
        }
        section.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .debug_selector(|| "lineup-input".into())
                        .child(self.chooser.lineup_input.clone()),
                )
                .child(
                    div().debug_selector(|| "lineup-add".into()).child(
                        Button::new("lineup-add")
                            .label("Add")
                            .disabled(ids.len() == ChatLineup::LIMIT)
                            .on_click(cx.listener(|view, _, _, cx| view.add_to_lineup(cx))),
                    ),
                )
                .child(
                    div().debug_selector(|| "lineup-clear".into()).child(
                        Button::new("lineup-clear")
                            .label("Clear lineup")
                            .disabled(ids.is_empty())
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.set_lineup(ChatLineup::default(), cx)
                            })),
                    ),
                ),
        )
    }
}
