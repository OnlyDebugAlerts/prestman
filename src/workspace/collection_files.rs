use anyhow::{Context as _, Result};

use super::*;
use crate::collection_import::{Import, ImportedEnvironment, Source};
use crate::openapi::{self, ImportedCollection};
use crate::variables::Environment;

#[derive(Default)]
pub(super) struct CollectionImport {
    pub(super) pending: Option<Uuid>,
    pub(super) preview: Option<Import>,
    pub(super) error: Option<String>,
}

pub(super) struct OpenApiImport {
    pub(super) url: Entity<InputState>,
    pub(super) busy: bool,
    pub(super) error: Option<String>,
    _subscription: Subscription,
}

impl Workspace {
    pub(super) fn collection_import_unavailable(&self) -> Option<&'static str> {
        if self.in_team() {
            Some("Open Local workspace to import collections and their variable values.")
        } else {
            self.api_import_unavailable()
        }
    }

    pub(super) fn choose_collection_import(
        &mut self,
        source: Source,
        folder: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.collection_import_unavailable().is_some()
            || self.settings.collection_import.pending.is_some()
            || self
                .openapi_import
                .as_ref()
                .is_some_and(|import| import.busy)
        {
            return;
        }
        let token = Uuid::new_v4();
        self.settings.collection_import = CollectionImport {
            pending: Some(token),
            ..CollectionImport::default()
        };
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: !folder,
            directories: folder,
            multiple: !folder,
            prompt: Some(format!("Import from {}", source.label()).into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result: Result<Option<Import>> = async {
                let paths = picker
                    .await
                    .context("The file dialog closed unexpectedly")??;
                let Some(paths) = paths.filter(|paths| !paths.is_empty()) else {
                    return Ok(None);
                };
                cx.background_spawn(async move {
                    let mut imported = Import::default();
                    for path in paths {
                        imported.extend(source.read(&path)?);
                    }
                    Ok(Some(imported))
                })
                .await
            }
            .await;
            _ = view.update_in(cx, |view, _, cx| {
                let import = &mut view.settings.collection_import;
                if import.pending == Some(token) {
                    import.pending = None;
                    match result {
                        Ok(preview) => import.preview = preview,
                        Err(error) => import.error = Some(format!("{error:#}")),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn commit_collection_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.collection_import_unavailable().is_some() {
            return;
        }
        let Some(import) = self.settings.collection_import.preview.take() else {
            return;
        };
        if import.is_empty() {
            return;
        }
        match self.insert_collections(&import.collections, &import.environments, window, cx) {
            Ok(()) => {
                self.close_settings(window, cx);
                self.focus_url(window, cx);
            }
            Err(error) => {
                self.settings.collection_import.preview = Some(import);
                self.settings.collection_import.error = Some(format!("{error:#}"));
                cx.notify();
            }
        }
    }

    pub(super) fn api_import_unavailable(&self) -> Option<&'static str> {
        if self.storage.is_err() {
            Some("Import is unavailable because Prestman could not open its local storage.")
        } else if !self.team_can_edit() {
            Some("You need edit access to import into this team workspace.")
        } else if self.cloud_is_open() || self.comparing_cloud() {
            Some("Return to the workspace before importing.")
        } else {
            None
        }
    }

    pub(super) fn open_api_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.api_import_unavailable().is_some() || self.openapi_import.is_some() {
            return;
        }
        let url = cx.new(|cx| {
            InputState::new(window, cx).placeholder("https://api.example.com/openapi.json")
        });
        let subscription =
            cx.subscribe_in(&url, window, |view, _, event, window, cx| match event {
                InputEvent::Change => {
                    if let Some(import) = &mut view.openapi_import {
                        import.error = None;
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { .. } => view.import_api_url(window, cx),
                _ => {}
            });
        self.openapi_import = Some(OpenApiImport {
            url,
            busy: false,
            error: None,
            _subscription: subscription,
        });
        cx.notify();
    }

    pub(super) fn import_api_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.collection_import.pending.is_some() {
            return;
        }
        let Some(import) = self.openapi_import.as_mut().filter(|import| !import.busy) else {
            return;
        };
        import.busy = true;
        import.error = None;
        let id = import.url.entity_id();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import Swagger / OpenAPI".into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = async {
                let paths = picker
                    .await
                    .context("The file dialog closed unexpectedly")??;
                let Some(path) = paths.and_then(|paths| paths.into_iter().next()) else {
                    return Ok(None);
                };
                cx.background_spawn(async move { openapi::read_file(&path) })
                    .await
                    .map(Some)
            }
            .await;
            _ = view.update_in(cx, |view, window, cx| {
                view.finish_api_import(id, result, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn import_api_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.collection_import.pending.is_some() {
            return;
        }
        let Some(import) = self.openapi_import.as_mut().filter(|import| !import.busy) else {
            return;
        };
        let address = import.url.read(cx).value().trim().to_owned();
        if address.is_empty() {
            return;
        }
        import.busy = true;
        import.error = None;
        let id = import.url.entity_id();
        cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_spawn(async move { openapi::read_url(&address) })
                .await
                .map(Some);
            _ = view.update_in(cx, |view, window, cx| {
                view.finish_api_import(id, result, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_api_import(
        &mut self,
        id: EntityId,
        result: Result<Option<ImportedCollection>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .openapi_import
            .as_ref()
            .is_none_or(|import| import.url.entity_id() != id)
        {
            return;
        }
        let result = result.and_then(|collection| {
            if let Some(collection) = collection {
                if let Some(message) = self.api_import_unavailable() {
                    anyhow::bail!("{message}");
                }
                self.insert_collections(&[collection], &[], window, cx)?;
                self.close_settings(window, cx);
                self.focus_url(window, cx);
            }
            Ok(())
        });
        if let Some(import) = &mut self.openapi_import {
            import.busy = false;
            import.error = result.err().map(|error| format!("{error:#}"));
        }
        cx.notify();
    }

    fn insert_collections(
        &mut self,
        collections: &[ImportedCollection],
        environments: &[ImportedEnvironment],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let first = self.requests.len();
        let previous_groups = self.collections.len();
        let previous_profiles = self.environments.profiles.len();
        let mut next_collection_id = self.next_collection_id;
        let mut next_request_id = self.next_request_id;
        let mut groups = Vec::new();
        let mut requests = Vec::new();
        let in_team = self.in_team();
        for imported in collections {
            let root = next_collection_id;
            next_collection_id = root
                .checked_add(1 + imported.folders.len())
                .context("Too many collections")?;
            groups.push(Collection {
                parent_id: None,
                id: root,
                name: imported.name.clone(),
                variables: if in_team {
                    Vec::new()
                } else {
                    imported.variables.clone()
                },
            });
            for mut folder in imported.folders.iter().cloned() {
                folder.id += root;
                folder.parent_id = Some(root + folder.parent_id.unwrap_or(0));
                if in_team {
                    folder.variables.clear();
                }
                groups.push(folder);
            }
            let first_id = next_request_id;
            next_request_id = first_id
                .checked_add(imported.requests.len())
                .context("Too many requests")?;
            for (index, (parent, request)) in imported.requests.iter().enumerate() {
                requests.push(Entry::new(
                    first_id + index,
                    Some(root + parent),
                    request.clone(),
                    Some(request.clone()),
                ));
            }
        }
        self.collections.extend(groups);
        self.requests.extend(requests);
        for imported in environments {
            let base = imported.name.trim();
            let base = if base.is_empty() {
                "Imported environment"
            } else {
                base
            };
            let mut name = base.to_owned();
            let mut suffix = 2;
            while self
                .environments
                .profiles
                .iter()
                .any(|env| env.name.eq_ignore_ascii_case(&name))
            {
                name = format!("{base} ({suffix})");
                suffix += 1;
            }
            self.environments.profiles.push(Environment {
                id: Uuid::new_v4(),
                name,
                variables: imported.variables.clone(),
            });
        }
        // A single save commits all files, their collections and their environments together.
        if !self.persist("Could not import collection", cx) {
            self.collections.truncate(previous_groups);
            self.requests.truncate(first);
            self.environments.profiles.truncate(previous_profiles);
            anyhow::bail!(
                "{}",
                self.save_error
                    .take()
                    .unwrap_or_else(|| "Could not save the collection".into())
            );
        }
        self.next_collection_id = next_collection_id;
        self.next_request_id = next_request_id;
        if first < self.requests.len() {
            self.request_pane = RequestPane::Body;
            self.select_request(first, window, cx);
        }
        Ok(())
    }
}
