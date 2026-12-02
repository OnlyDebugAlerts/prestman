use anyhow::Context as _;

use super::*;
use crate::request::{BodyKind, Pair};

impl Workspace {
    pub(super) fn set_body_kind(
        &mut self,
        id: usize,
        kind: BodyKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entry = &mut self.requests[self.selected];
        let draft = &mut entry.draft;
        if entry.id != id
            || draft.grpc.is_some()
            || draft.graphql.is_some()
            || draft.body_kind == Some(kind)
        {
            return;
        }
        let previous = draft.body_kind();
        draft.body_kind = Some(kind);
        if previous != kind {
            draft.headers.retain(|row| {
                !row.enabled || !row.name.trim().eq_ignore_ascii_case("content-type")
            });
            if let Some(content_type) = kind.content_type() {
                draft.headers.push(Pair {
                    name: "Content-Type".into(),
                    value: content_type.into(),
                    ..Pair::default()
                });
            }
        }
        if let Some(options) = draft.graphql_options() {
            self.graphql_fields.load(options, window, cx);
        }
        self.body_format_error = None;
        self.variable_hover = None;
        self.load_pairs(PairKind::Headers, window, cx);
        self.load_request_body_editor(window, cx);
        cx.notify();
    }

    pub(super) fn choose_body_file(
        &mut self,
        multipart_row: Option<EntityId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.active().id;
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose an upload file".into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = picker
                .await
                .context("The file dialog closed unexpectedly")
                .and_then(|result| result.context("Could not choose an upload file"));
            _ = view.update_in(cx, |view, window, cx| {
                if view.active().id != id {
                    return;
                }
                let expected_kind = if multipart_row.is_some() {
                    BodyKind::Multipart
                } else {
                    BodyKind::BinaryFile
                };
                if view.active().draft.body_kind() != expected_kind {
                    return;
                }
                match result {
                    Ok(Some(paths)) => {
                        if let Some(path) = paths.first() {
                            let Some(path) = path.to_str() else {
                                view.body_format_error =
                                    Some("The file path is not valid UTF-8".into());
                                cx.notify();
                                return;
                            };
                            view.body_format_error = None;
                            if let Some(row_id) = multipart_row {
                                view.set_multipart_file(row_id, path.into(), window, cx);
                            } else {
                                view.requests[view.selected].draft.body_file = path.into();
                                view.body_file
                                    .update(cx, |input, cx| input.set_value(path, window, cx));
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(error) => view.body_format_error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
