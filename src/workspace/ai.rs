use std::sync::Arc;

use anyhow::{Result, ensure};
use gpui_kit::{
    component::{
        Disableable, WindowExt,
        button::{Button, ButtonVariants},
        input::{Input, Textarea},
        spinner::Spinner,
    },
    prelude::FluentBuilder as _,
};

use super::*;
use crate::ai::{self, Action, Completion, Run, Suggestion};

#[derive(Clone)]
pub(super) struct ProviderFields {
    endpoint: Entity<InputState>,
    model: Entity<InputState>,
    key: Entity<InputState>,
}

impl ProviderFields {
    fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let endpoint = cx.new(|cx| InputState::new(window, cx).default_value(ai::DEFAULT_ENDPOINT));
        let model =
            cx.new(|cx| InputState::new(window, cx).placeholder("Model name from your provider"));
        let key =
            cx.new(|cx| InputState::new(window, cx).placeholder("Optional for a local model"));
        key.update(cx, |state, cx| state.set_masked(true, window, cx));
        Self {
            endpoint,
            model,
            key,
        }
    }
}

enum Stage {
    Setup,
    Preview {
        completion: Completion,
        payload: Entity<TextareaState>,
        status: Option<u16>,
    },
    Running,
    Review(Box<Review>),
}

struct Review {
    suggestion: Suggestion,
    script: String,
    tests: Vec<scripting::TestResult>,
    body: Option<(String, String)>,
    diff: Option<Entity<TextareaState>>,
    applied: bool,
}

struct AiDialog {
    workspace: WeakEntity<Workspace>,
    request_id: usize,
    action: Action,
    run: Arc<Run>,
    response: Option<Response>,
    context: serde_json::Value,
    fields: ProviderFields,
    notes: Entity<TextareaState>,
    excerpt: Entity<TextareaState>,
    status: Entity<InputState>,
    stage: Stage,
    error: Option<String>,
}

impl Workspace {
    pub(super) fn explain_available(&self) -> bool {
        let entry = self.active();
        entry.ai_run.is_some()
            && match &entry.response {
                RequestResponse::Failed(_) => true,
                RequestResponse::Finished { response, .. } => {
                    response.status >= 400
                        || !entry.script_report.errors.is_empty()
                        || entry.script_report.tests.iter().any(|test| !test.passed)
                }
                _ => false,
            }
    }

    pub(super) fn open_ai(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) || self.request_tabs.is_empty() {
            return;
        }
        let entry = self.active();
        let Some(run) = entry.ai_run.clone() else {
            return;
        };
        let (response, excerpt) = match &entry.response {
            RequestResponse::Finished {
                response,
                body_editor,
                ..
            } => {
                let selected = if self.response_pane == Pane::Body {
                    body_editor
                        .as_ref()
                        .map(|editor| editor.read(cx).selected_text().to_string())
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                (Some(response.clone()), selected)
            }
            RequestResponse::Failed(_) if action == Action::Explain => (None, String::new()),
            _ => return,
        };
        let request_id = entry.id;
        let context = run.context(response.as_ref(), &entry.script_report, response.is_none());
        let fields = self
            .ai_provider
            .get_or_insert_with(|| ProviderFields::new(window, cx))
            .clone();
        let notes = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 3)
                .soft_wrap(true)
                .placeholder("Expected behavior or relevant contract details")
        });
        let excerpt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 3)
                .soft_wrap(true)
                .placeholder("Paste a response or error excerpt to include")
                .default_value(excerpt)
        });
        let status = cx.new(|cx| InputState::new(window, cx).placeholder("Optional, e.g. 201"));
        let workspace = cx.entity().downgrade();
        let state = cx.new(|_| AiDialog {
            workspace: workspace.clone(),
            request_id,
            action,
            run,
            response,
            context,
            fields,
            notes,
            excerpt,
            status,
            stage: Stage::Setup,
            error: None,
        });
        self.variable_hover = None;
        let width = (window.viewport_size().width - px(36.)).min(px(700.));
        window.open_dialog(cx, move |dialog, _, _| {
            let workspace = workspace.clone();
            dialog
                .title(action.label())
                .width(width)
                .child(state.clone())
                .on_close(move |_, window, cx| {
                    let workspace = workspace.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = workspace.update(cx, |view, cx| view.sync_visualizer(window, cx));
                    });
                })
        });
        self.sync_visualizer(window, cx);
    }

    fn apply_ai(
        &mut self,
        id: usize,
        run: &Arc<Run>,
        review: &Review,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        ensure!(
            !self.request_tabs.is_empty()
                && self.active().id == id
                && self
                    .active()
                    .ai_run
                    .as_ref()
                    .is_some_and(|latest| Arc::ptr_eq(latest, run))
                && self.active().draft == run.draft,
            "The request or response changed. Send the current request and review a new suggestion."
        );
        let mut draft = self.active().draft.clone();
        if let Some((updated, _)) = &review.body {
            draft.body.clone_from(updated);
            self.request_pane = RequestPane::Body;
        } else {
            draft.post_response_script = append_script(&draft.post_response_script, &review.script);
            self.request_pane = RequestPane::Scripts;
            self.script_phase = ScriptPhase::Post;
        }
        if self.compact_layout(window) {
            self.compact_pane = CompactPane::Request;
        }
        self.requests[self.selected].replace_draft(draft);
        self.load_editor(window, cx);
        cx.notify();
        Ok(())
    }
}

fn append_script(existing: &str, new: &str) -> String {
    if existing.is_empty() {
        return new.to_owned();
    }
    let spacing = if existing.ends_with("\n\n") {
        ""
    } else if existing.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    format!("{existing}{spacing}{new}")
}

impl AiDialog {
    fn preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        let preview = (|| -> Result<_> {
            let status = self.status.read(cx).value();
            let status = if self.action == Action::Tests && !status.trim().is_empty() {
                let parsed = status
                    .trim()
                    .parse::<u16>()
                    .ok()
                    .filter(|code| (100..=599).contains(code));
                ensure!(parsed.is_some(), "Enter an HTTP status from 100 to 599");
                parsed
            } else {
                None
            };
            let mut context = self.context.clone();
            if let Some(status) = status {
                context["expected_status_from_user"] = serde_json::json!(status);
            }
            let completion = Completion::new(
                &self.fields.endpoint.read(cx).value(),
                &self.fields.key.read(cx).value(),
                &self.fields.model.read(cx).value(),
                self.action,
                &context,
                &self.notes.read(cx).value(),
                &self.excerpt.read(cx).value(),
            )?;
            let payload = readonly_text(&completion.payload, window, cx);
            Ok(Stage::Preview {
                completion,
                payload,
                status,
            })
        })();
        match preview {
            Ok(stage) => self.stage = stage,
            Err(error) => self.error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(&self.stage, Stage::Preview { .. }) {
            return;
        }
        let Stage::Preview {
            completion, status, ..
        } = std::mem::replace(&mut self.stage, Stage::Running)
        else {
            return;
        };
        let action = self.action;
        let response = self.response.clone();
        let run = self.run.clone();
        cx.spawn_in(window, async move |dialog, cx| {
            let result = cx
                .background_spawn(async move {
                    let suggestion = completion.send()?;
                    let mut script = String::new();
                    let mut tests = Vec::new();
                    let mut body = None;
                    match action {
                        Action::Explain => {
                            body = suggestion
                                .add_body_field
                                .as_ref()
                                .and_then(|field| field.insert(&run.draft.body));
                        }
                        Action::Tests => {
                            script = ai::test_script(status, &suggestion.checks);
                            if let Some(response) = response.as_ref().filter(|_| !script.is_empty())
                            {
                                tests = scripting::preview_tests(&script, response)?;
                            }
                        }
                    }
                    Ok::<_, anyhow::Error>((suggestion, script, tests, body))
                })
                .await;
            _ = dialog.update_in(cx, |dialog, window, cx| {
                match result {
                    Ok((suggestion, script, tests, body)) => {
                        let diff = if let Some((_, addition)) = &body {
                            Some(format!("+ {addition}"))
                        } else if !script.is_empty() {
                            let source =
                                append_script(&dialog.run.draft.post_response_script, &script);
                            let added = &source[dialog.run.draft.post_response_script.len()..];
                            Some(
                                added
                                    .lines()
                                    .map(|line| format!("+ {line}"))
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                            )
                        } else {
                            None
                        };
                        dialog.stage = Stage::Review(Box::new(Review {
                            suggestion,
                            script,
                            tests,
                            body,
                            diff: diff.map(|text| readonly_text(&text, window, cx)),
                            applied: false,
                        }));
                    }
                    Err(error) => {
                        dialog.stage = Stage::Setup;
                        dialog.error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Stage::Review(review) = &mut self.stage else {
            return;
        };
        if review.applied || review.diff.is_none() {
            return;
        }
        match self.workspace.update(cx, |workspace, cx| {
            workspace.apply_ai(self.request_id, &self.run, review, window, cx)
        }) {
            Ok(Ok(())) => {
                review.applied = true;
                self.error = None;
            }
            Ok(Err(error)) => self.error = Some(error.to_string()),
            Err(_) => self.error = Some("The request workspace has closed.".into()),
        }
        cx.notify();
    }
}

fn readonly_text(
    value: &str,
    window: &mut Window,
    cx: &mut Context<AiDialog>,
) -> Entity<TextareaState> {
    cx.new(|cx| {
        TextareaState::new(window, cx)
            .auto_grow(3, 10)
            .soft_wrap(true)
            .default_value(value.to_owned())
    })
}

fn field(label: &'static str, input: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_xs().text_color(paint(MUTED)).child(label))
        .child(input)
}

impl Render for AiDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.stage {
            Stage::Setup => {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(field(
                        "Model endpoint",
                        Input::new(&self.fields.endpoint).aria_label("Model endpoint"),
                    ))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                field("Model", Input::new(&self.fields.model).aria_label("Model"))
                                    .flex_1()
                                    .min_w_0(),
                            )
                            .child(
                                field(
                                    "Provider API key",
                                    Input::new(&self.fields.key).aria_label("Provider API key"),
                                )
                                .flex_1()
                                .min_w_0(),
                            ),
                    )
                    .when(self.action == Action::Tests, |dialog| {
                        dialog.child(field(
                            "Expected HTTP status",
                            Input::new(&self.status).aria_label("Expected HTTP status"),
                        ))
                    })
                    .child(field(
                        "Notes for the model",
                        Textarea::new(&self.notes).aria_label("Notes for the model"),
                    ))
                    .child(field(
                        "Response excerpt (optional)",
                        Textarea::new(&self.excerpt).aria_label("Response excerpt"),
                    ))
                    .child(div().text_xs().text_color(paint(MUTED)).child(
                        "Review any sensitive data in your notes and excerpt before sending.",
                    ))
                    .child(
                        Button::new("ai-preview")
                            .primary()
                            .label("Preview data")
                            .on_click(cx.listener(|this, _, window, cx| this.preview(window, cx))),
                    )
            }
            Stage::Preview {
                completion,
                payload,
                ..
            } => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(field(
                    "Destination",
                    div().child(completion.endpoint.to_string()),
                ))
                .child(field(
                    "Request sent to the model provider (excluding the API key)",
                    Textarea::new(payload)
                        .readonly(true)
                        .aria_label("Model request preview"),
                ))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(Button::new("ai-back").outline().label("Back").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.stage = Stage::Setup;
                                cx.notify();
                            }),
                        ))
                        .child(
                            Button::new("ai-send")
                                .primary()
                                .label("Send to model")
                                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
                        ),
                ),
            Stage::Running => div()
                .flex()
                .items_center()
                .gap_2()
                .child(Spinner::new())
                .child("Waiting for the model…"),
            Stage::Review(review) => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(div().child(review.suggestion.summary.clone()))
                .when(!review.suggestion.evidence.is_empty(), |view| {
                    view.child(field(
                        "Evidence cited by the model",
                        div().flex().flex_col().gap_1().children(
                            review
                                .suggestion
                                .evidence
                                .iter()
                                .take(8)
                                .map(|item| div().child(item.clone())),
                        ),
                    ))
                })
                .when(!review.suggestion.hypotheses.is_empty(), |view| {
                    view.child(field(
                        "Hypotheses",
                        div().flex().flex_col().gap_1().children(
                            review
                                .suggestion
                                .hypotheses
                                .iter()
                                .take(8)
                                .map(|item| div().child(item.clone())),
                        ),
                    ))
                })
                .when(!review.tests.is_empty(), |view| {
                    view.child(field(
                        "Local test results on this response",
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .children(review.tests.iter().map(|test| {
                                div()
                                    .p_2()
                                    .rounded_md()
                                    .bg(paint(SURFACE))
                                    .child(
                                        div()
                                            .text_color(paint(if test.passed {
                                                GREEN
                                            } else {
                                                RED
                                            }))
                                            .child(format!(
                                                "{} · {}",
                                                if test.passed { "PASS" } else { "FAIL" },
                                                test.name
                                            )),
                                    )
                                    .children(
                                        test.error
                                            .as_ref()
                                            .map(|error| div().text_sm().child(error.clone())),
                                    )
                            })),
                    ))
                })
                .when(
                    self.action == Action::Tests && review.script.is_empty(),
                    |view| {
                        view.child(
                            div()
                                .text_color(paint(MUTED))
                                .child("The model returned no checks to apply."),
                        )
                    },
                )
                .when_some(review.diff.as_ref(), |view, diff| {
                    view.child(field(
                        if review.body.is_some() {
                            "JSON body additions"
                        } else {
                            "Post-response script additions"
                        },
                        Textarea::new(diff)
                            .readonly(true)
                            .aria_label("Proposed additions"),
                    ))
                    .child(
                        Button::new("ai-apply")
                            .primary()
                            .disabled(review.applied)
                            .label(if review.applied {
                                "Applied to draft"
                            } else {
                                "Apply to draft"
                            })
                            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    )
                }),
        };
        div()
            .id("ai-dialog-content")
            .overflow_y_scroll()
            .max_h((window.viewport_size().height - px(150.)).max(px(100.)))
            .text_sm()
            .flex()
            .flex_col()
            .gap_3()
            .pr_2()
            .pb_1()
            .child(content)
            .children(self.error.as_ref().map(|error| {
                div()
                    .border_t_1()
                    .border_color(paint(BORDER))
                    .pt_2()
                    .text_color(paint(RED))
                    .child(error.clone())
            }))
    }
}
