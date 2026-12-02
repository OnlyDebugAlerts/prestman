use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ScriptPhase {
    Pre,
    OnMessage,
    Post,
}

impl Workspace {
    pub(super) fn insert_script_example(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (editor, example) = match self.script_phase {
            ScriptPhase::OnMessage => (
                &self.on_message_script,
                "pm.test('Received a message', () => {\n  pm.expect(pm.message.data).to.be.an('object');\n});\n",
            ),
            ScriptPhase::Pre if self.active().draft.grpc.is_some() => (
                &self.pre_script,
                "pm.variables.set('timestamp', String(Date.now()));\nconsole.log('Invoking', pm.request.methodPath);\n",
            ),
            ScriptPhase::Post if self.active().draft.grpc.is_some() => (
                &self.post_script,
                "pm.test('gRPC status is OK', () => {\n  pm.expect(pm.response.statusCode).to.equal(0);\n});\nconsole.log('Response messages:', pm.response.messages.count());\n",
            ),
            ScriptPhase::Pre => (
                &self.pre_script,
                "// Use {{timestamp}} in the URL, headers or body.\npm.variables.set('timestamp', String(Date.now()));\npm.request.headers.upsert({ key: 'X-Request-Time', value: '{{timestamp}}' });\nconsole.log('Preparing', pm.request.method, String(pm.request.url));\n",
            ),
            ScriptPhase::Post => (
                &self.post_script,
                "pm.test('Status is 200', () => {\n  pm.response.to.have.status(200);\n});\n\npm.test('Response is JSON', () => {\n  pm.expect(pm.response.json()).to.be.an('object');\n});\n\n// Save a value for subsequent requests:\n// pm.environment.set('token', pm.response.json().token);\nconsole.log('Response time:', pm.response.responseTime, 'ms');\n",
            ),
        };
        if editor.read(cx).value().is_empty() {
            editor.update(cx, |editor, cx| editor.replace_all(example, window, cx));
            editor.read(cx).focus_handle(cx).focus(window, cx);
        }
    }

    pub(super) fn apply_script_mutations(
        &mut self,
        collection_id: Option<usize>,
        environment_id: Option<Uuid>,
        mutations: &[scripting::Mutation],
        cx: &mut Context<Self>,
    ) {
        if mutations.is_empty() {
            return;
        }
        if self.in_team() {
            self.save_error = self
                .save_linked_script_variables(environment_id, mutations)
                .err()
                .map(|error| format!("Could not save Local workspace variables. {error:#}"));
            return;
        }
        for mutation in mutations {
            match mutation.scope.as_str() {
                "globals" => mutation.apply(&mut self.global_variables),
                "environment" => {
                    if let Some(variables) = self.environments.variables_mut(environment_id) {
                        mutation.apply(variables);
                    }
                }
                "collection" => {
                    if let Some(collection) = self
                        .collections
                        .iter_mut()
                        .find(|item| Some(item.id) == collection_id)
                    {
                        mutation.apply(&mut collection.variables);
                    }
                }
                _ => {}
            }
        }
        self.persist("Could not save script variables", cx);
    }
}
