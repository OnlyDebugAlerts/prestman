use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum VariableScope {
    Global,
    Environment(Option<Uuid>),
    Collection(usize),
}

pub(super) struct VariableEditor {
    pub(super) scope: VariableScope,
    pub(super) fields: Vec<VariableFields>,
    pub(super) error: Option<String>,
    pub(super) original: Vec<Variable>,
    pub(super) environment_name: Option<Entity<InputState>>,
    pub(super) confirm_delete: bool,
}

pub(super) struct VariableFields {
    pub(super) name: Entity<InputState>,
    pub(super) value: Entity<InputState>,
    pub(super) enabled: bool,
    _subscriptions: [Subscription; 2],
}

impl VariableFields {
    fn new(variable: &Variable, window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Name")
                .default_value(variable.name.clone())
        });
        let value = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Value")
                .default_value(variable.value.clone())
        });
        let subscriptions = [&name, &value].map(|field| {
            cx.subscribe_in(field, window, |view, _, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    if let Some(editor) = &mut view.variable_editor {
                        editor.error = None;
                    }
                    view.ensure_variable_placeholder(window, cx);
                    cx.notify();
                }
            })
        });
        Self {
            name,
            value,
            enabled: variable.enabled,
            _subscriptions: subscriptions,
        }
    }

    fn is_blank(&self, cx: &App) -> bool {
        self.name.read(cx).value().is_empty() && self.value.read(cx).value().is_empty()
    }

    fn variable(&self, cx: &App) -> Variable {
        Variable {
            name: self.name.read(cx).value().trim().to_owned(),
            value: self.value.read(cx).value().to_string(),
            enabled: self.enabled,
        }
    }
}

impl VariableEditor {
    pub(super) fn save_environment(
        &self,
        id: Option<Uuid>,
        environments: &mut Environments,
        variables: Vec<Variable>,
        cx: &App,
    ) -> anyhow::Result<()> {
        let name = self
            .environment_name
            .as_ref()
            .expect("environment editor has a name field")
            .read(cx)
            .value()
            .trim()
            .to_owned();
        anyhow::ensure!(!name.is_empty(), "Enter an environment name.");
        anyhow::ensure!(
            !environments.profiles.iter().any(|environment| {
                Some(environment.id) != id && environment.name.eq_ignore_ascii_case(&name)
            }),
            "An environment named {name} already exists."
        );
        if let Some(id) = id {
            let environment = environments
                .profiles
                .iter_mut()
                .find(|environment| environment.id == id)
                .ok_or_else(|| anyhow::anyhow!("The edited environment no longer exists."))?;
            environment.name = name;
            environment.variables =
                crate::variables::merge_edits(&self.original, &variables, &environment.variables);
        } else {
            let id = Uuid::new_v4();
            environments.profiles.push(crate::variables::Environment {
                id,
                name,
                variables,
            });
            environments.active = Some(id);
        }
        Ok(())
    }

    pub(super) fn variables(&self, cx: &App) -> anyhow::Result<Vec<Variable>> {
        let variables = self
            .fields
            .iter()
            .map(|fields| fields.variable(cx))
            .filter(|variable| !variable.name.is_empty() || !variable.value.is_empty())
            .collect::<Vec<_>>();
        let mut names = HashSet::new();
        for variable in &variables {
            anyhow::ensure!(
                !variable.name.is_empty(),
                "Enter a name for every variable with a value."
            );
            anyhow::ensure!(
                !variable.name.contains(['{', '}']),
                "Enter variable names without braces. Use {{{{name}}}} in requests."
            );
            anyhow::ensure!(
                names.insert(&variable.name),
                "Duplicate variable name: {}",
                variable.name
            );
        }
        Ok(variables)
    }
}

impl Workspace {
    pub(super) fn edit_variables(
        &mut self,
        scope: VariableScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.in_team() {
            return;
        }
        self.variable_hover = None;
        self.openapi_import = None;
        let variables = match scope {
            VariableScope::Global => self.global_variables.as_slice(),
            VariableScope::Environment(Some(id)) => {
                let Some(environment) = self.environments.get(id) else {
                    return;
                };
                environment.variables.as_slice()
            }
            VariableScope::Environment(None) => &[],
            VariableScope::Collection(id) => {
                let Some(collection) = self
                    .collections
                    .iter()
                    .find(|collection| collection.id == id)
                else {
                    return;
                };
                collection.variables.as_slice()
            }
        };
        let original = variables.to_vec();
        let mut fields = variables
            .iter()
            .map(|variable| VariableFields::new(variable, window, cx))
            .collect::<Vec<_>>();
        if fields.last().is_none_or(|fields| !fields.is_blank(cx)) {
            fields.push(VariableFields::new(&Variable::default(), window, cx));
        }
        let environment_name = match scope {
            VariableScope::Environment(id) => {
                let name = id
                    .and_then(|id| self.environments.get(id))
                    .map(|environment| environment.name.clone())
                    .unwrap_or_default();
                Some(cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("Environment name")
                        .default_value(name)
                }))
            }
            _ => None,
        };
        environment_name
            .as_ref()
            .unwrap_or(&fields[0].name)
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
        self.variable_editor = Some(VariableEditor {
            scope,
            fields,
            error: None,
            original,
            environment_name,
            confirm_delete: false,
        });
        self.sync_visualizer(window, cx);
        self.save_error = None;
        cx.notify();
    }

    pub(super) fn close_variables(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.variable_hover = None;
        self.variable_editor = None;
        self.sync_visualizer(window, cx);
        self.focus_url(window, cx);
        cx.notify();
    }

    fn ensure_variable_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.variable_editor.as_ref().is_some_and(|editor| {
            editor
                .fields
                .last()
                .is_none_or(|fields| !fields.is_blank(cx))
        }) {
            let fields = VariableFields::new(&Variable::default(), window, cx);
            if let Some(editor) = &mut self.variable_editor {
                editor.fields.push(fields);
            }
        }
    }

    pub(super) fn remove_variable(
        &mut self,
        row_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = &mut self.variable_editor else {
            return;
        };
        let Some(index) = editor
            .fields
            .iter()
            .position(|fields| fields.name.entity_id() == row_id)
        else {
            return;
        };
        editor.fields.remove(index);
        editor.error = None;
        self.ensure_variable_placeholder(window, cx);
        let editor = self.variable_editor.as_ref().unwrap();
        if let Some(fields) = editor.fields.get(index).or_else(|| editor.fields.last()) {
            fields.name.read(cx).focus_handle(cx).focus(window, cx);
        } else {
            self.sidebar_focus.focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn set_variable_enabled(
        &mut self,
        row_id: EntityId,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = &mut self.variable_editor {
            if let Some(fields) = editor
                .fields
                .iter_mut()
                .find(|fields| fields.name.entity_id() == row_id)
            {
                fields.enabled = enabled;
            }
            editor.error = None;
        }
        cx.notify();
    }

    pub(super) fn save_variables(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_team() {
            return;
        }
        let Some(editor) = &mut self.variable_editor else {
            return;
        };
        let scope = editor.scope;
        let variables = match editor.variables(cx) {
            Ok(variables) => variables,
            Err(error) => {
                editor.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        if let VariableScope::Environment(id) = scope {
            let mut next = self.environments.clone();
            if let Err(error) = editor.save_environment(id, &mut next, variables, cx) {
                editor.error = Some(error.to_string());
                cx.notify();
            } else if self.persist_environments(next, window, cx) {
                self.close_variables(window, cx);
            } else if let Some(editor) = &mut self.variable_editor {
                editor.error = self.save_error.clone();
            }
            return;
        }
        let destination = match scope {
            VariableScope::Global => &mut self.global_variables,
            VariableScope::Environment(_) => unreachable!(),
            VariableScope::Collection(id) => {
                let Some(collection) = self
                    .collections
                    .iter_mut()
                    .find(|collection| collection.id == id)
                else {
                    return;
                };
                &mut collection.variables
            }
        };
        let variables = crate::variables::merge_edits(&editor.original, &variables, destination);
        let previous = std::mem::replace(destination, variables);
        if !self.persist("Could not save variables", cx) {
            match scope {
                VariableScope::Global => self.global_variables = previous,
                VariableScope::Environment(_) => unreachable!(),
                VariableScope::Collection(id) => {
                    if let Some(collection) = self
                        .collections
                        .iter_mut()
                        .find(|collection| collection.id == id)
                    {
                        collection.variables = previous;
                    }
                }
            }
            if let Some(editor) = &mut self.variable_editor {
                editor.error = self.save_error.clone();
            }
            return;
        }
        self.close_variables(window, cx);
    }

    pub(super) fn select_environment(
        &mut self,
        id: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.variable_editor.is_some()
            || self.team_uses_local_workspace_variables() == Some(false)
            || self.environments.active == id
            || id.is_some_and(|id| self.environments.get(id).is_none())
        {
            return;
        }
        let mut next = self.environments.clone();
        next.active = id;
        self.persist_environments(next, window, cx);
    }

    pub(super) fn duplicate_environment(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.in_team() {
            return;
        }
        let Some(editor) = self
            .variable_editor
            .as_mut()
            .filter(|editor| editor.scope == VariableScope::Environment(Some(id)))
        else {
            return;
        };
        let mut next = self.environments.clone();
        let duplicate = editor.variables(cx).and_then(|variables| {
            next.duplicate(id, &editor.original, &variables)
                .ok_or_else(|| anyhow::anyhow!("The edited environment no longer exists."))
        });
        match duplicate {
            Ok(id) => {
                if self.persist_environments(next, window, cx) {
                    self.edit_variables(VariableScope::Environment(Some(id)), window, cx);
                } else if let Some(editor) = &mut self.variable_editor {
                    editor.error = self.save_error.clone();
                }
            }
            Err(error) => {
                editor.error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    pub(super) fn delete_environment(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut next = self.environments.clone();
        next.profiles.retain(|environment| environment.id != id);
        if next.active == Some(id) {
            next.active = None;
        }
        if self.persist_environments(next, window, cx) {
            self.close_variables(window, cx);
        } else if let Some(editor) = &mut self.variable_editor {
            editor.error = self.save_error.clone();
        }
    }

    fn persist_environments(
        &mut self,
        next: Environments,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let previous = std::mem::replace(&mut self.environments, next);
        let saved = if self.in_team() {
            self.save_error = self
                .save_linked_variables(&self.global_variables, &self.environments)
                .err()
                .map(|error| format!("Could not save environments. {error:#}"));
            self.save_error.is_none()
        } else {
            self.persist("Could not save environments", cx)
        };
        if saved {
            self.variable_hover = None;
            self.refresh_environment_schema(window, cx);
        } else {
            self.environments = previous;
        }
        cx.notify();
        saved
    }

    pub(super) fn refresh_environment_schema(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active().draft.grpc.is_some() {
            self.sync_grpc_methods(window, cx);
            self.discover_grpc_methods_if_needed(true, window, cx);
        } else if self.active().draft.graphql.is_some() {
            self.sync_graphql_schema(window, cx);
        }
    }
}
