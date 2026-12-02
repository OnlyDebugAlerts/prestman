use super::*;
use crate::{
    graphql,
    request::{GraphqlOptions, Request},
};

pub(super) struct GraphqlFields {
    pub(super) variables: Entity<EditorState>,
    pub(super) operation: Entity<InputState>,
    pub(super) schema: Entity<EditorState>,
    _subscriptions: [Subscription; 2],
}

impl GraphqlFields {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let variables = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("jsonc")
                .line_number(true)
        });
        let operation =
            cx.new(|cx| InputState::new(window, cx).placeholder("Operation name (optional)"));
        let schema = cx.new(|cx| EditorState::new(window, cx).line_number(true));
        let variables_change = cx.subscribe(&variables, |view, state, event, cx| {
            if matches!(event, InputEvent::Change) {
                if let Some(options) = view.requests[view.selected].draft.graphql_options_mut() {
                    options.variables = state.read(cx).value().to_string();
                    cx.notify();
                }
            }
        });
        let operation_change = cx.subscribe(&operation, |view, state, event, cx| {
            if matches!(event, InputEvent::Change) {
                if let Some(options) = view.requests[view.selected].draft.graphql_options_mut() {
                    options.operation_name = state.read(cx).value().to_string();
                    cx.notify();
                }
            }
        });
        Self {
            variables,
            operation,
            schema,
            _subscriptions: [variables_change, operation_change],
        }
    }

    pub(super) fn load(&self, options: &GraphqlOptions, window: &mut Window, cx: &mut App) {
        self.variables.update(cx, |editor, cx| {
            editor.set_value(options.variables.clone(), window, cx)
        });
        self.operation.update(cx, |input, cx| {
            input.set_value(options.operation_name.clone(), window, cx)
        });
    }
}

#[derive(Default)]
pub(super) struct GraphqlState {
    pub(super) loading: bool,
    schema: Option<(Request, Vec<Variable>, Result<String, String>)>,
}

fn same_endpoint(target: &Request, draft: &Request) -> bool {
    draft.graphql.is_some()
        && target.url == draft.url
        && target.headers == draft.headers
        && target.authorization == draft.authorization
        && target.query == draft.query
        && target.path_variables == draft.path_variables
}

impl Workspace {
    pub(super) fn graphql_schema_result(&self) -> Option<&Result<String, String>> {
        let entry = self.active();
        let (target, variables, result) = entry.graphql_state.schema.as_ref()?;
        let environment = self
            .active_environment()
            .map_or(&[][..], |environment| environment.variables.as_slice());
        (same_endpoint(target, &entry.draft) && variables == environment).then_some(result)
    }

    pub(super) fn sync_graphql_schema(&self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self
            .graphql_schema_result()
            .and_then(|result| result.as_ref().ok())
            .cloned()
            .unwrap_or_default();
        self.graphql_fields
            .schema
            .update(cx, |editor, cx| editor.set_value(text, window, cx));
    }

    pub(super) fn load_graphql_schema(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entry = self.active();
        if entry.graphql_state.loading
            || entry.draft.graphql.is_none()
            || entry.draft.url.trim().is_empty()
        {
            return;
        }
        let id = entry.id;
        let target = graphql::introspection_request(&entry.draft);
        let scopes = self.variable_scopes();
        let environment = scopes.environment.clone();
        let client = match &self.client {
            Ok(client) => client.clone(),
            Err(error) => {
                let error = error.clone();
                self.requests[self.selected].graphql_state.schema =
                    Some((target, environment, Err(error)));
                cx.notify();
                return;
            }
        };
        self.requests[self.selected].graphql_state.loading = true;
        cx.spawn_in(window, async move |view, cx| {
            let request = target.clone();
            let result = cx
                .background_spawn(async move {
                    let request = scopes.resolve_request(&request)?;
                    graphql::load_schema(&client, request)
                })
                .await
                .map_err(|error| format!("{error:#}"));
            _ = view.update_in(cx, |view, window, cx| {
                let Some(index) = view.request_index(id) else {
                    return;
                };
                let entry = &mut view.requests[index];
                entry.graphql_state.loading = false;
                if same_endpoint(&target, &entry.draft) {
                    entry.graphql_state.schema = Some((target, environment, result));
                }
                if view.selected == index {
                    view.sync_graphql_schema(window, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
