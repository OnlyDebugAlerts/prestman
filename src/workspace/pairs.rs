use super::*;
use crate::request::{MultipartField, Pair, replace_query};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PairKind {
    Query,
    Headers,
    Path,
    UrlEncoded,
    Multipart,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RequestPane {
    Pairs(PairKind),
    Body,
    Authorization,
    Scripts,
    ImportedDetails,
    ServiceDefinition,
    GraphqlVariables,
    GraphqlSchema,
}

pub(super) struct PairFields {
    pub(super) enabled: bool,
    pub(super) name: Entity<InputState>,
    pub(super) value: Entity<InputState>,
    pub(super) file: bool,
    _subscriptions: [Subscription; 2],
}

impl PairFields {
    fn new(kind: PairKind, pair: &Pair, window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Name")
                .default_value(pair.name.clone())
        });
        let value = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Value")
                .default_value(pair.value.clone())
        });
        let subscriptions = [&name, &value].map(|field| {
            cx.subscribe_in(field, window, move |this, field, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.edit_pair(kind, &field, window, cx);
                }
            })
        });
        Self {
            enabled: pair.enabled,
            name,
            value,
            file: false,
            _subscriptions: subscriptions,
        }
    }

    fn pair(&self, cx: &App) -> Pair {
        Pair {
            name: self.name.read(cx).value().to_string(),
            value: self.value.read(cx).value().to_string(),
            enabled: self.enabled,
        }
    }

    fn is_blank(&self, cx: &App) -> bool {
        self.name.read(cx).value().is_empty() && self.value.read(cx).value().is_empty()
    }
}

impl Workspace {
    pub(super) fn pair_fields(&self, kind: PairKind) -> &[PairFields] {
        match kind {
            PairKind::Query => &self.query,
            PairKind::Headers => &self.headers,
            PairKind::Path => &self.path_variables,
            PairKind::UrlEncoded => &self.urlencoded,
            PairKind::Multipart => &self.multipart,
        }
    }

    fn pair_fields_mut(&mut self, kind: PairKind) -> &mut Vec<PairFields> {
        match kind {
            PairKind::Query => &mut self.query,
            PairKind::Headers => &mut self.headers,
            PairKind::Path => &mut self.path_variables,
            PairKind::UrlEncoded => &mut self.urlencoded,
            PairKind::Multipart => &mut self.multipart,
        }
    }

    pub(super) fn load_pairs(
        &mut self,
        kind: PairKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entry = self.active();
        let pairs: &[Pair] = match kind {
            PairKind::Query => &entry.draft.query,
            PairKind::Headers => &entry.draft.headers,
            PairKind::Path => &entry.draft.path_variables,
            PairKind::UrlEncoded => &entry.draft.urlencoded,
            PairKind::Multipart => &[],
        };
        *self.pair_fields_mut(kind) = pairs
            .iter()
            .filter(|pair| !pair.is_blank())
            .map(|pair| (pair, false))
            .chain(
                (kind == PairKind::Multipart)
                    .then_some(entry.draft.multipart.as_slice())
                    .into_iter()
                    .flatten()
                    .filter(|field| !field.pair.is_blank())
                    .map(|field| (&field.pair, field.file)),
            )
            .map(|(pair, file)| {
                let mut fields = PairFields::new(kind, pair, window, cx);
                fields.file = file;
                fields
            })
            .collect();
        self.ensure_pair_placeholder(kind, window, cx);
    }

    fn ensure_pair_placeholder(
        &mut self,
        kind: PairKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .pair_fields(kind)
            .last()
            .is_none_or(|fields| !fields.is_blank(cx))
        {
            let fields = PairFields::new(kind, &Pair::default(), window, cx);
            self.pair_fields_mut(kind).push(fields);
        }
    }

    pub(super) fn remove_pair(
        &mut self,
        kind: PairKind,
        row_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self
            .pair_fields(kind)
            .iter()
            .position(|row| row.name.entity_id() == row_id)
        else {
            return;
        };
        let was_blank = self.pair_fields(kind)[index].is_blank(cx);
        self.pair_fields_mut(kind).remove(index);
        self.ensure_pair_placeholder(kind, window, cx);
        let fields = self.pair_fields(kind);
        if let Some(row) = fields.get(index).or_else(|| fields.last()) {
            row.name.read(cx).focus_handle(cx).focus(window, cx);
        } else {
            self.focus_url(window, cx);
        }
        if was_blank {
            cx.notify();
        } else {
            self.pairs_changed(kind, window, cx);
        }
    }

    fn edit_pair(
        &mut self,
        kind: PairKind,
        field: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .pair_fields(kind)
            .iter()
            .any(|fields| fields.name == *field || fields.value == *field)
        {
            return;
        }
        self.pairs_changed(kind, window, cx);
    }

    pub(super) fn set_pair_enabled(
        &mut self,
        kind: PairKind,
        row_id: EntityId,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self
            .pair_fields(kind)
            .iter()
            .position(|row| row.name.entity_id() == row_id)
        else {
            return;
        };
        self.pair_fields_mut(kind)[index].enabled = enabled;
        if self.pair_fields(kind)[index].is_blank(cx) {
            cx.notify();
            return;
        }
        self.pairs_changed(kind, window, cx);
    }

    pub(super) fn toggle_multipart_file(
        &mut self,
        id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(fields) = self
            .multipart
            .iter_mut()
            .find(|row| row.name.entity_id() == id)
        {
            fields.file = !fields.file;
            fields
                .value
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.pairs_changed(PairKind::Multipart, window, cx);
        }
    }

    pub(super) fn set_multipart_file(
        &mut self,
        id: EntityId,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(fields) = self
            .multipart
            .iter()
            .find(|row| row.file && row.name.entity_id() == id)
        {
            fields
                .value
                .update(cx, |input, cx| input.set_value(path, window, cx));
            self.pairs_changed(PairKind::Multipart, window, cx);
        }
    }

    fn pairs_changed(&mut self, kind: PairKind, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_pair_placeholder(kind, window, cx);
        // The spare input row belongs to the UI; it never dirties or gets saved in a request.
        let rows = self
            .pair_fields(kind)
            .iter()
            .filter(|fields| !fields.is_blank(cx));
        if kind == PairKind::Multipart {
            self.requests[self.selected].draft.multipart = rows
                .map(|fields| MultipartField {
                    pair: fields.pair(cx),
                    file: fields.file,
                })
                .collect();
        } else {
            let pairs = rows.map(|fields| fields.pair(cx)).collect();
            let draft = &mut self.requests[self.selected].draft;
            match kind {
                PairKind::Query => draft.query = pairs,
                PairKind::Headers => draft.headers = pairs,
                PairKind::Path => draft.path_variables = pairs,
                PairKind::UrlEncoded => draft.urlencoded = pairs,
                PairKind::Multipart => unreachable!(),
            }
        }
        if kind == PairKind::Query {
            let entry = &mut self.requests[self.selected];
            let url = replace_query(&entry.draft.url, &entry.draft.query);
            entry.draft.url = url.clone();
            self.url.update(cx, |input, cx| {
                input.set_value(url.clone(), window, cx);
                input.set_decorations(url_highlight::decorations(&url), cx);
            });
        } else if kind == PairKind::Headers {
            self.load_request_body_editor(window, cx);
        }
        cx.notify();
    }
}
