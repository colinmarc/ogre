use std::sync::Arc;

use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    popover::Popover,
};
use gpui_kit::{
    AnyElement, App, Context, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, div, px,
};

use super::review::{Review, ReviewEvent};
use crate::model::{Comment, Reaction, Seen};

impl Review {
    /// Leaves the viewer's reaction on a comment, or takes it back. It shows
    /// at once, and is undone if GitHub turns it down.
    pub fn react(&mut self, comment: String, reaction: Reaction, on: bool, cx: &mut Context<Self>) {
        let key = (comment, reaction);
        if self.busy_reactions.contains(&key) {
            return;
        }
        self.record_reaction(&key.0, reaction, on);
        self.see([Seen::Comment(key.0.clone())]);
        self.busy_reactions.insert(key.clone());
        cx.notify();
        let client = self.client.clone();
        let subject = key.0.clone();
        self.in_background(
            cx,
            move || client.set_reaction(&subject, reaction, on),
            move |this, result, cx| {
                this.busy_reactions.remove(&key);
                if let Err(error) = result {
                    this.record_reaction(&key.0, reaction, !on);
                    cx.emit(ReviewEvent::Notify(format!("Couldn't react: {error:#}")));
                }
            },
        )
        .detach();
    }

    /// Updates every copy of the comment: the threads in the diff, and the
    /// pull request the conversation is drawn from.
    fn record_reaction(&mut self, comment: &str, reaction: Reaction, on: bool) {
        let set = |c: &mut Comment| {
            if c.node_id == comment {
                c.set_reaction(reaction, on);
            }
        };
        Arc::make_mut(&mut self.threads)
            .iter_mut()
            .flat_map(|thread| thread.comments.iter_mut())
            .for_each(set);
        if let Some(loaded) = &mut self.loaded {
            let pull = &mut Arc::make_mut(loaded).pull;
            pull.comments
                .iter_mut()
                .chain(
                    pull.threads
                        .iter_mut()
                        .flat_map(|thread| thread.comments.iter_mut()),
                )
                .for_each(set);
        }
    }
}

/// Reactions are drawn as line icons in the theme's colors, not as emoji.
fn icon(reaction: Reaction) -> Icon {
    use gpui_kit::assets::IconName;
    Icon::new(match reaction {
        Reaction::ThumbsUp => IconName::ThumbsUp,
        Reaction::ThumbsDown => IconName::ThumbsDown,
        Reaction::Laugh => IconName::FaceGrinning,
        Reaction::Hooray => IconName::PartyPopper,
        Reaction::Confused => IconName::FaceSlightlyFrowning,
        Reaction::Heart => IconName::Heart,
        Reaction::Rocket => IconName::Rocket,
        Reaction::Eyes => IconName::Eye,
    })
}

/// A button with no outline or fill until the pointer is on it, in `color`.
fn quiet(color: Hsla, cx: &App) -> ButtonCustomVariant {
    let hover = cx.theme().accent;
    let hover = if cx.theme().mode.is_dark() {
        hover.opacity(0.5)
    } else {
        hover
    };
    ButtonCustomVariant::new(cx)
        .foreground(color)
        .hover(hover)
        .active(hover)
}

/// The reactions left on a comment, each a button that adds the viewer's own
/// or takes it back. Nothing when nobody has reacted.
pub fn reaction_pills(
    review: &WeakEntity<Review>,
    comment: &Comment,
    cx: &App,
) -> Option<AnyElement> {
    if comment.reactions.is_empty() {
        return None;
    }
    let id = &comment.node_id;
    Some(
        h_flex()
            .flex_wrap()
            // Lines the first icon up with the text above, past the button's
            // own padding.
            .ml(-px(4.))
            .children(comment.reactions.iter().map(|r| {
                let (reaction, mine) = (r.reaction, r.mine);
                let review = review.clone();
                let comment = id.clone();
                Button::new(SharedString::from(format!(
                    "reaction-{}-{id}",
                    reaction.api_name()
                )))
                .custom(quiet(
                    if mine {
                        cx.theme().primary
                    } else {
                        cx.theme().muted_foreground
                    },
                    cx,
                ))
                .xsmall()
                .icon(icon(reaction))
                .label(r.count.to_string())
                .tooltip(reaction.name())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = review.update(cx, |this, cx| {
                        this.react(comment.clone(), reaction, !mine, cx)
                    });
                })
            }))
            .into_any_element(),
    )
}

/// A button that opens the reactions to choose from.
pub fn reaction_picker(review: &WeakEntity<Review>, comment: &Comment, cx: &App) -> AnyElement {
    let id = comment.node_id.clone();
    let mine: Vec<Reaction> = Reaction::ALL
        .into_iter()
        .filter(|&reaction| comment.reacted(reaction))
        .collect();
    let review = review.clone();
    let popover = Popover::new(SharedString::from(format!("react-{id}")))
        .trigger(
            Button::new(SharedString::from(format!("add-reaction-{id}")))
                .custom(quiet(cx.theme().muted_foreground.opacity(0.7), cx))
                .xsmall()
                .icon(Icon::new(
                    gpui_kit::assets::IconName::FaceSlightlySmilingPlus,
                ))
                .tooltip("Add reaction"),
        )
        .content(move |_, _, cx| {
            let popover = cx.entity();
            h_flex().gap_0p5().children(Reaction::ALL.map(|reaction| {
                let on = !mine.contains(&reaction);
                let review = review.clone();
                let popover = popover.clone();
                let comment = id.clone();
                Button::new(SharedString::from(format!(
                    "pick-{}-{id}",
                    reaction.api_name()
                )))
                .ghost()
                .small()
                .selected(!on)
                .icon(icon(reaction))
                .tooltip(reaction.name())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    let _ =
                        review.update(cx, |this, cx| this.react(comment.clone(), reaction, on, cx));
                    popover.update(cx, |state, cx| state.dismiss(window, cx));
                })
            }))
        });
    // Opening the picker isn't a click on whatever the comment sits in.
    div()
        .id(SharedString::from(format!(
            "reaction-picker-{}",
            comment.node_id
        )))
        .flex_none()
        // Puts the icon, inside the button's padding, on the first line of
        // text and against the right edge.
        .mt(px(1.))
        .mr(-px(3.))
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(popover)
        .into_any_element()
}
