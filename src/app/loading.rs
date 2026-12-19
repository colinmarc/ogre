use std::time::Duration;

use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, App, IntoElement, ParentElement as _, Pixels,
    SharedString, Styled as _, div,
};

pub fn dots(id: &str, size: Pixels, cx: &App) -> AnyElement {
    let color = cx.theme().muted_foreground;
    let id = SharedString::from(id.to_string());
    h_flex()
        .gap(size * 0.6)
        .children((0..3).map(|ix| {
            let phase = ix as f32 / 3.0;
            div().size(size).rounded_full().bg(color).with_animation(
                SharedString::from(format!("{id}-{ix}")),
                Animation::new(Duration::from_millis(1100)).repeat(),
                move |dot, delta| {
                    let t = (delta + 1.0 - phase) % 1.0;
                    let wave = (t * std::f32::consts::TAU).sin() * 0.5 + 0.5;
                    dot.opacity(0.2 + 0.8 * wave)
                },
            )
        }))
        .into_any_element()
}

pub fn small(id: &str, cx: &App) -> AnyElement {
    dots(id, gpui_kit::px(4.), cx)
}

pub fn large(id: &str, cx: &App) -> AnyElement {
    dots(id, gpui_kit::px(7.), cx)
}

/// A centred spinner with a line of text under it, filling its container.
pub fn placeholder(id: &str, label: String, cx: &App) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_4()
        .child(large(id, cx))
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .into_any_element()
}
