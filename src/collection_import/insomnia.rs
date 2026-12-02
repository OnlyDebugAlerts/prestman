use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Result, bail, ensure};
use serde_json::Value;

use crate::{
    request::{
        Authorization, BodyKind, GraphqlOptions, GrpcOptions, ImportedScript, MultipartField, Pair,
        Request, ResponseExample, merge_path_variables, query_rows, replace_query,
    },
    storage::Collection,
    variables::Variable,
};

use super::{Import, ImportedCollection, ImportedEnvironment, warn};

const MAX_TREE_DEPTH: usize = 64;

pub(super) fn parse(root: &Value) -> Result<Import> {
    let mut import = Import::default();
    if let Some(documents) = root.as_array() {
        for document in documents {
            read_document(document, &mut import)?;
        }
    } else {
        read_document(root, &mut import)?;
    }
    ensure!(
        !import.is_empty() || !import.warnings.is_empty(),
        "The Insomnia export contains no importable collections or environments"
    );
    Ok(import)
}

fn read_document(document: &Value, import: &mut Import) -> Result<()> {
    match field(document, "type") {
        "collection.insomnia.rest/5.0" | "spec.insomnia.rest/5.0" => {
            read_collection(document, import)
        }
        "environment.insomnia.rest/5.0" => {
            let name = named(document, "Insomnia Environment");
            let environment = &document["environments"];
            read_global_environment(
                name,
                environment,
                rows(&environment["subEnvironments"]),
                import,
            );
        }
        "mock.insomnia.rest/5.0" | "mcpClient.insomnia/5.0" => warn(
            &mut import.warnings,
            "Insomnia mock servers and MCP clients were skipped.",
        ),
        _ if field(document, "_type") == "export" => read_legacy(document, import)?,
        _ => bail!("Expected an Insomnia v4 JSON or v5 JSON/YAML export"),
    }
    Ok(())
}

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn named<'a>(value: &'a Value, default: &'a str) -> &'a str {
    value["name"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(default)
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn present(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Array(values) => !values.is_empty(),
        Value::Object(values) => !values.is_empty(),
        Value::String(value) => !value.trim().is_empty(),
        _ => true,
    }
}

fn format_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(value) => value.clone(),
        other => other.to_string(),
    }
}

fn template(value: &str, warnings: &mut Vec<String>) -> String {
    let mut output = String::new();
    let mut rest = value;
    if rest.contains("{%") || rest.contains("{#") {
        warn(
            warnings,
            "Insomnia template tags require manual conversion.",
        );
    }
    while let Some(start) = rest.find("{{") {
        let Some(end) = rest[start + 2..].find("}}") else {
            break;
        };
        let end = start + 2 + end + 2;
        output.push_str(&rest[..start]);
        let expression = rest[start + 2..end - 2].trim();
        let variable = expression.strip_prefix("_.").unwrap_or(expression);
        if variable.starts_with("vault.")
            || variable.starts_with("faker.")
            || variable.is_empty()
            || !variable
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.'))
        {
            warn(
                warnings,
                "Insomnia template tags require manual conversion.",
            );
            output.push_str(&rest[start..end]);
        } else {
            output.push_str("{{");
            output.push_str(variable);
            output.push_str("}}");
        }
        rest = &rest[end..];
    }
    output.push_str(rest);
    output
}

fn pair(value: &Value, warnings: &mut Vec<String>) -> Pair {
    Pair {
        name: template(field(value, "name"), warnings),
        value: template(&format_text(&value["value"]), warnings),
        enabled: value["enabled"].as_bool().unwrap_or(true)
            && !value["disabled"].as_bool().unwrap_or_default(),
    }
}

fn pairs(value: &Value, warnings: &mut Vec<String>) -> Vec<Pair> {
    rows(value)
        .iter()
        .map(|value| pair(value, warnings))
        .collect()
}

fn set_var(variables: &mut BTreeMap<String, Variable>, row: Variable) {
    variables.insert(row.name.clone(), row);
}

fn flatten_variable(
    name: String,
    value: &Value,
    variables: &mut BTreeMap<String, Variable>,
    warnings: &mut Vec<String>,
) {
    if let Some(values) = value.as_object() {
        for (key, value) in values {
            flatten_variable(format!("{name}.{key}"), value, variables, warnings);
        }
    } else if let Some(values) = value.as_array() {
        for (index, value) in values.iter().enumerate() {
            flatten_variable(format!("{name}.{index}"), value, variables, warnings);
        }
    }
    if variables.contains_key(&name) {
        warn(
            warnings,
            "An Insomnia environment contains a variable name that collides with a nested property.",
        );
    }
    set_var(
        variables,
        Variable {
            name,
            value: template(&format_text(value), warnings),
            enabled: true,
        },
    );
}

fn read_variables(
    environment: &Value,
    field_name: &str,
    warnings: &mut Vec<String>,
) -> Vec<Variable> {
    let mut variables = BTreeMap::new();
    if present(&environment["confidentialKeys"]) {
        warn(
            warnings,
            "Insomnia confidential values were imported as ordinary variables.",
        );
    }
    if field(environment, "environmentType") == "kv" {
        for item in rows(&environment["kvPairData"]) {
            if field(item, "type") == "secret" {
                warn(
                    warnings,
                    "Insomnia vault variables must be recreated manually.",
                );
                continue;
            }
            if item["isConfidential"].as_bool() == Some(true) {
                warn(
                    warnings,
                    "Insomnia confidential values were imported as ordinary variables.",
                );
            }
            let row = pair(item, warnings);
            if row.name.is_empty() {
                continue;
            }
            if row.enabled
                && field(item, "type") == "json"
                && let Ok(value) = serde_json::from_str::<Value>(field(item, "value"))
            {
                flatten_variable(row.name, &value, &mut variables, warnings);
            } else {
                set_var(
                    &mut variables,
                    Variable {
                        name: row.name,
                        value: row.value,
                        enabled: row.enabled,
                    },
                );
            }
        }
    } else if let Some(values) = environment[field_name].as_object() {
        for (key, value) in values {
            flatten_variable(key.clone(), value, &mut variables, warnings);
        }
    }
    variables.into_values().collect()
}

fn read_global_environment<'a>(
    name: &str,
    base: &Value,
    children: impl IntoIterator<Item = &'a Value>,
    import: &mut Import,
) {
    let base_variables = read_variables(base, "data", &mut import.warnings);
    let mut children = children.into_iter().peekable();
    if !base_variables.is_empty() || children.peek().is_none() {
        import.environments.push(ImportedEnvironment {
            name: name.into(),
            variables: base_variables.clone(),
        });
    }
    for child in children {
        let mut variables: BTreeMap<_, _> = base_variables
            .iter()
            .cloned()
            .map(|variable| (variable.name.clone(), variable))
            .collect();
        for variable in read_variables(child, "data", &mut import.warnings) {
            set_var(&mut variables, variable);
        }
        import.environments.push(ImportedEnvironment {
            name: format!("{name} / {}", named(child, "Environment")),
            variables: variables.into_values().collect(),
        });
    }
}

fn read_collection(document: &Value, import: &mut Import) {
    let name = named(document, "Insomnia Collection");
    let environment = &document["environments"];
    let base_variables = read_variables(environment, "data", &mut import.warnings);
    let mut tree = Tree::new(name, base_variables, &mut import.warnings);
    let defaults = Defaults::default().extend(document, name, tree.warnings);
    group_warnings(document, tree.warnings);
    if present(&document["cookieJar"]["cookies"]) {
        warn(tree.warnings, "Insomnia cookie jars were skipped.");
    }
    if present(&document["testSuites"]) {
        warn(tree.warnings, "Insomnia test suites were skipped.");
    }
    if present(&document["spec"]) {
        warn(
            tree.warnings,
            "The attached Insomnia API specification was skipped.",
        );
    }
    if present(&document["clientCertificates"]) {
        warn(tree.warnings, "Insomnia client certificates were skipped.");
    }
    for entry in rows(&document["collection"]) {
        tree.add(entry, 0, &defaults, 0, None);
    }
    add_collection_environments(
        &tree.collection,
        rows(&environment["subEnvironments"]),
        &mut import.environments,
        tree.warnings,
    );
    import.collections.push(tree.collection);
}

fn add_collection_environments<'a>(
    collection: &ImportedCollection,
    environments: impl IntoIterator<Item = &'a Value>,
    profiles: &mut Vec<ImportedEnvironment>,
    warnings: &mut Vec<String>,
) {
    for environment in environments {
        let variables = read_variables(environment, "data", warnings);
        if collection.folders.iter().any(|folder| {
            folder.variables.iter().any(|folder_variable| {
                folder_variable.enabled
                    && variables
                        .iter()
                        .any(|variable| variable.enabled && variable.name == folder_variable.name)
            })
        }) {
            warn(
                warnings,
                "An Insomnia sub-environment and folder share a variable name. Prestman gives the active environment priority.",
            );
        }
        warn(
            warnings,
            "Insomnia collection sub-environments are available as workspace environment profiles in Prestman.",
        );
        profiles.push(ImportedEnvironment {
            name: format!(
                "{} / {}",
                collection.name,
                named(environment, "Environment")
            ),
            variables,
        });
    }
}

#[derive(Default)]
struct Legacy<'a> {
    children: HashMap<&'a str, Vec<&'a Value>>,
    environments: HashMap<&'a str, Vec<&'a Value>>,
    responses: HashMap<&'a str, Vec<&'a Value>>,
    workspaces: Vec<&'a Value>,
    request_node_count: usize,
}

fn read_legacy(root: &Value, import: &mut Import) -> Result<()> {
    let resource_format = root["__export_format"].as_u64();
    ensure!(
        matches!(resource_format, Some(4 | 5)),
        "Expected Insomnia export format 4 or 5"
    );
    let resources = root["resources"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("The Insomnia export is missing its resources array"))?;
    let mut legacy = Legacy::default();
    let mut known_ids = HashSet::new();
    for resource in resources {
        let id = field(resource, "_id");
        if !id.is_empty() && !known_ids.insert(id) {
            warn(
                &mut import.warnings,
                "Insomnia resources with duplicate IDs were skipped.",
            );
            continue;
        }
        let parent = field(resource, "parentId");
        match field(resource, "_type") {
            "workspace" => legacy.workspaces.push(resource),
            "environment" => legacy
                .environments
                .entry(parent)
                .or_default()
                .push(resource),
            "response" => legacy.responses.entry(parent).or_default().push(resource),
            "request_group" | "folder" | "request" | "grpc_request" | "websocket_request"
            | "sse_request" => {
                legacy.children.entry(parent).or_default().push(resource);
                legacy.request_node_count += 1;
            }
            "cookie_jar" if present(&resource["cookies"]) => {
                warn(&mut import.warnings, "Insomnia cookie jars were skipped.");
            }
            "cookie_jar" | "project" | "proto_file" => {}
            "unit_test" | "unit_test_suite" | "test" => {
                warn(&mut import.warnings, "Insomnia test suites were skipped.");
            }
            "api_spec" => warn(
                &mut import.warnings,
                "The attached Insomnia API specification was skipped.",
            ),
            _ => warn(
                &mut import.warnings,
                "Some Insomnia resources have no equivalent in Prestman and were skipped.",
            ),
        }
    }
    for children in legacy.children.values_mut() {
        children.sort_by(|left, right| {
            let sort_key = |value: &Value| value["metaSortKey"].as_f64().unwrap_or_default();
            sort_key(left).total_cmp(&sort_key(right))
        });
    }

    let mut visited = 0;
    for workspace in &legacy.workspaces {
        let name = named(workspace, "Insomnia Collection");
        let id = field(workspace, "_id");
        let environments = legacy
            .environments
            .get(id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        if field(workspace, "scope") == "environment" {
            for base in environments {
                read_global_environment(
                    name,
                    base,
                    legacy.sub_environments(base).iter().copied(),
                    import,
                );
            }
            continue;
        }
        let base_variables = environments.first().map_or_else(Vec::new, |base| {
            read_variables(base, "data", &mut import.warnings)
        });
        let mut tree = Tree::new(name, base_variables, &mut import.warnings);
        let defaults = Defaults::default().extend(workspace, name, tree.warnings);
        group_warnings(workspace, tree.warnings);
        for entry in legacy.entries(id) {
            tree.add(entry, 0, &defaults, 0, Some(&legacy));
        }
        let sub_environments = environments
            .first()
            .map_or(&[][..], |base| legacy.sub_environments(base));
        add_collection_environments(
            &tree.collection,
            environments.iter().skip(1).chain(sub_environments).copied(),
            &mut import.environments,
            tree.warnings,
        );
        visited += tree.visited;
        import.collections.push(tree.collection);
    }

    if legacy.workspaces.is_empty() {
        let mut tree = Tree::new("Insomnia Collection", Vec::new(), &mut import.warnings);
        let defaults = Defaults::default();
        for (&parent, entries) in &legacy.children {
            if parent.is_empty() || !known_ids.contains(parent) {
                for entry in entries {
                    tree.add(entry, 0, &defaults, 0, Some(&legacy));
                }
            }
        }
        visited += tree.visited;
        if tree.visited > 0 {
            import.collections.push(tree.collection);
        }
        for (&parent, environments) in &legacy.environments {
            if parent.is_empty() || !known_ids.contains(parent) {
                for base in environments {
                    read_global_environment(
                        named(base, "Insomnia Environment"),
                        base,
                        legacy.sub_environments(base).iter().copied(),
                        import,
                    );
                }
            }
        }
    }
    if visited < legacy.request_node_count {
        warn(
            &mut import.warnings,
            "Insomnia resources without a valid parent folder or workspace were skipped.",
        );
    }
    Ok(())
}

impl<'a> Legacy<'a> {
    fn entries(&self, parent: &str) -> &[&'a Value] {
        self.children
            .get(parent)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    fn sub_environments(&self, base: &Value) -> &[&'a Value] {
        let id = field(base, "_id");
        if id.is_empty() {
            &[]
        } else {
            self.environments
                .get(id)
                .map(Vec::as_slice)
                .unwrap_or_default()
        }
    }
}

#[derive(Clone, Default)]
struct Defaults<'a> {
    auth: Option<&'a Value>,
    headers: Vec<Pair>,
    scripts: Vec<ImportedScript>,
}

impl<'a> Defaults<'a> {
    fn extend(&self, value: &'a Value, name: &str, warnings: &mut Vec<String>) -> Self {
        let auth = &value["authentication"];
        let auth = match field(auth, "type") {
            "" | "inherit" | "inherited" => self.auth,
            _ if auth["disabled"].as_bool() == Some(true) => self.auth,
            _ => Some(auth),
        };
        let mut headers = self.headers.clone();
        for header in pairs(&value["headers"], warnings) {
            if header.enabled
                && let Some(previous) = headers
                    .iter_mut()
                    .find(|row| row.enabled && row.name.eq_ignore_ascii_case(&header.name))
            {
                if matches!(
                    header.name.to_ascii_lowercase().as_str(),
                    "authorization" | "content-type" | "content-length" | "host" | "user-agent"
                ) {
                    *previous = header;
                } else {
                    previous.name = header.name;
                    previous.value.push_str(", ");
                    previous.value.push_str(&header.value);
                }
            } else {
                headers.push(header);
            }
        }
        let mut scripts = self.scripts.clone();
        for (phase, modern, legacy) in [
            ("Pre-request", "preRequest", "preRequestScript"),
            ("Post-response", "afterResponse", "afterResponseScript"),
        ] {
            let source = value["scripts"][modern]
                .as_str()
                .unwrap_or_else(|| field(value, legacy));
            if !source.trim().is_empty() {
                scripts.push(ImportedScript {
                    location: name.into(),
                    phase: phase.into(),
                    source: source.into(),
                });
                warn(
                    warnings,
                    "Insomnia scripts were saved as inactive source and may need adaptation.",
                );
            }
        }
        Self {
            auth,
            headers,
            scripts,
        }
    }
}

fn group_warnings(group: &Value, warnings: &mut Vec<String>) {
    if present(&group["description"]) || present(&group["meta"]["description"]) {
        warn(
            warnings,
            "Insomnia collection and folder descriptions were skipped.",
        );
    }
}

struct Tree<'a> {
    collection: ImportedCollection,
    warnings: &'a mut Vec<String>,
    visited: usize,
}

impl<'a> Tree<'a> {
    fn new(name: &str, variables: Vec<Variable>, warnings: &'a mut Vec<String>) -> Self {
        Self {
            collection: ImportedCollection {
                name: name.into(),
                variables,
                folders: Vec::new(),
                requests: Vec::new(),
            },
            warnings,
            visited: 0,
        }
    }

    fn add<'doc>(
        &mut self,
        entry: &'doc Value,
        parent: usize,
        defaults: &Defaults<'doc>,
        depth: usize,
        legacy: Option<&Legacy<'doc>>,
    ) {
        if depth >= MAX_TREE_DEPTH {
            warn(
                self.warnings,
                "An Insomnia folder exceeds the supported nesting depth.",
            );
            return;
        }
        self.visited += 1;
        let resource_type = field(entry, "_type");
        let id = entry["_id"]
            .as_str()
            .unwrap_or_else(|| field(&entry["meta"], "id"));
        if matches!(resource_type, "request_group" | "folder")
            || entry["children"].is_array()
            || id.starts_with("fld_")
        {
            let name = named(entry, "Folder");
            let folder = self.collection.folders.len() + 1;
            self.collection.folders.push(Collection {
                id: folder,
                name: name.into(),
                variables: read_variables(entry, "environment", self.warnings),
                parent_id: Some(parent),
            });
            group_warnings(entry, self.warnings);
            let defaults = defaults.extend(entry, name, self.warnings);
            if let Some(legacy) = legacy.filter(|_| !id.is_empty()) {
                for child in legacy.entries(id) {
                    self.add(child, folder, &defaults, depth + 1, Some(legacy));
                }
            } else {
                for child in rows(&entry["children"]) {
                    self.add(child, folder, &defaults, depth + 1, None);
                }
            }
        } else if matches!(resource_type, "websocket_request" | "sse_request")
            || id.starts_with("ws-req")
            || id.starts_with("ws_req_")
            || id.starts_with("sse_")
            || field(entry, "url").starts_with("ws://")
            || field(entry, "url").starts_with("wss://")
        {
            warn(
                self.warnings,
                "Insomnia WebSocket and standalone SSE requests were skipped.",
            );
        } else if resource_type == "grpc_request"
            || id.starts_with("greq_")
            || entry.get("reflectionApi").is_some()
        {
            let (mut request, _) = self.request(entry, defaults, legacy, id);
            request.method = field(entry, "protoMethodName")
                .trim_start_matches('/')
                .into();
            request.headers = pairs(&entry["metadata"], self.warnings);
            request.body = template(field(&entry["body"], "text"), self.warnings);
            request.grpc = Some(GrpcOptions::default());
            if present(&entry["protoFileId"]) || present(&entry["reflectionApi"]["url"]) {
                warn(
                    self.warnings,
                    "Insomnia gRPC schemas or separate reflection endpoints must be configured manually.",
                );
            }
            self.collection.requests.push((parent, request));
        } else if resource_type == "request" || entry["method"].is_string() {
            let (mut request, auth) = self.request(entry, defaults, legacy, id);
            request.query = query_rows(&request.url);
            let query = pairs(&entry["parameters"], self.warnings);
            if !query.is_empty() {
                request.query.extend(query);
                request.url = replace_query(&request.url, &request.query);
            }
            if let Some(auth) = auth {
                apply_auth(&mut request, auth, self.warnings);
            }
            request.path_variables = merge_path_variables(
                &request.url,
                &pairs(&entry["pathParameters"], self.warnings),
            );
            set_body(&mut request, &entry["body"], self.warnings);
            let settings = &entry["settings"];
            if settings["encodeUrl"]
                .as_bool()
                .or(entry["settingEncodeUrl"].as_bool())
                == Some(false)
                || settings["renderRequestBody"]
                    .as_bool()
                    .or(entry["settingRenderRequestBody"].as_bool())
                    == Some(false)
                || settings["cookies"]["send"].as_bool() == Some(false)
                || settings["cookies"]["store"].as_bool() == Some(false)
                || entry["settingSendCookies"].as_bool() == Some(false)
                || entry["settingStoreCookies"].as_bool() == Some(false)
                || matches!(field(settings, "followRedirects"), "on" | "off")
                || matches!(field(entry, "settingFollowRedirects"), "on" | "off")
            {
                warn(
                    self.warnings,
                    "Custom Insomnia request settings for redirects, cookies, URL encoding or body rendering were skipped.",
                );
            }
            self.collection.requests.push((parent, request));
        } else {
            warn(
                self.warnings,
                "An Insomnia collection item with an unsupported type was skipped.",
            );
        }
    }

    fn request<'doc>(
        &mut self,
        entry: &'doc Value,
        defaults: &Defaults<'doc>,
        legacy: Option<&Legacy<'doc>>,
        id: &str,
    ) -> (Request, Option<&'doc Value>) {
        let name = named(entry, "Request");
        let defaults = defaults.extend(entry, name, self.warnings);
        let mut request = Request {
            name: name.into(),
            method: entry["method"].as_str().unwrap_or("GET").into(),
            url: template(field(entry, "url"), self.warnings),
            headers: defaults.headers,
            description: entry["description"]
                .as_str()
                .unwrap_or_else(|| field(&entry["meta"], "description"))
                .into(),
            imported_scripts: defaults.scripts,
            ..Request::default()
        };
        if let Some(responses) = legacy.and_then(|legacy| legacy.responses.get(id)) {
            request.response_examples = responses.iter().map(|response| {
                if present(&response["bodyPath"]) && !present(&response["body"]) {
                    warn(self.warnings, "Some Insomnia response bodies refer to external files and were skipped.");
                }
                ResponseExample {
                    name: named(response, "Insomnia response").into(),
                    status: response["statusCode"].as_u64().and_then(|code| u16::try_from(code).ok()),
                    headers: pairs(&response["headers"], self.warnings),
                    body: format_text(&response["body"]),
                }
            }).collect();
        }
        (request, defaults.auth)
    }
}

fn apply_auth(request: &mut Request, auth: &Value, warnings: &mut Vec<String>) {
    let prefix = field(auth, "prefix");
    match field(auth, "type") {
        "none" => {}
        "basic" => {
            request.authorization = Authorization::Basic {
                username: template(field(auth, "username"), warnings),
                password: template(field(auth, "password"), warnings),
            }
        }
        "bearer" if prefix.is_empty() || prefix.eq_ignore_ascii_case("bearer") => {
            request.authorization = Authorization::Bearer {
                token: template(field(auth, "token"), warnings),
            };
        }
        "bearer" => {
            let token = field(auth, "token");
            let value = if prefix == "NO_PREFIX" {
                token.into()
            } else {
                format!("{prefix} {token}")
            };
            insert_header(request, "Authorization".into(), template(&value, warnings));
        }
        "apikey" => {
            let key = template(field(auth, "key"), warnings);
            let value = template(field(auth, "value"), warnings);
            match field(auth, "addTo") {
                "query" | "queryParams" => {
                    request.query.push(Pair {
                        name: key,
                        value,
                        enabled: true,
                    });
                    request.url = replace_query(&request.url, &request.query);
                }
                "" | "header" | "headers" => insert_header(request, key, value),
                _ => warn(
                    warnings,
                    "An Insomnia API-key authorization location was skipped.",
                ),
            }
        }
        _ => warn(
            warnings,
            "An Insomnia authorization type requires manual configuration.",
        ),
    }
}

fn insert_header(request: &mut Request, name: String, value: String) {
    request
        .headers
        .retain(|pair| !pair.enabled || !pair.name.eq_ignore_ascii_case(&name));
    request.headers.push(Pair {
        name,
        value,
        enabled: true,
    });
}

fn set_body(request: &mut Request, body: &Value, warnings: &mut Vec<String>) {
    let content_type = field(body, "mimeType");
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let raw = field(body, "text");
    let file = field(body, "fileName");
    let kind = match mime.as_str() {
        "application/x-www-form-urlencoded" => {
            request.urlencoded = pairs(&body["params"], warnings);
            BodyKind::UrlEncoded
        }
        "multipart/form-data" => {
            request.multipart = rows(&body["params"]).iter().map(|part| {
                let mut pair = pair(part, warnings);
                let file = field(part, "type") == "file" || present(&part["fileName"]);
                if file {
                    pair.value = template(field(part, "fileName"), warnings);
                    warn(warnings, "Insomnia file paths were retained. Select replacement files if the paths are unavailable.");
                }
                MultipartField { pair, file }
            }).collect();
            BodyKind::Multipart
        }
        "application/graphql" => {
            // Insomnia stores the GraphQL editor payload as serialized JSON.
            if let Ok(graphql) = serde_json::from_str::<Value>(raw)
                && let Some(query) = graphql["query"].as_str()
            {
                request.body = template(query, warnings);
                request.body_graphql = GraphqlOptions {
                    variables: template(&format_text(&graphql["variables"]), warnings),
                    operation_name: template(field(&graphql, "operationName"), warnings),
                };
            } else {
                request.body = template(raw, warnings);
            }
            BodyKind::Graphql
        }
        _ if !file.is_empty() => {
            request.body_file = template(file, warnings);
            warn(
                warnings,
                "Insomnia file paths were retained. Select replacement files if the paths are unavailable.",
            );
            BodyKind::BinaryFile
        }
        "" if raw.is_empty() => BodyKind::NoBody,
        "application/json" => BodyKind::Json,
        "application/xml" | "text/xml" => BodyKind::Xml,
        _ if mime.ends_with("+json") => BodyKind::Json,
        _ if mime.ends_with("+xml") => BodyKind::Xml,
        _ => BodyKind::Other,
    };
    if kind.is_text() && kind != BodyKind::Graphql {
        request.body = template(raw, warnings);
    }
    if !content_type.is_empty()
        && kind != BodyKind::Graphql
        && kind != BodyKind::Multipart
        && !request
            .headers
            .iter()
            .any(|header| header.enabled && header.name.eq_ignore_ascii_case("Content-Type"))
    {
        request.headers.push(Pair {
            name: "Content-Type".into(),
            value: content_type.into(),
            enabled: true,
        });
    }
    request.body_kind = Some(kind);
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn imports_flat_export_with_parent_links_and_response_examples() -> Result<()> {
        let source = json!({
            "_type":"export", "__export_format":4, "resources":[
                {"_type":"request", "_id":"req_1", "parentId":"fld_inner", "name":"List", "method":"GET",
                 "url":"{{ _.site }}/items/:item", "description":"Example request",
                 "pathParameters":[{"name":"item", "value":"blue basket"}],
                 "parameters":[{"name":"include", "value":"{{ _.filters.fields }}"}, {"name":"skip", "value":"1", "disabled":true}],
                 "preRequestScript":"insomnia.test('example', () => {});"},
                {"_type":"response", "parentId":"req_1", "statusCode":201, "body":"created"},
                {"_type":"workspace", "_id":"__WORKSPACE_ID__", "name":"API"},
                {"_type":"request_group", "_id":"fld_outer", "parentId":"__WORKSPACE_ID__", "name":"Outer",
                 "authentication":{"type":"basic", "username":"{{ _.user }}", "password":"pw"}},
                {"_type":"request_group", "_id":"fld_inner", "parentId":"fld_outer", "name":"Inner",
                 "environment":{"user":"tester"}},
                {"_type":"environment", "_id":"__BASE_ENVIRONMENT_ID__", "parentId":"__WORKSPACE_ID__", "name":"Base Environment",
                 "data":{"site":"https://api.example.test", "filters":{"fields":"all"}}},
                {"_type":"environment", "_id":"env_dev", "parentId":"__BASE_ENVIRONMENT_ID__", "name":"Dev",
                 "data":{"site":"https://dev.example.test"}}
            ]
        });
        let import = parse(&source)?;
        let collection = &import.collections[0];
        assert_eq!(collection.folders[1].parent_id, Some(1));
        assert_eq!(collection.requests[0].0, 2);
        assert_eq!(import.environments[0].name, "API / Dev");
        let request = &collection.requests[0].1;
        assert_eq!(request.description, "Example request");
        assert_eq!(request.query.len(), 2);
        assert!(!request.query[1].enabled);
        assert_eq!(request.imported_scripts.len(), 1);
        assert!(request.pre_request_script.is_empty());
        assert_eq!(request.response_examples[0].status, Some(201));
        assert_eq!(request.response_examples[0].body, "created");
        let resolved = crate::variables::resolve_request(
            request,
            &collection.variables,
            &collection.folders[1].variables,
        )?;
        assert_eq!(
            resolved.url,
            "https://api.example.test/items/blue%20basket?include=all"
        );
        assert_eq!(
            resolved.authorization,
            Authorization::Basic {
                username: "tester".into(),
                password: "pw".into()
            }
        );
        Ok(())
    }

    #[test]
    fn imports_nested_yaml_with_defaults_auth_overrides_and_graphql() -> Result<()> {
        let source: Value = serde_yaml::from_str(
            r#"
            type: collection.insomnia.rest/5.0
            schema_version: "5.1"
            name: Pets
            headers:
              - name: X-Group
                value: root
            authentication:
              type: bearer
              token: token
            collection:
              - name: Folder
                headers:
                  - name: X-Group
                    value: child
                children:
                  - name: GraphQL
                    url: https://api.example.test/graphql
                    method: POST
                    authentication:
                      type: none
                    body:
                      mimeType: application/graphql
                      text: ' {"query":"query Pets { pets { name } }","variables":{"limit":2},"operationName":"Pets"} '
                  - name: gRPC
                    url: grpc://api.example.test:50051
                    protoMethodName: /example.Pets/List
                    reflectionApi:
                      enabled: true
                    body:
                      text: '{}'
                  - name: Filtered
                    url: https://api.example.test/items?sort=asc
                    method: GET
                    authentication:
                      type: apikey
                      addTo: query
                      key: key
                      value: '{{ _.apiKey }}'
                    parameters:
                      - name: sort
                        value: desc
                  - name: Socket
                    url: wss://api.example.test
                    meta:
                      id: ws-req1
            environments:
              name: Base Environment
              data:
                apiKey: secret
        "#,
        )?;
        let import = parse(&source)?;
        let requests = &import.collections[0].requests;
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].1.headers[0].value, "root, child");
        assert_eq!(requests[0].1.authorization, Authorization::None);
        assert_eq!(requests[0].1.body_kind, Some(BodyKind::Graphql));
        assert_eq!(requests[0].1.body_graphql.operation_name, "Pets");
        assert_eq!(requests[0].1.body_graphql.variables, r#"{"limit":2}"#);
        assert!(requests[1].1.grpc.is_some());
        assert_eq!(requests[1].1.method, "example.Pets/List");
        assert_eq!(
            requests[2].1.url,
            "https://api.example.test/items?sort=asc&sort=desc&key={{apiKey}}"
        );
        assert!(
            import
                .warnings
                .iter()
                .any(|warning| warning.contains("WebSocket"))
        );
        Ok(())
    }

    #[test]
    fn imports_global_environment_profiles_with_base_values() -> Result<()> {
        let source = json!({"type":"environment.insomnia.rest/5.0", "name":"Global", "environments":{
            "data":{"api":"https://api.example.test","token":"base"},
            "subEnvironments":[{"name":"Dev","environmentType":"kv","kvPairData":[
                {"type":"str","name":"token","value":"development","enabled":true},
                {"type":"str","name":"disabled","value":"unused","enabled":false},
                {"type":"secret","name":"private","value":"discard"}
            ]}]
        }});
        let result = parse(&source)?;
        assert_eq!(result.environments.len(), 2);
        let dev = &result.environments[1];
        assert_eq!(dev.name, "Global / Dev");
        assert_eq!(dev.variables[0].value, "https://api.example.test");
        assert!(!dev.variables[1].enabled);
        assert_eq!(dev.variables[2].value, "development");
        assert_eq!(dev.variables.len(), 3);
        Ok(())
    }
}
