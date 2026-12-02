use gpui_kit::{
    assets::IconName,
    component::{
        Disableable, Selectable, Sizable, ThemeMode, WindowExt,
        button::{Button, ButtonVariants},
        dialog::DialogEntrance,
        input::Input,
        spinner::Spinner,
    },
    prelude::FluentBuilder as _,
};
use serde::{Deserialize, Serialize};

use crate::collection_import::Source;

use super::{
    collection_files::CollectionImport,
    shortcuts::{self, SHORTCUTS, Shortcut},
    view::{column, icon, row},
    *,
};

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Layout {
    #[default]
    Automatic,
    SideBySide,
    Tabbed,
}

impl Layout {
    pub fn compact(self, window: &Window) -> bool {
        match self {
            Self::Automatic => window.viewport_size().width < px(1080.),
            Self::SideBySide => false,
            Self::Tabbed => true,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Appearance {
    System,
    Light,
    #[default]
    Dark,
}

impl Appearance {
    fn mode(self, window: &Window) -> ThemeMode {
        match self {
            Self::System => window.appearance().into(),
            Self::Light => ThemeMode::Light,
            Self::Dark => ThemeMode::Dark,
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct Preferences {
    appearance: Appearance,
    pub(super) layout: Layout,
    editor_font_size: Option<u8>,
    pub(super) shortcuts: shortcuts::Overrides,
}

impl Preferences {
    pub(super) fn editor_size(&self) -> Option<Pixels> {
        self.editor_font_size
            .map(|size| px(size.clamp(12, 18) as f32))
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Section {
    #[default]
    Interface,
    Theme,
    Shortcuts,
    Import,
}

impl Section {
    fn details(self) -> (&'static str, IconName, &'static str) {
        match self {
            Self::Interface => (
                "Interface",
                IconName::LayoutDashboard,
                "Choose how the workspace and editors are displayed.",
            ),
            Self::Theme => (
                "Theme",
                IconName::Palette,
                "Choose the appearance of Prestman.",
            ),
            Self::Shortcuts => (
                "Shortcuts",
                IconName::Keyboard,
                "Add or remove key combinations for workspace actions.",
            ),
            Self::Import => (
                "Import",
                IconName::Download,
                "Import saved collections, environments or an API specification.",
            ),
        }
    }
}

#[derive(Default)]
pub(super) struct Settings {
    pub preferences: Preferences,
    pub(super) collection_import: CollectionImport,
    section: Section,
    error: Option<String>,
    recording: Option<Shortcut>,
    key_capture: Option<Subscription>,
}

impl Settings {
    pub fn load(storage: Result<&Storage, &String>) -> Self {
        match storage {
            Ok(storage) => match storage.load_preferences() {
                Ok(preferences) => Self {
                    preferences,
                    ..Self::default()
                },
                Err(error) => Self {
                    error: Some(format!("{error:#}")),
                    ..Self::default()
                },
            },
            Err(error) => Self {
                error: Some(error.clone()),
                ..Self::default()
            },
        }
    }

    pub fn apply_theme(&self, window: &Window, cx: &mut App) {
        palette::apply(
            self.preferences.appearance.mode(window),
            self.preferences.editor_size(),
            cx,
        );
    }
}

impl Workspace {
    pub(super) fn open_import_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        self.open_settings(window, cx);
        self.settings.section = Section::Import;
        self.open_api_import(window, cx);
    }

    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let workspace = cx.weak_entity();
        let dismissal = workspace.clone();
        let handle = window.window_handle();
        self.settings.key_capture = Some(cx.intercept_keystrokes(move |event, window, cx| {
            if handle == window.window_handle()
                && let Some(view) = workspace.upgrade()
                && view.read(cx).settings.recording.is_some()
            {
                view.update(cx, |view, cx| {
                    view.record_shortcut(&event.keystroke, window, cx)
                });
                cx.stop_propagation();
            }
        }));
        let workspace = cx.weak_entity();
        self.variable_hover = None;
        self.settings.section = Section::Interface;
        window.open_dialog(cx, move |dialog, window, cx| {
            let dismissal = dismissal.clone();
            let height = (window.viewport_size().height - px(84.)).clamp(px(200.), px(540.));
            dialog
                .width(px(760.))
                .centered()
                .entrance(DialogEntrance::None)
                .overlay_closable(false)
                .close_button(false)
                .p_0()
                .bg(paint(BACKGROUND))
                .on_close(move |_, window, cx| {
                    let _ = dismissal.update(cx, |view, cx| view.dismiss_settings(cx));
                    // The dialog host removes the modal after calling on_close.
                    let dismissal = dismissal.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = dismissal.update(cx, |view, cx| view.sync_visualizer(window, cx));
                    });
                })
                .children(workspace.upgrade().map(|view| {
                    view.read(cx);
                    view.update(cx, |view, cx| view.settings_panel(height, cx))
                }))
        });
        self.sync_visualizer(window, cx);
        cx.notify();
    }

    fn dismiss_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings.recording.take().is_some() {
            self.settings.error = None;
        }
        self.settings.key_capture = None;
        self.settings.collection_import = CollectionImport::default();
        self.openapi_import = None;
        cx.notify();
    }

    pub(super) fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_settings(cx);
        window.close_dialog(cx);
        self.sync_visualizer(window, cx);
    }

    pub(super) fn sync_system_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.preferences.appearance == Appearance::System
            && self.settings.preferences.appearance.mode(window).is_dark() != palette::is_dark()
        {
            self.apply_settings_theme(window, cx);
        }
    }

    fn apply_settings_theme(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.settings.apply_theme(window, cx);
        self.url.update(cx, |state, cx| {
            state.set_decorations(url_highlight::decorations(state.value().as_str()), cx);
        });
    }

    fn update_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut Preferences),
    ) {
        let mut preferences = self.settings.preferences.clone();
        edit(&mut preferences);
        let result = self
            .storage
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|storage| {
                storage
                    .save_preferences(&preferences)
                    .map_err(|error| format!("{error:#}"))
            });
        self.settings.error = result.err();
        if self.settings.error.is_none() {
            let theme_changed = preferences.appearance != self.settings.preferences.appearance
                || preferences.editor_font_size != self.settings.preferences.editor_font_size;
            let shortcuts_changed = preferences.shortcuts != self.settings.preferences.shortcuts;
            self.settings.preferences = preferences;
            if theme_changed {
                self.apply_settings_theme(window, cx);
            }
            if shortcuts_changed {
                shortcuts::bind(&self.settings.preferences.shortcuts, cx);
            }
        }
        cx.notify();
    }

    fn record_shortcut(&mut self, stroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shortcut) = self.settings.recording else {
            return;
        };
        if stroke.key == "escape" && !stroke.modifiers.modified() {
            self.settings.recording = None;
            self.settings.error = None;
            cx.notify();
            return;
        }
        if matches!(
            stroke.key.as_str(),
            "control" | "ctrl" | "shift" | "alt" | "cmd" | "super" | "fn"
        ) {
            return;
        }
        match shortcuts::record(shortcut, stroke, cx) {
            Ok(key) => {
                self.settings.recording = None;
                self.update_settings(window, cx, |prefs| {
                    shortcut.edit(&mut prefs.shortcuts, |keys| keys.push(key));
                });
            }
            Err(error) => {
                self.settings.error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn settings_panel(&self, height: Pixels, cx: &Context<Self>) -> Stateful<Div> {
        let section = self.settings.section;
        let (title, _, description) = section.details();
        column()
            .id("settings-panel")
            .h(height)
            .w_full()
            .min_h_0()
            .font_family("Inter")
            .text_size(px(13.))
            .text_color(paint(TEXT))
            .rounded_lg()
            .overflow_hidden()
            .child(
                row()
                    .h(px(46.))
                    .px_4()
                    .flex_shrink_0()
                    .bg(paint(SURFACE))
                    .border_b_1()
                    .border_color(paint(BORDER))
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Settings"),
                    )
                    .child(
                        Button::new("close-settings")
                            .ghost()
                            .small()
                            .compact()
                            .icon(IconName::Close)
                            .accessibility_label("Close settings")
                            .tooltip("Close settings")
                            .on_click(
                                cx.listener(|view, _, window, cx| view.close_settings(window, cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        column()
                            .w(px(172.))
                            .flex_shrink_0()
                            .p_3()
                            .gap_1()
                            .bg(paint(SIDEBAR))
                            .border_r_1()
                            .border_color(paint(BORDER))
                            .children(
                                [
                                    Section::Interface,
                                    Section::Theme,
                                    Section::Shortcuts,
                                    Section::Import,
                                ]
                                .into_iter()
                                .map(|item| {
                                    let (label, symbol, _) = item.details();
                                    let active = section == item;
                                    Button::new(("settings-section", item as usize))
                                        .ghost()
                                        .small()
                                        .w_full()
                                        .h(px(34.))
                                        .selected(active)
                                        .when(active, |button| button.bg(paint(SELECTED)))
                                        .accessibility_label(label)
                                        .child(
                                            row()
                                                .w_full()
                                                .gap_2()
                                                .text_color(paint(if active {
                                                    ACCENT
                                                } else {
                                                    MUTED
                                                }))
                                                .child(icon(
                                                    symbol,
                                                    15.,
                                                    if active { ACCENT } else { MUTED },
                                                ))
                                                .child(label),
                                        )
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.settings.section = item;
                                            if view.settings.recording.take().is_some() {
                                                view.settings.error = None;
                                            }
                                            if item == Section::Import {
                                                view.open_api_import(window, cx);
                                            }
                                            cx.notify();
                                        }))
                                }),
                            ),
                    )
                    .child(
                        column()
                            .id(("settings-content", section as usize))
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .overflow_y_scroll()
                            .px_6()
                            .py_5()
                            .gap_4()
                            .child(
                                column()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(px(23.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(title),
                                    )
                                    .child(div().text_color(paint(MUTED)).child(description)),
                            )
                            .when_some(
                                self.settings
                                    .error
                                    .as_ref()
                                    .filter(|_| self.settings.recording.is_none()),
                                |panel, error| {
                                    panel.child(
                                        div()
                                            .rounded_md()
                                            .px_3()
                                            .py_2()
                                            .bg(paint(ERROR_BG))
                                            .text_color(paint(RED))
                                            .child(error.clone()),
                                    )
                                },
                            )
                            .child(match section {
                                Section::Interface => self.interface_settings(cx),
                                Section::Theme => self.theme_settings(cx),
                                Section::Shortcuts => self.shortcut_settings(cx),
                                Section::Import => self.import_settings(cx),
                            }),
                    ),
            )
    }

    fn interface_settings(&self, cx: &Context<Self>) -> Div {
        let preferences = &self.settings.preferences;
        column()
            .gap_3()
            .child(setting_row(
                "Request and response layout",
                "Automatic switches to tabs in narrow windows.",
                [
                    (Layout::Automatic, "Automatic"),
                    (Layout::SideBySide, "Side by side"),
                    (Layout::Tabbed, "Tabbed"),
                ]
                .into_iter()
                .fold(row().gap_1(), |choices, (layout, name)| {
                    choices.child(
                        choice(
                            ("settings-layout", layout as usize),
                            name,
                            preferences.layout == layout,
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.update_settings(window, cx, |prefs| prefs.layout = layout);
                            },
                        )),
                    )
                }),
            ))
            .child(setting_row(
                "Editor font size",
                "Applies to request, script and response editors.",
                [
                    (None, "Default"),
                    (Some(12), "12"),
                    (Some(14), "14"),
                    (Some(16), "16"),
                    (Some(18), "18"),
                ]
                .into_iter()
                .enumerate()
                .fold(row().gap_1(), |choices, (index, (size, name))| {
                    choices.child(
                        choice(
                            ("settings-editor-size", index),
                            name,
                            preferences.editor_font_size == size,
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.update_settings(window, cx, |prefs| {
                                    prefs.editor_font_size = size
                                });
                            },
                        )),
                    )
                }),
            ))
            .when_some(
                self.team_uses_local_workspace_variables(),
                |panel, enabled| {
                    panel.child(setting_row(
                        "Local workspace variables",
                        "Use local variables in this team workspace.",
                        choice(
                            "settings-local-variables",
                            if enabled { "On" } else { "Off" },
                            enabled,
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.toggle_team_local_workspace_variables(window, cx);
                            view.settings.error.clone_from(&view.save_error);
                        })),
                    ))
                },
            )
            .child(setting_row(
                "App updates",
                format!("Installed version {}", crate::updater::VERSION),
                Button::new("settings-check-updates")
                    .outline()
                    .small()
                    .label("Check for updates")
                    .disabled(!self.updates.can_check())
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.close_settings(window, cx);
                        view.check_for_updates(true, window, cx);
                    })),
            ))
    }

    fn theme_settings(&self, cx: &Context<Self>) -> Div {
        column().gap_3().child(setting_row(
            "Appearance",
            "System follows your operating system.",
            [
                (Appearance::System, "System", IconName::Monitor),
                (Appearance::Light, "Light", IconName::Sun),
                (Appearance::Dark, "Dark", IconName::Moon),
            ]
            .into_iter()
            .fold(row().gap_1(), |choices, (appearance, name, symbol)| {
                choices.child(
                    choice(
                        ("settings-appearance", appearance as usize),
                        name,
                        self.settings.preferences.appearance == appearance,
                    )
                    .icon(symbol)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.update_settings(window, cx, |prefs| prefs.appearance = appearance);
                    })),
                )
            }),
        ))
    }

    fn shortcut_settings(&self, cx: &Context<Self>) -> Div {
        let overrides = &self.settings.preferences.shortcuts;
        column()
            .gap_2()
            .child(
                row().justify_end().child(
                    Button::new("settings-reset-shortcuts")
                        .ghost()
                        .small()
                        .label("Reset all")
                        .disabled(overrides.is_empty())
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.settings.recording = None;
                            view.update_settings(window, cx, |prefs| prefs.shortcuts.clear());
                        })),
                ),
            )
            .child(
                column()
                    .border_1()
                    .border_color(paint(BORDER))
                    .rounded_md()
                    .bg(paint(SURFACE))
                    .children(
                        SHORTCUTS
                            .iter()
                            .copied()
                            .enumerate()
                            .map(|(index, shortcut)| {
                                self.shortcut_row(shortcut, cx).when(index != 0, |row| {
                                    row.border_t_1().border_color(paint(BORDER))
                                })
                            }),
                    ),
            )
    }

    fn shortcut_row(&self, shortcut: Shortcut, cx: &Context<Self>) -> Stateful<Div> {
        let overrides = &self.settings.preferences.shortcuts;
        let recording = self
            .settings
            .recording
            .is_some_and(|active| active.id == shortcut.id);
        let keys = shortcut.keys(overrides);
        column()
            .id(shortcut.id)
            .px_3()
            .py_2()
            .gap_2()
            .child(
                row()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .font_weight(FontWeight::MEDIUM)
                            .child(shortcut.label),
                    )
                    .when(overrides.contains_key(shortcut.id), |row| {
                        row.child(
                            Button::new("reset-shortcut")
                                .small()
                                .ghost()
                                .label("Reset")
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.settings.recording = None;
                                    view.update_settings(window, cx, |prefs| {
                                        prefs.shortcuts.remove(shortcut.id);
                                    });
                                })),
                        )
                    })
                    .child(
                        Button::new("add-shortcut")
                            .small()
                            .outline()
                            .label(if recording { "Cancel" } else { "Add shortcut" })
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.settings.recording = (!recording).then_some(shortcut);
                                view.settings.error = None;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                row()
                    .flex_wrap()
                    .gap_1()
                    .when(keys.is_empty(), |row| {
                        row.child(div().text_xs().text_color(paint(MUTED)).child("Unassigned"))
                    })
                    .children(keys.into_iter().enumerate().map(|(index, key)| {
                        let label = shortcuts::display(key, cx);
                        Button::new(("remove-shortcut", index))
                            .small()
                            .outline()
                            .compact()
                            .label(format!("{label} ×"))
                            .accessibility_label(format!("Remove {label} from {}", shortcut.label))
                            .tooltip("Remove shortcut")
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.settings.recording = None;
                                view.update_settings(window, cx, |prefs| {
                                    shortcut.edit(&mut prefs.shortcuts, |keys| {
                                        keys.remove(index);
                                    });
                                });
                            }))
                    })),
            )
            .when(recording, |row| {
                row.child(
                    div()
                        .text_color(paint(if self.settings.error.is_some() {
                            RED
                        } else {
                            MUTED
                        }))
                        .child(self.settings.error.clone().unwrap_or_else(|| {
                            "Press the new key combination, or Esc to cancel.".into()
                        })),
                )
            })
    }

    fn import_settings(&self, cx: &Context<Self>) -> Div {
        column()
            .gap_4()
            .child(self.collection_import_settings(cx))
            .child(
                div()
                    .pt_3()
                    .border_t_1()
                    .border_color(paint(BORDER))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Swagger / OpenAPI"),
            )
            .child(self.openapi_import_settings(cx))
    }

    fn collection_import_settings(&self, cx: &Context<Self>) -> Div {
        if let Some(message) = self.collection_import_unavailable() {
            return setting_row("Collections and environments", message, div());
        }
        let import = &self.settings.collection_import;
        let busy = import.pending.is_some()
            || self
                .openapi_import
                .as_ref()
                .is_some_and(|import| import.busy);
        let buttons = [
            (Source::Postman, false, "Postman JSON…"),
            (Source::Bruno, true, "Bruno folder…"),
            (Source::Bruno, false, "Bruno file…"),
            (Source::Insomnia, false, "Insomnia JSON or YAML…"),
        ];
        let controls =
            row()
                .gap_2()
                .flex_wrap()
                .children(buttons.into_iter().enumerate().map(
                    |(index, (source, folder, label))| {
                        Button::new(("choose-collection-import", index))
                            .outline()
                            .small()
                            .label(label)
                            .disabled(busy)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.choose_collection_import(source, folder, window, cx);
                            }))
                    },
                ));
        column()
            .gap_3()
            .child(setting_row(
                "Collections and environments",
                "Select exports or a Bruno collection folder. Review what will be added to Local workspace.",
                controls,
            ))
            .when(import.pending.is_some(), |panel| {
                panel.child(row().gap_2().child(Spinner::new()).child("Reading export…"))
            })
            .children(import.error.as_ref().map(|error| {
                div().text_color(paint(RED)).child(error.clone())
            }))
            .children(import.preview.as_ref().map(|preview| {
                let folders: usize = preview.collections.iter().map(|item| item.folders.len()).sum();
                let requests: usize = preview.collections.iter().map(|item| item.requests.len()).sum();
                let summary = format!(
                    "Collections {} · Folders {folders} · Requests {requests} · Environments {}",
                    preview.collections.len(), preview.environments.len(),
                );
                let names = preview
                    .collections
                    .iter()
                    .map(|item| item.name.as_str())
                    .chain(preview.environments.iter().map(|item| item.name.as_str()));
                column()
                    .gap_2()
                    .rounded_md()
                    .border_1()
                    .border_color(paint(BORDER))
                    .bg(paint(SURFACE))
                    .p_3()
                    .child(div().font_weight(FontWeight::MEDIUM).child(summary))
                    .children(names.map(|name| div().child(name.to_owned())))
                    .when(!preview.environments.is_empty(), |panel| {
                        panel.child(div().text_color(paint(MUTED)).child(
                            "Choose an imported environment from the environment menu after import.",
                        ))
                    })
                    .children(preview.warnings.iter().map(|warning| {
                        div().text_color(paint(AMBER)).child(warning.clone())
                    }))
                    .when(preview.is_empty(), |panel| {
                        panel.child(div().child("This selection has no importable collections or environments."))
                    })
                    .child(
                        row().gap_2()
                            .child(Button::new("commit-collection-import").primary().small()
                                .label("Import")
                                .disabled(busy || preview.is_empty())
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.commit_collection_import(window, cx);
                                })))
                            .child(Button::new("cancel-collection-import").ghost().small()
                                .label("Cancel")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.settings.collection_import = CollectionImport::default();
                                    cx.notify();
                                }))),
                    )
            }))
    }

    fn openapi_import_settings(&self, cx: &Context<Self>) -> Div {
        if let Some(message) = self.api_import_unavailable() {
            return div().text_color(paint(MUTED)).child(message);
        }
        let Some(import) = &self.openapi_import else {
            return div();
        };
        let busy = import.busy || self.settings.collection_import.pending.is_some();
        column().gap_3()
            .child(setting_row("From a file", "Select a JSON or YAML specification.", 
                Button::new("import-openapi-file").outline().small().label("Choose file")
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, window, cx| view.import_api_file(window, cx)))))
            .child(column().rounded_md().border_1().border_color(paint(BORDER)).bg(paint(SURFACE)).p_3().gap_3()
                .child(div().font_weight(FontWeight::MEDIUM).child("From a URL"))
                .child(row().gap_2()
                    .child(div().flex_1().min_w_0().child(Input::new(&import.url)
                        .aria_label("Specification URL").disabled(busy)))
                    .child(Button::new("import-openapi-url").primary().label("Import URL")
                        .disabled(busy || import.url.read(cx).value().trim().is_empty())
                        .on_click(cx.listener(|view, _, window, cx| view.import_api_url(window, cx))))))
            .child(div().text_color(paint(MUTED)).child(if self.in_team() {
                "Imported collections use variables from Local workspace when enabled under Interface."
            } else {
                "The collection will be added to Local workspace."
            }))
            .when(import.busy, |panel| panel.child(row().gap_2().child(Spinner::new()).child("Importing…")))
            .children(import.error.as_ref().map(|error| div().text_color(paint(RED)).child(error.clone())))
    }
}

fn choice(id: impl Into<ElementId>, name: &'static str, selected: bool) -> Button {
    Button::new(id)
        .small()
        .outline()
        .label(name)
        .selected(selected)
}

fn setting_row(
    title: &'static str,
    description: impl Into<SharedString>,
    control: impl IntoElement,
) -> Div {
    column()
        .rounded_md()
        .border_1()
        .border_color(paint(BORDER))
        .bg(paint(SURFACE))
        .p_3()
        .gap_3()
        .child(
            column()
                .gap_1()
                .child(div().font_weight(FontWeight::MEDIUM).child(title))
                .child(div().text_color(paint(MUTED)).child(description.into())),
        )
        .child(control)
}

#[cfg(test)]
mod tests {
    use super::{Appearance, Layout, Preferences, Storage};
    use gpui_kit::px;

    #[test]
    fn preferences_survive_reopening_the_workspace() {
        let directory = tempfile::tempdir().unwrap();
        let (storage, _) = Storage::open_in(directory.path().to_owned()).unwrap();
        let defaults = storage.load_preferences().unwrap();
        assert!(defaults.layout == Layout::Automatic);
        assert!(defaults.appearance == Appearance::Dark);
        assert!(defaults.editor_size().is_none());

        let preferences = Preferences {
            layout: Layout::Tabbed,
            appearance: Appearance::Light,
            editor_font_size: Some(16),
            shortcuts: [
                ("send_request".to_owned(), vec!["ctrl-alt-enter".to_owned()]),
                ("next_tab".to_owned(), vec![]),
            ]
            .into(),
        };
        storage.save_preferences(&preferences).unwrap();
        drop(storage);

        let (storage, _) = Storage::open_in(directory.path().to_owned()).unwrap();
        let restored = storage.load_preferences().unwrap();
        assert!(restored.layout == Layout::Tabbed);
        assert!(restored.appearance == Appearance::Light);
        assert_eq!(restored.editor_size(), Some(px(16.)));
        assert_eq!(restored.shortcuts, preferences.shortcuts);
    }
}
