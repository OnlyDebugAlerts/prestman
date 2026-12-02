use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use super::{Import, ImportedCollection, ImportedEnvironment, read_text, warn};
use crate::{
    request::{
        Authorization, BodyKind, GraphqlOptions, GrpcOptions, ImportedScript, MultipartField, Pair,
        Request, ResponseExample, merge_path_variables, query_rows, replace_query,
    },
    storage::Collection,
    variables::Variable,
};

const MAX_DEPTH: usize = 64;
const MAX_ENTRIES: usize = 10_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Bru,
    Yaml,
    Json,
}

impl Format {
    fn accepts(self, path: &Path) -> bool {
        matches!(
            (self, path.extension().and_then(|ext| ext.to_str())),
            (Self::Bru, Some("bru")) | (Self::Yaml, Some("yml" | "yaml"))
        )
    }
}

pub(super) fn read(path: &Path) -> Result<Import> {
    if path.is_dir() {
        for marker in ["opencollection.yml", "opencollection.yaml", "bruno.json"] {
            let root = path.join(marker);
            if is_regular_file(&root) {
                return read(&root);
            }
        }
        bail!("Select a Bruno collection folder with bruno.json or opencollection.yml");
    }
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("bru") => {
            let root = read_bru(path)?;
            if root["variables"].is_array() && root["request"]["url"].is_null() {
                let mut import = Import::default();
                add_environments(&[root], &mut import);
                return Ok(import);
            }
            ensure!(
                root["request"]["url"].is_string(),
                "Expected a Bruno request or environment"
            );
            let mut import = Import::default();
            add_collection(
                &json!({"name": stem(path), "items": [root]}),
                Format::Bru,
                base,
                false,
                &mut import,
            )?;
            Ok(import)
        }
        Some("json") => {
            let root: Value =
                serde_json::from_str(&read_text(path)?).context("Invalid Bruno JSON")?;
            if path.file_name().is_some_and(|name| name == "bruno.json") && root["items"].is_null()
            {
                ensure!(
                    root["type"] == "collection" || root["name"].is_string(),
                    "Invalid bruno.json collection marker"
                );
                let mut import = Import::default();
                add_collection(&root, Format::Bru, base, true, &mut import)?;
                Ok(import)
            } else {
                parse(&root, base)
            }
        }
        Some("yml" | "yaml") => {
            let root = read_yaml(path)?;
            if matches!(
                file_name(path),
                "opencollection.yml" | "opencollection.yaml"
            ) && root["opencollection"].is_string()
                && root["bundled"].as_bool() != Some(true)
                && root["items"].is_null()
            {
                let mut import = Import::default();
                add_collection(&root, Format::Yaml, base, true, &mut import)?;
                Ok(import)
            } else {
                parse(&root, base)
            }
        }
        _ => bail!("Select a Bruno JSON export, a .bru file, or an OpenCollection YAML file"),
    }
}

fn parse(root: &Value, base: &Path) -> Result<Import> {
    let mut import = Import::default();
    if root["opencollection"].is_string() {
        add_collection(root, Format::Yaml, base, false, &mut import)?;
    } else if root["name"].is_string() && root["version"].is_string() && root["items"].is_array() {
        add_collection(root, Format::Json, base, false, &mut import)?;
    } else if root["name"].is_string() && root["variables"].is_array() {
        add_environments(std::slice::from_ref(root), &mut import);
    } else {
        bail!("Expected a Bruno collection export or environment");
    }
    Ok(import)
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|entry| entry.is_file())
}

fn read_yaml(path: &Path) -> Result<Value> {
    serde_yaml::from_str(&read_text(path)?)
        .with_context(|| format!("Invalid Bruno YAML in {}", path.display()))
}

fn stem(path: &Path) -> &str {
    path.file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
}

fn file_name(path: &Path) -> &str {
    path.file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
}

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn data(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn name<'a>(value: &'a Value, fallback: &'a str) -> &'a str {
    value
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(fallback)
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn pair(value: &Value) -> Option<Pair> {
    Some(Pair {
        name: value["name"].as_str()?.to_owned(),
        value: data(&value["value"]),
        enabled: value["disabled"] != true && value["enabled"] != false,
    })
}

fn pairs(value: &Value) -> Vec<Pair> {
    list(value).iter().filter_map(pair).collect()
}

fn has_data(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Array(values) => !values.is_empty(),
        Value::Object(values) => !values.is_empty(),
        Value::String(value) => !value.trim().is_empty(),
        _ => true,
    }
}

fn variant<'a>(value: &'a Value, field: &str, warnings: &mut Vec<String>) -> &'a Value {
    if let Some(variants) = value.as_array() {
        if variants.len() > 1 {
            warn(
                warnings,
                "Bruno: imported the selected body, message, or variable variant",
            );
        }
        variants
            .iter()
            .find(|row| row["selected"] == true)
            .or_else(|| variants.first())
            .map_or(&Value::Null, |row| &row[field])
    } else {
        value
    }
}

fn variables(value: &Value, warnings: &mut Vec<String>) -> Vec<Variable> {
    list(value)
        .iter()
        .filter_map(|row| {
            let Pair {
                name,
                mut value,
                mut enabled,
            } = pair(row)?;
            if row["secret"] == true {
                if value.is_empty() {
                    enabled = false;
                    warn(
                        warnings,
                        "Bruno: fill in secret variables whose values are absent from the source",
                    );
                }
            } else if row["value"].is_array()
                && list(&row["value"])
                    .iter()
                    .any(|entry| entry.get("selected").is_some())
            {
                value = data(variant(&row["value"], "value", warnings));
            } else if row["type"] == "null" && row["value"].is_null() {
                value = "null".into();
            }
            Some(Variable {
                name,
                value,
                enabled,
            })
        })
        .collect()
}

fn add_environments(rows: &[Value], import: &mut Import) {
    fn merge(
        rows: &[Value],
        index: usize,
        visited: &mut Vec<usize>,
        warnings: &mut Vec<String>,
    ) -> Vec<Variable> {
        if visited.len() == MAX_DEPTH || visited.contains(&index) {
            warn(
                warnings,
                "Bruno: could not resolve a cyclic or deeply nested environment inheritance chain",
            );
            return Vec::new();
        }
        let row = &rows[index];
        visited.push(index);
        let mut result = Vec::new();
        if let Some(parent) = row["extends"].as_str() {
            if let Some(index) = rows.iter().position(|row| row["name"] == parent) {
                result = merge(rows, index, visited, warnings);
            } else {
                warn(
                    warnings,
                    "Bruno: an inherited environment is missing from the import",
                );
            }
        }
        visited.pop();
        for value in variables(&row["variables"], warnings) {
            result.retain(|previous| previous.name != value.name);
            result.push(value);
        }
        result
    }

    for (index, row) in rows.iter().enumerate() {
        if ["externalSecrets", "dotEnvFilePath", "clientCertificates"]
            .iter()
            .any(|key| has_data(&row[*key]))
        {
            warn(
                &mut import.warnings,
                "Bruno: external secrets, .env files, and environment client certificates require manual setup",
            );
        }
        import.environments.push(ImportedEnvironment {
            name: name(&row["name"], "Bruno Environment").into(),
            variables: merge(rows, index, &mut Vec::new(), &mut import.warnings),
        });
    }
}

fn entries(dir: &Path) -> Result<Vec<(PathBuf, fs::FileType)>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("Could not read {}", dir.display()))? {
        let entry = entry?;
        if file_name(&entry.path()).starts_with('.') {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_file() || kind.is_dir() {
            entries.push((entry.path(), kind));
            ensure!(
                entries.len() <= MAX_ENTRIES,
                "Bruno directory contains too many entries"
            );
        }
    }
    entries.sort_by(|(left, _), (right, _)| left.cmp(right));
    Ok(entries)
}

fn read_item(path: &Path, format: Format) -> Result<Value> {
    match format {
        Format::Bru => read_bru(path),
        Format::Yaml => read_yaml(path),
        Format::Json => unreachable!("JSON collection exports are bundled"),
    }
}

fn read_tree(
    dir: &Path,
    format: Format,
    ignores: &[Value],
    visited: &mut usize,
    depth: usize,
    warnings: &mut Vec<String>,
) -> Result<Vec<Value>> {
    ensure!(
        depth < MAX_DEPTH,
        "Bruno collection folders are nested too deeply"
    );
    let mut items = Vec::new();
    for (path, kind) in entries(dir)? {
        *visited += 1;
        ensure!(
            *visited <= MAX_ENTRIES,
            "Bruno collection has too many files or folders"
        );
        let file = file_name(&path);
        if matches!(
            file,
            "node_modules"
                | "bruno.json"
                | "opencollection.yml"
                | "opencollection.yaml"
                | "collection.bru"
                | "folder.bru"
                | "folder.yml"
                | "folder.yaml"
        ) || (depth == 0 && file == "environments")
            || ignores
                .iter()
                .any(|ignore| string(ignore).trim_end_matches('/') == file)
        {
            continue;
        }
        if kind.is_dir() {
            let meta = match format {
                Format::Bru => ["folder.bru", "folder.bru"],
                _ => ["folder.yml", "folder.yaml"],
            }
            .map(|file| path.join(file))
            .into_iter()
            .find(|file| is_regular_file(file));
            let children = read_tree(&path, format, ignores, visited, depth + 1, warnings)?;
            if let Some(meta) = meta {
                let mut row = read_item(&meta, format)?;
                ensure!(
                    row.is_object(),
                    "Invalid Bruno folder metadata in {}",
                    meta.display()
                );
                if format == Format::Bru {
                    row["type"] = json!("folder");
                    if row["name"].is_null() || row["name"] == "folder" {
                        row["name"] = json!(file);
                    }
                } else {
                    row["info"]["type"] = json!("folder");
                    if row["info"]["name"].is_null() {
                        row["info"]["name"] = json!(file);
                    }
                }
                row["items"] = json!(children);
                items.push(row);
            } else if !children.is_empty() {
                items.push(match format {
                    Format::Bru => json!({"type":"folder", "name":file, "items":children}),
                    _ => json!({"info":{"type":"folder", "name":file}, "items":children}),
                });
            }
        } else if format.accepts(&path) {
            match read_item(&path, format) {
                Ok(item)
                    if format == Format::Bru
                        || item["info"]["type"].is_string()
                        || item["type"] == "script" =>
                {
                    items.push(item)
                }
                Ok(_) => {}
                Err(_) => warn(
                    warnings,
                    format!("Bruno: could not read {}", path.display()),
                ),
            }
        }
    }
    Ok(items)
}

fn add_collection(
    root: &Value,
    format: Format,
    base: &Path,
    disk: bool,
    import: &mut Import,
) -> Result<()> {
    let yaml = format == Format::Yaml;
    let name = name(
        if yaml {
            &root["info"]["name"]
        } else {
            &root["name"]
        },
        file_name(base),
    );
    let config = if yaml {
        &root["config"]
    } else {
        &root["brunoConfig"]
    };
    let defaults = if yaml {
        &root["request"]
    } else {
        &root["root"]["request"]
    };
    let default_path = base.join("collection.bru");
    let bru_defaults;
    let defaults = if disk && format == Format::Bru && is_regular_file(&default_path) {
        bru_defaults = read_bru(&default_path)?;
        &bru_defaults["request"]
    } else {
        defaults
    };
    let mut collection = ImportedCollection {
        name: name.into(),
        variables: variables(scope_variables(defaults, yaml), &mut import.warnings),
        folders: Vec::new(),
        requests: Vec::new(),
    };
    if ["proxy", "clientCertificates"]
        .iter()
        .any(|key| has_data(&config[*key]))
    {
        warn(
            &mut import.warnings,
            "Bruno: proxy and client certificates require manual setup",
        );
    }
    if has_data(&root["docs"]) || has_data(&root["root"]["docs"]) || has_data(&defaults["docs"]) {
        warn(
            &mut import.warnings,
            "Bruno: collection and folder documentation requires manual migration",
        );
    }
    let mut environments = list(if yaml {
        &config["environments"]
    } else {
        &root["environments"]
    })
    .to_vec();
    let environment_dir = base.join("environments");
    let mut items = None;
    if disk {
        if fs::symlink_metadata(&environment_dir).is_ok_and(|entry| entry.is_dir()) {
            for (file, kind) in entries(&environment_dir)? {
                if kind.is_file() && format.accepts(&file) {
                    match read_item(&file, format) {
                        Ok(mut row) if row.is_object() => {
                            if row["name"].is_null() {
                                row["name"] = json!(stem(&file));
                            }
                            environments.push(row);
                        }
                        _ => warn(
                            &mut import.warnings,
                            format!("Bruno: could not read environment {}", file.display()),
                        ),
                    }
                }
            }
        }
        let ignores = if yaml {
            &root["extensions"]["bruno"]["ignore"]
        } else {
            &root["ignore"]
        };
        if list(ignores).iter().any(|pattern| {
            string(pattern).contains(['*', '?', '[', '/']) && !string(pattern).ends_with('/')
        }) {
            warn(
                &mut import.warnings,
                "Bruno: complex collection ignore patterns were not applied",
            );
        }
        items = Some(read_tree(
            base,
            format,
            list(ignores),
            &mut 0,
            0,
            &mut import.warnings,
        )?);
    }
    add_environments(&environments, import);
    let inherited = Defaults::default().extend(defaults, name, yaml, &mut import.warnings);
    let mut tree = Tree {
        yaml,
        base,
        collection: &mut collection,
        warnings: &mut import.warnings,
    };
    tree.add(
        items.as_deref().unwrap_or_else(|| list(&root["items"])),
        0,
        0,
        &inherited,
    )?;
    import.collections.push(collection);
    Ok(())
}

fn scope_variables(scope: &Value, yaml: bool) -> &Value {
    if yaml {
        &scope["variables"]
    } else {
        &scope["vars"]["req"]
    }
}

#[derive(Clone, Default)]
struct Defaults {
    headers: Vec<Pair>,
    metadata: Vec<Pair>,
    auth: Option<Value>,
    scripts: Vec<ImportedScript>,
}

impl Defaults {
    fn extend(
        &self,
        source: &Value,
        location: &str,
        yaml: bool,
        warnings: &mut Vec<String>,
    ) -> Self {
        let mut next = self.clone();
        next.headers = merge_headers(&self.headers, pairs(&source["headers"]));
        next.metadata = merge_headers(&self.metadata, pairs(&source["metadata"]));
        if auth_mode(&source["auth"], yaml).is_some_and(|mode| mode != "inherit") {
            next.auth = Some(source["auth"].clone());
        }
        next.scripts.extend(scripts(source, location, yaml));
        if has_data(&source["vars"]["res"]) {
            warn(
                warnings,
                "Bruno: post-response variable extraction is stored as inactive source",
            );
        }
        next
    }
}

fn merge_headers(inherited: &[Pair], current: Vec<Pair>) -> Vec<Pair> {
    let mut merged: Vec<_> = inherited
        .iter()
        .filter(|previous| {
            !current
                .iter()
                .any(|row| row.enabled && row.name.eq_ignore_ascii_case(&previous.name))
        })
        .cloned()
        .collect();
    merged.extend(current);
    merged
}

fn script_phase(phase: &str) -> &str {
    match phase {
        "before-request" => "Pre-request",
        "after-response" => "Post-response",
        "tests" => "Tests",
        "hooks" => "Hooks",
        _ => phase,
    }
}

fn scripts(source: &Value, location: &str, yaml: bool) -> Vec<ImportedScript> {
    let mut scripts = Vec::new();
    let mut add = |phase: &str, code: String| {
        if !code.trim().is_empty() {
            scripts.push(ImportedScript {
                location: location.into(),
                phase: script_phase(phase).into(),
                source: code,
            });
        }
    };
    if yaml {
        for row in list(&source["scripts"]) {
            add(name(&row["type"], "Script"), data(&row["code"]));
        }
    } else {
        for (key, phase) in [
            ("req", "before-request"),
            ("res", "after-response"),
            ("beforeCallStart", "grpc:before-call-start"),
            ("afterCallEnd", "grpc:after-call-end"),
            ("beforeMessageSend", "grpc:before-message-send"),
            ("afterMessageReceive", "grpc:after-message-receive"),
        ] {
            add(phase, data(&source["script"][key]));
        }
        add("tests", data(&source["tests"]));
        if has_data(&source["vars"]["res"]) {
            add("Post-response variables", data(&source["vars"]["res"]));
        }
    }
    for (key, phase) in [("assertions", "Assertions"), ("actions", "Actions")] {
        if has_data(&source[key]) {
            add(
                phase,
                serde_json::to_string_pretty(&source[key]).unwrap_or_default(),
            );
        }
    }
    scripts
}

fn auth_mode(auth: &Value, yaml: bool) -> Option<&str> {
    auth.as_str()
        .or_else(|| auth[if yaml { "type" } else { "mode" }].as_str())
}

struct Tree<'a> {
    yaml: bool,
    base: &'a Path,
    collection: &'a mut ImportedCollection,
    warnings: &'a mut Vec<String>,
}

impl Tree<'_> {
    fn add(
        &mut self,
        items: &[Value],
        parent: usize,
        depth: usize,
        inherited: &Defaults,
    ) -> Result<()> {
        ensure!(
            depth < MAX_DEPTH,
            "Bruno collection folders are nested too deeply"
        );
        let mut items: Vec<_> = items.iter().collect();
        items.sort_by_key(|row| {
            (if self.yaml {
                &row["info"]["seq"]
            } else {
                &row["seq"]
            })
            .as_u64()
            .unwrap_or(u64::MAX)
        });
        for row in items {
            ensure!(
                self.collection.requests.len() + self.collection.folders.len() < MAX_ENTRIES,
                "Bruno collection contains too many items"
            );
            let info = if self.yaml { &row["info"] } else { row };
            let kind = name(&info["type"], string(&row["type"]));
            let title = name(
                &info["name"],
                if kind == "folder" {
                    "Folder"
                } else {
                    "Request"
                },
            );
            if kind == "folder" || row["items"].is_array() {
                let id = self.collection.folders.len() + 1;
                let scope = &row["request"];
                self.collection.folders.push(Collection {
                    id,
                    name: title.into(),
                    parent_id: Some(parent),
                    variables: variables(scope_variables(scope, self.yaml), self.warnings),
                });
                if has_data(&row["docs"]) || has_data(&info["description"]) {
                    warn(
                        self.warnings,
                        "Bruno: collection and folder documentation requires manual migration",
                    );
                }
                let inherited = inherited.extend(scope, title, self.yaml, self.warnings);
                self.add(list(&row["items"]), id, depth + 1, &inherited)?;
            } else if let Some(request) = self.request(row, kind, title, inherited) {
                self.collection.requests.push((parent, request));
            }
        }
        Ok(())
    }

    fn request(
        &mut self,
        row: &Value,
        kind: &str,
        title: &str,
        inherited: &Defaults,
    ) -> Option<Request> {
        let detail = match (self.yaml, kind) {
            (true, "http" | "graphql" | "grpc") => &row[kind],
            (
                false,
                "http" | "http-request" | "graphql" | "graphql-request" | "grpc" | "grpc-request",
            ) => &row["request"],
            (_, "websocket" | "ws" | "ws-request" | "websocket-request" | "app" | "script") => {
                warn(
                    self.warnings,
                    format!("Bruno: unsupported {kind} item skipped"),
                );
                return None;
            }
            _ => {
                warn(
                    self.warnings,
                    "Bruno: an unrecognized collection item was skipped",
                );
                return None;
            }
        };
        let grpc = matches!(kind, "grpc" | "grpc-request");
        let body = variant(&detail["body"], "body", self.warnings);
        let graphql = matches!(kind, "graphql" | "graphql-request")
            || (!self.yaml && body["mode"] == "graphql");
        let mut url = string(&detail["url"]).to_owned();
        if url.trim().is_empty() {
            warn(
                self.warnings,
                format!("Bruno: request {title} has no URL and was skipped"),
            );
            return None;
        }
        let method = if grpc {
            string(&detail["method"]).trim_start_matches('/').to_owned()
        } else {
            name(&detail["method"], if graphql { "POST" } else { "GET" }).to_ascii_uppercase()
        };
        let mut query = Vec::new();
        let mut path_variables = Vec::new();
        for param in list(&detail["params"]) {
            let Some(param_pair) = pair(param) else {
                continue;
            };
            if param["type"] == "path" {
                path_variables.push(param_pair);
            } else {
                query.push(param_pair);
            }
        }
        if query.is_empty() {
            query = query_rows(&url);
        } else {
            url = replace_query(&url, &query);
        }
        let mut headers = if grpc {
            merge_headers(&inherited.metadata, pairs(&detail["metadata"]))
        } else {
            merge_headers(&inherited.headers, pairs(&detail["headers"]))
        };
        let auth = match auth_mode(&detail["auth"], self.yaml) {
            None | Some("inherit") => inherited.auth.as_ref().unwrap_or(&Value::Null),
            _ => &detail["auth"],
        };
        let authorization = authorization(auth, self.yaml, &mut headers, &mut query, self.warnings);
        if !query
            .iter()
            .filter(|row| row.enabled && !row.is_blank())
            .eq(&query_rows(&url))
        {
            url = replace_query(&url, &query);
        }
        let description = if self.yaml {
            description(&row["docs"], &row["info"]["description"])
        } else {
            description(&detail["docs"], &row["description"])
        };
        let runtime = if self.yaml { &row["runtime"] } else { detail };
        let mut imported_scripts = inherited.scripts.clone();
        imported_scripts.extend(scripts(runtime, title, self.yaml));
        let request_variables = scope_variables(runtime, self.yaml);
        if has_data(request_variables) {
            warn(
                self.warnings,
                "Bruno: request-level variables were retained as inactive source and require manual setup",
            );
            imported_scripts.push(ImportedScript {
                location: title.into(),
                phase: "Request variables".into(),
                source: serde_json::to_string_pretty(request_variables).unwrap_or_default(),
            });
        }
        if !imported_scripts.is_empty() {
            warn(
                self.warnings,
                "Bruno: scripts and tests were imported as inactive source",
            );
        }
        let response_examples = list(if self.yaml {
            &row["examples"]
        } else if detail["examples"].is_array() {
            &detail["examples"]
        } else {
            &row["examples"]
        })
        .iter()
        .map(response_example)
        .collect();
        let settings = if self.yaml {
            &row["settings"]
        } else {
            &detail["settings"]
        };
        if settings["timeout"]
            .as_u64()
            .is_some_and(|timeout| timeout != 0 && !grpc)
            || settings["followRedirects"] == false
            || settings["encodeUrl"] == false
            || settings["maxRedirects"]
                .as_u64()
                .is_some_and(|maximum| maximum != 5)
        {
            warn(
                self.warnings,
                "Bruno: custom HTTP execution settings require manual setup",
            );
        }
        let mut request = Request {
            name: title.into(),
            method,
            path_variables: merge_path_variables(&url, &path_variables),
            url,
            headers,
            query,
            authorization,
            description,
            response_examples,
            imported_scripts,
            ..Request::default()
        };
        if grpc {
            let message = if self.yaml {
                &detail["message"]
            } else {
                &body["grpc"]
            };
            request.body = if message.is_string() {
                data(message)
            } else {
                data(variant(
                    message,
                    if self.yaml { "message" } else { "content" },
                    self.warnings,
                ))
            };
            if request.body.is_empty() {
                request.body = "{}".into();
            }
            request.grpc = Some(GrpcOptions {
                timeout_ms: settings["timeout"].as_u64().unwrap_or_default(),
                ..GrpcOptions::default()
            });
            if has_data(&detail["protoFilePath"]) || has_data(&detail["protoPath"]) {
                warn(
                    self.warnings,
                    "Bruno: gRPC proto files require manual selection",
                );
            }
        } else if graphql {
            let body = if self.yaml { body } else { &body["graphql"] };
            request.body = data(&body["query"]);
            request.graphql = Some(GraphqlOptions {
                variables: data(&body["variables"]),
                operation_name: data(&body["operationName"]),
            });
        } else {
            import_body(&mut request, body, self.yaml, self.base, self.warnings);
        }
        Some(request)
    }
}

fn description(docs: &Value, summary: &Value) -> String {
    for value in [docs, summary] {
        let value = value
            .as_str()
            .or_else(|| value["content"].as_str())
            .unwrap_or_default();
        if !value.is_empty() {
            return value.into();
        }
    }
    String::new()
}

fn response_example(value: &Value) -> ResponseExample {
    let response = &value["response"];
    let status = [
        &response["status"],
        &response["statusCode"],
        &value["status"],
        &value["statusCode"],
    ]
    .into_iter()
    .find_map(|value| {
        value
            .as_u64()
            .and_then(|value| u16::try_from(value).ok())
            .or_else(|| value.as_str()?.parse().ok())
    });
    let body = &response["body"];
    let body = [
        body.get("data"),
        body.get("content"),
        response.get("data"),
        response.get("body"),
        value.get("body"),
    ]
    .into_iter()
    .flatten()
    .find(|value| !value.is_null())
    .unwrap_or(&Value::Null);
    ResponseExample {
        name: name(&value["name"], name(&value["title"], "Example")).into(),
        status,
        headers: pairs(if response["headers"].is_array() {
            &response["headers"]
        } else {
            &value["headers"]
        }),
        body: data(body),
    }
}

fn authorization(
    auth: &Value,
    yaml: bool,
    headers: &mut Vec<Pair>,
    query: &mut Vec<Pair>,
    warnings: &mut Vec<String>,
) -> Authorization {
    let Some(mode) = auth_mode(auth, yaml) else {
        return Authorization::None;
    };
    let fields = if yaml { auth } else { &auth[mode] };
    match mode {
        "none" | "inherit" => Authorization::None,
        "bearer" => Authorization::Bearer {
            token: data(&fields["token"]),
        },
        "basic" => Authorization::Basic {
            username: data(&fields["username"]),
            password: data(&fields["password"]),
        },
        "apikey" => {
            if let Some(name) = fields["key"].as_str().filter(|name| !name.is_empty()) {
                let value = data(&fields["value"]);
                let destination = if fields["placement"] == "query" {
                    query
                } else {
                    headers
                };
                let query_placement = fields["placement"] == "query";
                destination.retain(|row| {
                    !row.enabled
                        || if query_placement {
                            row.name != name
                        } else {
                            !row.name.eq_ignore_ascii_case(name)
                        }
                });
                destination.push(Pair {
                    name: name.into(),
                    value,
                    enabled: true,
                });
            }
            Authorization::None
        }
        _ => {
            warn(
                warnings,
                format!("Bruno: {mode} authorization requires manual setup"),
            );
            Authorization::None
        }
    }
}

fn file_path(path: &str, base: &Path) -> String {
    let local = Path::new(path);
    if path.is_empty()
        || path.contains("{{")
        || local.is_absolute()
        || path.as_bytes().get(1) == Some(&b':')
        || path.starts_with('\\')
    {
        path.to_owned()
    } else {
        base.join(local).to_string_lossy().into_owned()
    }
}

fn add_content_type(request: &mut Request, content_type: &str) {
    if !content_type.is_empty()
        && !request
            .headers
            .iter()
            .any(|header| header.enabled && header.name.eq_ignore_ascii_case("content-type"))
    {
        request.headers.push(Pair {
            name: "Content-Type".into(),
            value: content_type.into(),
            enabled: true,
        });
    }
}

fn import_body(
    request: &mut Request,
    body: &Value,
    yaml: bool,
    base: &Path,
    warnings: &mut Vec<String>,
) {
    let mode = string(&body[if yaml { "type" } else { "mode" }]);
    let field = |key: &str| if yaml { &body["data"] } else { &body[key] };
    request.body_kind = Some(match mode {
        "" | "none" => BodyKind::NoBody,
        "json" | "xml" | "text" | "sparql" => {
            request.body = data(field(mode));
            match mode {
                "json" => BodyKind::Json,
                "xml" => BodyKind::Xml,
                "sparql" => {
                    add_content_type(request, "application/sparql-query");
                    BodyKind::Other
                }
                _ => BodyKind::Other,
            }
        }
        "form-urlencoded" => {
            request.urlencoded = pairs(field("formUrlEncoded"));
            BodyKind::UrlEncoded
        }
        "multipart-form" => {
            for part in list(field("multipartForm")) {
                let Some(mut pair) = pair(part) else { continue };
                if has_data(&part["contentType"]) {
                    warn(
                        warnings,
                        "Bruno: custom multipart part content types require manual setup",
                    );
                }
                let file = part["type"] == "file";
                if file {
                    if let Some(files) = part["value"].as_array() {
                        request
                            .multipart
                            .extend(files.iter().filter_map(Value::as_str).map(|path| {
                                MultipartField {
                                    pair: Pair {
                                        value: file_path(path, base),
                                        ..pair.clone()
                                    },
                                    file,
                                }
                            }));
                        continue;
                    }
                    pair.value = file_path(&pair.value, base);
                }
                request.multipart.push(MultipartField { pair, file });
            }
            BodyKind::Multipart
        }
        "file" => {
            let entries = list(field("file"));
            if let Some(file) = entries.iter().find(|row| row["selected"] == true) {
                request.body_file = file_path(string(&file["filePath"]), base);
                add_content_type(request, string(&file["contentType"]));
            }
            if entries.len() > 1 {
                warn(
                    warnings,
                    "Bruno: only the selected binary body file was imported",
                );
            }
            BodyKind::BinaryFile
        }
        _ => {
            warn(
                warnings,
                format!("Bruno: {mode} request bodies require manual setup"),
            );
            BodyKind::NoBody
        }
    });
}

fn indentation(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

fn outdent(lines: &[&str]) -> String {
    let depth = lines
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| indentation(line))
        .min()
        .unwrap_or_default();
    lines
        .iter()
        .map(|line| &line[depth.min(indentation(line))..])
        .collect::<Vec<_>>()
        .join("\n")
}

fn blocks(text: &str) -> Result<Vec<(&str, String)>> {
    let lines: Vec<_> = text.lines().collect();
    let mut blocks = Vec::new();
    let mut index = 0;
    while let Some(line) = lines.get(index) {
        index += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') {
            continue;
        }
        if let Some(value) = trimmed
            .strip_prefix("extends")
            .filter(|rest| rest.starts_with([' ', ':']))
        {
            let value = value.trim_start_matches([' ', ':']).trim();
            if !value.starts_with('[') || value.ends_with(']') {
                blocks.push(("extends", value.trim_matches(['[', ']']).trim().to_owned()));
                continue;
            }
        }
        if let Some((tag, _)) = trimmed
            .split_once('{')
            .filter(|(_, rest)| rest.trim() == "}")
        {
            blocks.push((tag.trim(), String::new()));
            continue;
        }
        let (tag, closing) = if let Some(tag) = trimmed.strip_suffix('{') {
            (tag.trim().trim_end_matches(':'), "}")
        } else if let Some(tag) = trimmed.strip_suffix('[') {
            (tag.trim(), "]")
        } else {
            // Legacy environments may contain scalar settings like color.
            continue;
        };
        let depth = indentation(line);
        let end = lines[index..]
            .iter()
            .position(|line| line.trim() == closing && indentation(line) <= depth)
            .with_context(|| format!("Unclosed Bruno {tag} block on line {index}"))?
            + index;
        blocks.push((tag, outdent(&lines[index..end])));
        index = end + 1;
    }
    Ok(blocks)
}

fn block<'a>(blocks: &'a [(&str, String)], name: &str) -> &'a str {
    blocks
        .iter()
        .find(|(tag, _)| *tag == name)
        .map_or("", |(_, text)| text)
}

fn split_pair(line: &str) -> Option<(&str, &str)> {
    let key_start = line.trim_start_matches(['~', '@']);
    let key_end = if let Some(quoted) = key_start.strip_prefix('"') {
        let mut escaped = false;
        let close = quoted.char_indices().find_map(|(index, ch)| {
            if escaped {
                escaped = false;
                return None;
            }
            escaped = ch == '\\';
            (ch == '"').then_some(index)
        })?;
        line.len() - key_start.len() + close + 2
    } else {
        0
    };
    let colon = line[key_end..].find(':')? + key_end;
    Some((line[..colon].trim_end(), line[colon + 1..].trim_start()))
}

fn annotated_content(value: &str) -> (&str, &str) {
    if let Some((content, mime)) = value.rsplit_once(" @contentType(")
        && let Some(mime) = mime.strip_suffix(')')
    {
        return (content, mime);
    }
    (value, "")
}

fn dictionary(text: &str) -> Vec<Value> {
    let mut result = Vec::new();
    let mut lines = text.lines();
    let mut value_type = None;
    while let Some(line) = lines.next() {
        let line = line.trim_start();
        if line.starts_with("//") || line.starts_with('#') {
            continue;
        }
        if let Some(annotation) = line.strip_prefix('@')
            && let Some((key, arg)) = annotation.split_once('(')
            && !key.contains([':', ' ', '\t'])
        {
            if key == "type" {
                value_type = arg
                    .strip_suffix(')')
                    .map(|arg| arg.trim_matches(['\'', '"']));
            }
            if arg.starts_with("'''") && !arg[3..].contains("'''") {
                for line in lines.by_ref() {
                    if line.contains("'''") {
                        break;
                    }
                }
            }
            continue;
        }
        let Some((key, text)) = split_pair(line) else {
            continue;
        };
        let enabled = !key.starts_with('~');
        let key = key.trim_start_matches(['~', '@']).trim();
        let name = if key.starts_with('"') {
            serde_json::from_str::<String>(key).unwrap_or_else(|_| key.trim_matches('"').into())
        } else {
            key.into()
        };
        let mut value = String::new();
        let mut content_type = "";
        if let Some(text) = text.strip_prefix("'''") {
            let mut multiline = Vec::new();
            let mut pending = text;
            loop {
                if let Some((value, suffix)) = pending.split_once("'''") {
                    if !value.trim().is_empty() {
                        multiline.push(value);
                    }
                    if let Some(mime) = suffix
                        .trim()
                        .strip_prefix("@contentType(")
                        .and_then(|mime| mime.strip_suffix(')'))
                    {
                        content_type = mime;
                    }
                    break;
                }
                if !pending.is_empty() || !multiline.is_empty() {
                    multiline.push(pending);
                }
                let Some(next) = lines.next() else { break };
                pending = next;
            }
            value = outdent(&multiline);
        } else if text == "[" {
            for line in lines.by_ref() {
                if line.trim() == "]" {
                    break;
                }
                if !value.is_empty() {
                    value.push('\n');
                }
                value.push_str(line.trim());
            }
        } else {
            let (content, mime) = annotated_content(text.trim_end());
            value = content.to_owned();
            content_type = mime;
        }
        let mut row = json!({"name": name, "value": value, "enabled": enabled});
        if let Some(value_type) = value_type.take() {
            row["type"] = json!(value_type);
        }
        if !content_type.is_empty() {
            row["contentType"] = json!(content_type);
        }
        result.push(row);
    }
    result
}

fn dict_items(blocks: &[(&str, String)], name: &str) -> Vec<Value> {
    dictionary(block(blocks, name))
}

fn dict_map(text: &str) -> Value {
    Value::Object(
        dictionary(text)
            .into_iter()
            .filter_map(|row| {
                let key = row["name"].as_str()?.to_owned();
                Some((key, row["value"].clone()))
            })
            .collect(),
    )
}

fn bruno_file_paths(value: &Value) -> Option<&str> {
    string(value).strip_prefix("@file(")?.strip_suffix(')')
}

fn read_bru(path: &Path) -> Result<Value> {
    let source = read_text(path)?;
    let blocks =
        blocks(&source).with_context(|| format!("Invalid Bruno file {}", path.display()))?;
    let meta = dict_map(block(&blocks, "meta"));
    let title = name(&meta["name"], stem(path));
    let mut kind = name(&meta["type"], "http");
    let mut request = json!({});
    let mut mode = String::new();
    let mut auth_mode = "";
    for (tag, text) in &blocks {
        if matches!(
            *tag,
            "get"
                | "post"
                | "put"
                | "patch"
                | "delete"
                | "head"
                | "options"
                | "trace"
                | "connect"
                | "http"
                | "grpc"
                | "ws"
        ) {
            let details = dict_map(text);
            request["url"] = details["url"].clone();
            request["method"] = if matches!(*tag, "grpc" | "http" | "ws") {
                details["method"].clone()
            } else {
                json!(*tag)
            };
            request["methodType"] = details["methodType"].clone();
            request["protoPath"] = details["protoPath"].clone();
            mode = data(&details["body"]);
            // Keep the auth mode as a value because the dictionary is temporary.
            request["auth"]["mode"] = details["auth"].clone();
            if matches!(*tag, "grpc" | "ws") {
                kind = tag;
            }
            break;
        }
    }
    let mut params = Vec::new();
    for (tag, param_type) in [
        ("params:query", "query"),
        ("query", "query"),
        ("params:path", "path"),
    ] {
        params.extend(dict_items(&blocks, tag).into_iter().map(|mut row| {
            row["type"] = json!(param_type);
            row
        }));
    }
    request["params"] = json!(params);
    request["headers"] = json!(dict_items(&blocks, "headers"));
    request["metadata"] = json!(dict_items(&blocks, "metadata"));
    request["vars"] = json!({"req": dict_items(&blocks, "vars:pre-request"), "res": dict_items(&blocks, "vars:post-response")});
    request["assertions"] = json!(dict_items(&blocks, "assert"));
    request["tests"] = json!(name(
        &json!(block(&blocks, "tests")),
        block(&blocks, "body:test")
    ));
    request["docs"] = json!(block(&blocks, "docs"));
    for (key, tag) in [
        ("req", "script:pre-request"),
        ("res", "script:post-response"),
        ("beforeCallStart", "script:grpc:before-call-start"),
        ("afterCallEnd", "script:grpc:after-call-end"),
        ("beforeMessageSend", "script:grpc:before-message-send"),
        ("afterMessageReceive", "script:grpc:after-message-receive"),
    ] {
        request["script"][key] = json!(block(&blocks, tag));
    }
    for row in dictionary(block(&blocks, "settings")) {
        if let Some(key) = row["name"].as_str() {
            let value = string(&row["value"]);
            request["settings"][key] = serde_json::from_str(value).unwrap_or(row["value"].clone());
        }
    }
    if let Some((_, text)) = blocks.iter().find(|(tag, _)| *tag == "auth") {
        let auth = dict_map(text);
        if let Some(value) = auth["mode"].as_str() {
            request["auth"]["mode"] = json!(value);
        }
    }
    for (tag, value) in &blocks {
        if let Some(mode) = tag.strip_prefix("auth:").filter(|mode| !mode.contains(':')) {
            request["auth"][mode] = dict_map(value);
            if auth_mode.is_empty() {
                auth_mode = mode;
            }
        }
    }
    if request["auth"]["mode"].is_null() && !auth_mode.is_empty() {
        request["auth"]["mode"] = json!(auth_mode);
    }
    let selected = if mode.is_empty() {
        blocks
            .iter()
            .find_map(|(tag, _)| {
                let mode = tag
                    .strip_prefix("body:")
                    .or_else(|| (*tag == "body").then_some("json"))?;
                (!mode.contains(':') && mode != "test").then_some(mode)
            })
            .unwrap_or("none")
    } else {
        &mode
    };
    let body = match selected {
        "json" | "text" | "xml" | "sparql" => {
            let body = block(&blocks, &format!("body:{selected}"));
            json!({ (selected): if body.is_empty() && selected == "json" { block(&blocks, "body") } else { body } })
        }
        "form-urlencoded" => json!({"formUrlEncoded": dict_items(&blocks, "body:form-urlencoded")}),
        "graphql" => {
            json!({"graphql": {"query": block(&blocks, "body:graphql"), "variables": block(&blocks, "body:graphql:vars")}})
        }
        "multipart-form" => {
            let rows: Vec<_> = dict_items(&blocks, "body:multipart-form")
                .into_iter()
                .map(|mut row| {
                    if let Some(paths) = bruno_file_paths(&row["value"]) {
                        row["value"] = json!(paths.split('|').collect::<Vec<_>>());
                        row["type"] = json!("file");
                    }
                    row
                })
                .collect();
            json!({"multipartForm": rows})
        }
        "file" => {
            let files: Vec<_> = dict_items(&blocks, "body:file").into_iter().filter_map(|row| {
                Some(json!({"filePath": bruno_file_paths(&row["value"])?, "selected": row["enabled"], "contentType": row["contentType"]}))
            }).collect();
            json!({"file": files})
        }
        "grpc" => {
            json!({"grpc": blocks.iter().filter(|(tag, _)| *tag == "body:grpc").map(|(_, text)| dict_map(text)).collect::<Vec<_>>() })
        }
        _ => json!({}),
    };
    request["body"] = body;
    request["body"]["mode"] = json!(selected);
    let examples = blocks.iter().filter(|(tag, _)| *tag == "example").filter_map(|(_, text)| {
        let sections = self::blocks(text).ok()?;
        let response = block(&sections, "response");
        let response_sections = self::blocks(response).ok()?;
        let properties = dict_map(response);
        Some(json!({"name": dict_map(text)["name"], "response": {"status": properties["status"], "headers": dict_items(&response_sections, "headers"), "body": block(&response_sections, "body")}}))
    }).collect::<Vec<_>>();
    let mut result = json!({"type": kind, "name": title, "seq": string(&meta["seq"]).parse::<u64>().ok(), "request": request, "examples": examples, "docs": block(&blocks, "docs")});
    if blocks.iter().any(|(tag, _)| {
        *tag == "vars" || tag.starts_with("vars:secret") || tag.starts_with("vars:externalsecrets")
    }) {
        let mut variables = dict_items(&blocks, "vars");
        variables.extend(block(&blocks, "vars:secret").split([',', '\n']).map(str::trim).filter(|name| !name.is_empty()).map(|name| json!({"name": name.trim_start_matches('~'), "secret": true, "enabled": !name.starts_with('~')})));
        result["variables"] = json!(variables);
        if blocks
            .iter()
            .any(|(tag, _)| tag.starts_with("vars:externalsecrets:"))
        {
            result["externalSecrets"] = json!(true);
        }
        let extends = block(&blocks, "extends").trim();
        if !extends.is_empty() {
            result["extends"] = json!(extends.trim_matches(['"', '\'']));
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bru_directory_preserves_nested_requests_environment_and_inherited_details() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path();
        fs::create_dir(base.join("users"))?;
        fs::create_dir(base.join("environments"))?;
        fs::write(
            base.join("bruno.json"),
            r#"{"name":"Example API","type":"collection","version":"1"}"#,
        )?;
        fs::write(
            base.join("collection.bru"),
            r#"auth {
  mode: bearer
}
auth:bearer {
  token: {{token}}
}
headers {
  X-Shared: collection
}
vars:pre-request {
  version: v1
}
script:pre-request {
  bru.setVar('run', true);
}
"#,
        )?;
        fs::write(
            base.join("users/folder.bru"),
            r#"meta {
  name: User Management
  type: folder
  seq: 1
}
headers {
  x-shared: folder
}
vars:pre-request {
  area: users
}
"#,
        )?;
        fs::write(
            base.join("users/lookup.bru"),
            r#"meta {
  name: Lookup
  type: http
  seq: 1
}
post {
  url: {{host}}/{{version}}/users/:id?filter={{area}}
  body: json
  auth: inherit
}
params:query {
  filter: {{area}}
  ~hidden: 0
}
params:path {
  id: 8
}
headers {
  @description('''
    Not sent initially
  ''')
  ~X-Disabled: false
  "X:Quoted": yes
}
body:json {
  {
    "nested": {
      "ok": true
    }
  }
}
script:post-response {
  if (true) {
    bru.setVar('body', res.body);
  }
}
"#,
        )?;
        fs::write(
            base.join("environments/Dev.bru"),
            "vars {\n  host: https://example.test\n  certificate: '''\n    ONE\n    TWO\n  '''\n}\nvars:secret [\n  token\n]\n",
        )?;
        let imported = read(&base.join("bruno.json"))?;
        let collection = &imported.collections[0];
        let (parent, request) = &collection.requests[0];
        assert_eq!(collection.name, "Example API");
        assert_eq!(collection.variables[0].value, "v1");
        assert_eq!(collection.folders[0].name, "User Management");
        assert_eq!(collection.folders[0].variables[0].value, "users");
        assert_eq!(*parent, collection.folders[0].id);
        assert_eq!(request.name, "Lookup");
        assert_eq!(request.method, "POST");
        assert_eq!(request.path_variables[0].value, "8");
        assert_eq!(request.query[0].value, "{{area}}");
        assert!(!request.query[1].enabled);
        assert_eq!(request.headers[0].value, "folder");
        assert!(!request.headers[1].enabled);
        assert_eq!(request.headers[2].name, "X:Quoted");
        assert_eq!(
            request.authorization,
            Authorization::Bearer {
                token: "{{token}}".into()
            }
        );
        assert_eq!(
            serde_json::from_str::<Value>(&request.body)?,
            json!({"nested":{"ok":true}})
        );
        assert_eq!(request.imported_scripts.len(), 2);
        assert!(request.pre_request_script.is_empty());
        assert!(request.post_response_script.is_empty());
        assert_eq!(imported.environments[0].name, "Dev");
        let vars = &imported.environments[0].variables;
        assert_eq!(vars[0].value, "https://example.test");
        assert_eq!(vars[1].value, "ONE\nTWO");
        assert_eq!(vars[2].name, "token");
        assert!(!vars[2].enabled);
        assert!(
            imported
                .warnings
                .iter()
                .any(|message| message.contains("secret"))
        );
        Ok(())
    }

    #[test]
    fn native_json_export_preserves_graphql_query_authorization_and_response_examples() -> Result<()>
    {
        let root = json!({
            "name": "Example API",
            "version": "1",
            "root": { "request": { "auth": {"mode":"apikey", "apikey":{"key":"key", "value":"{{key}}", "placement":"query"}} } },
            "items": [
                { "type":"http-request", "name":"Lookup", "request": {
                    "url":"https://example.test/graphql?page=2", "method":"POST", "auth":{"mode":"inherit"},
                    "body":{"mode":"graphql", "graphql":{"query":"query { test }", "variables":"{\"x\":1}"}},
                    "docs":"Lookup description",
                    "examples":[{"name":"OK", "response":{"status":200, "headers":[{"name":"Content-Type","value":"application/json"}], "body":"{}"}}]
                }}
            ],
            "environments": [{"name":"Dev","variables":[{"name":"key","value":"abc"}]}]
        });
        let import = parse(&root, Path::new("."))?;
        let request = &import.collections[0].requests[0].1;
        assert_eq!(
            request.url,
            "https://example.test/graphql?page=2&key={{key}}"
        );
        assert_eq!(request.query.len(), 2);
        assert_eq!(request.body, "query { test }");
        assert_eq!(request.graphql.as_ref().unwrap().variables, r#"{"x":1}"#);
        assert_eq!(request.description, "Lookup description");
        assert_eq!(request.response_examples[0].status, Some(200));
        assert_eq!(request.response_examples[0].body, "{}");
        assert_eq!(import.environments[0].variables[0].value, "abc");
        Ok(())
    }

    #[test]
    fn bundled_open_collection_preserves_environment_inheritance_and_file_uploads() -> Result<()> {
        let root = serde_yaml::from_str(
            r#"
opencollection: 1.0.0
info:
  name: Test bundle
bundled: true
request:
  auth:
    type: basic
    username: user
    password: secret
config:
  environments:
    - name: Base
      variables:
        - name: api
          value: https://example.test
    - name: Local
      extends: Base
      variables:
        - name: resource
          value: objects
items:
  - info:
      name: Upload
      type: http
    http:
      url: "{{api}}/{{resource}}"
      method: POST
      body:
        type: multipart-form
        data:
          - name: files
            type: file
            value: [one.txt, two.txt]
          - name: checkbox
            type: text
            value: off
            disabled: true
    runtime:
      scripts:
        - type: after-response
          code: return 0
    examples:
      - name: Created
        response:
          status: 201
          body:
            type: json
            data: '{}'
"#,
        )?;
        let dir = tempfile::tempdir()?;
        let base = dir.path();
        let imported = parse(&root, base)?;
        let request = &imported.collections[0].requests[0].1;
        assert!(matches!(request.authorization, Authorization::Basic { .. }));
        assert_eq!(
            Path::new(&request.multipart[0].pair.value),
            base.join("one.txt")
        );
        assert_eq!(
            Path::new(&request.multipart[1].pair.value),
            base.join("two.txt")
        );
        assert!(!request.multipart[2].pair.enabled);
        assert_eq!(request.response_examples[0].status, Some(201));
        assert_eq!(request.imported_scripts[0].phase, "Post-response");
        assert_eq!(imported.environments[1].variables.len(), 2);
        assert_eq!(imported.environments[1].variables[0].name, "api");
        Ok(())
    }

    #[test]
    fn open_collection_directory_discovers_real_requests_in_order() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path();
        fs::write(
            base.join("opencollection.yml"),
            "opencollection: 1.0.0\ninfo:\n  name: Directory\nbundled: false\n",
        )?;
        fs::write(
            base.join("a.yml"),
            "info:\n  name: Second\n  type: http\n  seq: 2\nhttp:\n  method: GET\n  url: https://example.test/second\n",
        )?;
        fs::write(
            base.join("b.yml"),
            "info:\n  name: First\n  type: grpc\n  seq: 1\ngrpc:\n  url: grpc://localhost:50051\n  method: example.Test/Call\n  message: '{\"one\":true}'\n",
        )?;
        fs::write(base.join("other.yml"), "notes: Not a request\n")?;
        let imported = read(base)?;
        let requests = &imported.collections[0].requests;
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].1.name, "First");
        assert!(requests[0].1.grpc.is_some());
        assert_eq!(requests[0].1.method, "example.Test/Call");
        assert_eq!(requests[1].1.name, "Second");
        Ok(())
    }
}
