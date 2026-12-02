use std::cell::Cell;

use gpui_kit::{
    App, Pixels, Rgba,
    component::{Theme, ThemeMode},
    px, rgb,
};

thread_local! {
    static DARK: Cell<bool> = const { Cell::new(true) };
}

#[derive(Clone, Copy)]
pub(in crate::workspace) struct Color(u32, u32);

pub(in crate::workspace) fn paint(color: Color) -> Rgba {
    rgb(if is_dark() { color.0 } else { color.1 })
}

pub(super) fn is_dark() -> bool {
    DARK.get()
}

pub(in crate::workspace) const BACKGROUND: Color = Color(0x10151d, 0xf3f6fa);
pub(in crate::workspace) const SIDEBAR: Color = Color(0x131c27, 0xe9eff5);
pub(in crate::workspace) const SURFACE: Color = Color(0x192430, 0xffffff);
pub(in crate::workspace) const RAISED: Color = Color(0x232f3d, 0xe2eaf2);
pub(in crate::workspace) const EDITOR: Color = Color(0x0d141d, 0xffffff);
pub(in crate::workspace) const BORDER: Color = Color(0x344658, 0xc3cfdd);
pub(in crate::workspace) const TEXT: Color = Color(0xeef4fd, 0x182737);
pub(in crate::workspace) const MUTED: Color = Color(0xabbacb, 0x475c71);
pub(in crate::workspace) const FAINT: Color = Color(0x8499af, 0x526980);
pub(in crate::workspace) const ACCENT: Color = Color(0x72edc6, 0x0d6a54);
pub(in crate::workspace) const ON_ACCENT: Color = Color(0x102921, 0xffffff);
pub(in crate::workspace) const SELECTED: Color = Color(0x1b3834, 0xd7efe6);
pub(in crate::workspace) const VIOLET: Color = Color(0xc4adff, 0x624295);
pub(in crate::workspace) const VIOLET_BG: Color = Color(0x302743, 0xece3f8);
pub(in crate::workspace) const AMBER: Color = Color(0xffd391, 0x7d4a0b);
pub(in crate::workspace) const AMBER_BG: Color = Color(0x3d3024, 0xffecd4);
pub(in crate::workspace) const RED: Color = Color(0xffacaa, 0x992d34);
pub(in crate::workspace) const ERROR_BG: Color = Color(0x422b32, 0xfce4e5);
pub(in crate::workspace) const BLUE: Color = Color(0x8cb9f6, 0x28598f);
pub(in crate::workspace) const GREEN: Color = ACCENT;

pub(super) fn apply(mode: ThemeMode, editor_size: Option<Pixels>, cx: &mut App) {
    DARK.set(mode.is_dark());
    Theme::change(mode, None, cx);
    Theme::update(cx, |theme| {
        theme.font_family = "Inter".into();
        theme.mono_font_size = editor_size.unwrap_or(px(13.));
        theme.background = paint(BACKGROUND).into();
        theme.foreground = paint(TEXT).into();
        theme.border = paint(BORDER).into();
        theme.input = paint(BORDER).into();
        theme.muted_foreground = paint(MUTED).into();
        theme.title_bar = paint(SIDEBAR).into();
        theme.title_bar_border = paint(BORDER).into();
        theme.popover = paint(SURFACE).into();
        theme.popover_foreground = paint(TEXT).into();
        theme.secondary = paint(RAISED).into();
        theme.secondary_hover = paint(BORDER).into();
        theme.primary = paint(ACCENT).into();
        theme.primary_foreground = paint(ON_ACCENT).into();
        theme.button_primary = paint(ACCENT).into();
        theme.button_primary_hover = paint(Color(0x9bf6d9, 0x0a5b48)).into();
        theme.button_primary_active = paint(Color(0x62d7b0, 0x084d3d)).into();
        theme.button_primary_foreground = paint(ON_ACCENT).into();
        theme.ring = paint(ACCENT).into();
        theme.caret = paint(ACCENT).into();
        theme.list_active = paint(SELECTED).into();
        theme.list_active_border = paint(ACCENT).into();
        theme.selection = paint(Color(0x284b52, 0xc0e7dc)).into();
        let editor = &mut std::sync::Arc::make_mut(&mut theme.highlight_theme).style;
        editor.editor_background = Some(paint(EDITOR).into());
        editor.editor_gutter_background = Some(paint(EDITOR).into());
    });
}
