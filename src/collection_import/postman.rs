use anyhow::{Context, Result, ensure};
use serde_json::Value;

use crate::{
    request::{
        Authorization, BodyKind, GraphqlOptions, ImportedScript, MultipartField, Pair, Request,
        ResponseExample, merge_path_variables, query_rows, replace_query,
    },
    storage::Collection,
    variables::Variable,
};

use super::{Import, ImportedCollection, ImportedEnvironment, warn};

pub(super) fn parse(root: &Value) -> Result<Import> {
    let mut result = Import::default();
    note_special_variables(root, &mut result.warnings);
    if let Some(scope) = root["_postman_variable_scope"].as_str() {
        ensure!(
            matches!(scope, "environment" | "globals"),
            "Expected a Postman environment or globals export"
        );
        ensure!(
            root["values"].is_array(),
            "Postman export has no values array"
        );
        let name = label(
            &root["name"],
            if scope == "globals" {
                "Postman Globals"
            } else {
                "Postman Environment"
            },
        );
        if scope == "globals" {
            warn(
                &mut result.warnings,
                "Postman Globals were added as an environment to preserve existing global variables.",
            );
        }
        result.environments.push(ImportedEnvironment {
            name,
            variables: variables(&root["values"]),
        });
        return Ok(result);
    }

    let info = &root["info"];
    ensure!(info.is_object(), "Postman collection has no info object");
    if let Some(schema) = info["schema"].as_str() {
        ensure!(
            schema
                .split('/')
                .any(|part| matches!(part, "v2.0.0" | "v2.1.0")),
            "Expected a Postman Collection v2.0 or v2.1 JSON export"
        );
    }
    let items = root["item"]
        .as_array()
        .context("Postman collection has no item array")?;
    let mut collection = ImportedCollection {
        name: label(&info["name"], "Postman Collection"),
        variables: variables(&root["variable"]),
        folders: Vec::new(),
        requests: Vec::new(),
    };
    if !description(&info["description"]).is_empty() {
        warn(
            &mut result.warnings,
            "Postman collection and folder descriptions require separate documentation.",
        );
    }
    let location = collection.name.clone();
    let scripts = scripts(&root["event"], &location, &mut result.warnings);
    note_http_options(root, &mut result.warnings);
    convert_items(
        items,
        Scope {
            id: 0,
            location: &location,
            auth: &root["auth"],
            scripts: &scripts,
        },
        &mut collection,
        &mut result.warnings,
    )?;
    if collection.requests.is_empty() && !scripts.is_empty() {
        warn(
            &mut result.warnings,
            "Postman collection scripts require at least one request in the collection.",
        );
    }
    result.collections.push(collection);
    Ok(result)
}

struct Scope<'a> {
    id: usize,
    location: &'a str,
    auth: &'a Value,
    scripts: &'a [ImportedScript],
}

fn convert_items(
    items: &[Value],
    scope: Scope<'_>,
    collection: &mut ImportedCollection,
    warnings: &mut Vec<String>,
) -> Result<()> {
    for item in items {
        note_http_options(item, warnings);
        if let Some(children) = item["item"].as_array() {
            let id = collection.folders.len() + 1;
            let name = label(&item["name"], "Untitled Folder");
            let location = format!("{} / {name}", scope.location);
            let mut inherited_scripts = scope.scripts.to_vec();
            let folder_scripts = scripts(&item["event"], &location, warnings);
            let has_folder_scripts = !folder_scripts.is_empty();
            inherited_scripts.extend(folder_scripts);
            if !description(&item["description"]).is_empty() {
                warn(
                    warnings,
                    "Postman collection and folder descriptions require separate documentation.",
                );
            }
            collection.folders.push(Collection {
                id,
                name,
                variables: variables(&item["variable"]),
                parent_id: Some(scope.id),
            });
            let requests_before = collection.requests.len();
            convert_items(
                children,
                Scope {
                    id,
                    location: &location,
                    auth: inherited_auth(&item["auth"], scope.auth),
                    scripts: &inherited_scripts,
                },
                collection,
                warnings,
            )?;
            if has_folder_scripts && collection.requests.len() == requests_before {
                warn(
                    warnings,
                    "Postman folder scripts require at least one request in the folder.",
                );
            }
        } else {
            let source = &item["request"];
            ensure!(
                source.is_object() || source.is_string(),
                "Postman collection item has no valid HTTP request or folder"
            );
            let url = if source.is_string() {
                source
            } else {
                &source["url"]
            };
            let name = label(&item["name"], "Untitled Request");
            let location = format!("{} / {name}", scope.location);
            let (url, query, path_variables) = convert_url(url);
            let method = label(&source["method"], "GET");
            reqwest::Method::from_bytes(method.as_bytes())
                .context("Invalid Postman HTTP method")?;
            note_http_options(source, warnings);
            let mut request = Request {
                name,
                method,
                url,
                headers: headers(&source["header"]),
                query,
                path_variables,
                description: description(
                    source
                        .get("description")
                        .filter(|value| !value.is_null())
                        .unwrap_or(&item["description"]),
                ),
                response_examples: examples(&item["response"], warnings),
                imported_scripts: scope.scripts.to_vec(),
                ..Request::default()
            };
            if rows(&item["variable"]).next().is_some() {
                warn(
                    warnings,
                    "Postman request-local variables require a request variable scope.",
                );
            }
            request
                .imported_scripts
                .extend(scripts(&item["event"], &location, warnings));
            convert_body(&mut request, &source["body"], warnings);
            apply_auth(
                &mut request,
                inherited_auth(&source["auth"], scope.auth),
                warnings,
            );
            collection.requests.push((scope.id, request));
        }
    }
    Ok(())
}

fn label(value: &Value, fallback: &str) -> String {
    value
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(fallback)
        .into()
}

fn text(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Null => String::new(),
        value => value.to_string(),
    }
}

fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn enabled(row: &Value) -> bool {
    row["disabled"] != true && row["enabled"] != false
}

fn pair(row: &Value) -> Pair {
    Pair {
        name: text(&row["key"]),
        value: text(&row["value"]),
        enabled: enabled(row),
    }
}

fn variables(value: &Value) -> Vec<Variable> {
    rows(value)
        .filter_map(|row| {
            let name = ["key", "id", "name"]
                .into_iter()
                .find_map(|field| row[field].as_str().filter(|name| !name.trim().is_empty()))?;
            Some(Variable {
                name: name.into(),
                value: text(&row["value"]),
                enabled: enabled(row),
            })
        })
        .collect()
}

fn header_line(line: &str) -> Option<Pair> {
    let (name, value) = line.split_once(':')?;
    Some(Pair {
        name: name.trim().into(),
        value: value.trim().into(),
        enabled: true,
    })
}

fn headers(value: &Value) -> Vec<Pair> {
    if let Some(raw) = value.as_str() {
        return raw.lines().filter_map(header_line).collect();
    }
    rows(value)
        .filter_map(|header| match header {
            Value::String(line) => header_line(line),
            Value::Object(_) => Some(pair(header)),
            _ => None,
        })
        .collect()
}

fn description(value: &Value) -> String {
    value
        .as_str()
        .or_else(|| value["content"].as_str())
        .unwrap_or_default()
        .into()
}

fn examples(value: &Value, warnings: &mut Vec<String>) -> Vec<ResponseExample> {
    rows(value)
        .map(|example| {
            if !example["originalRequest"].is_null() {
                warn(warnings, "Postman response examples retain the response. Their separate original requests need manual migration.");
            }
            ResponseExample {
                name: label(&example["name"], "Response"),
                status: example["code"].as_u64().and_then(|code| u16::try_from(code).ok()),
                headers: headers(&example["header"]),
                body: text(&example["body"]),
            }
        })
        .collect()
}

fn scripts(value: &Value, location: &str, warnings: &mut Vec<String>) -> Vec<ImportedScript> {
    rows(value)
        .filter_map(|event| {
            let script = &event["script"];
            let executable = &script["exec"];
            let source = match executable {
                Value::String(source) => source.clone(),
                Value::Array(lines) => lines.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"),
                _ => String::new(),
            };
            if !script["src"].is_null() {
                warn(warnings, "External Postman script sources require manual migration.");
            }
            if source.is_empty() {
                return None;
            }
            let phase = match event["listen"].as_str() {
                Some("prerequest") => "Pre-request",
                Some("test") => "Post-response",
                Some(phase) => phase,
                None => "Script",
            };
            let phase = if enabled(event) { phase.into() } else { format!("{phase} (disabled in Postman)") };
            warn(warnings, "Postman scripts are available in Imported details. Review them before enabling execution.");
            Some(ImportedScript { location: location.into(), phase, source })
        })
        .collect()
}

fn note_http_options(value: &Value, warnings: &mut Vec<String>) {
    if value["protocolProfileBehavior"]
        .as_object()
        .is_some_and(|options| !options.is_empty())
        || !value["proxy"].is_null()
        || !value["certificate"].is_null()
    {
        warn(
            warnings,
            "Postman request settings such as redirects, proxies, and certificates need manual configuration.",
        );
    }
}

fn note_special_variables(root: &Value, warnings: &mut Vec<String>) {
    fn scan(value: &Value, dynamic: &mut bool, vault: &mut bool) {
        if *dynamic && *vault {
            return;
        }
        match value {
            Value::String(value) => {
                for part in value.split("{{").skip(1) {
                    if let Some((name, _)) = part.split_once("}}") {
                        *dynamic |= name.trim().starts_with('$');
                        *vault |= name.trim().starts_with("vault:");
                    }
                }
            }
            Value::Array(values) => values.iter().for_each(|value| scan(value, dynamic, vault)),
            Value::Object(values) => values
                .values()
                .for_each(|value| scan(value, dynamic, vault)),
            _ => {}
        }
    }

    let (mut dynamic, mut vault) = (false, false);
    scan(root, &mut dynamic, &mut vault);
    if dynamic {
        warn(
            warnings,
            "Postman dynamic variables such as {{$guid}} require replacement before sending.",
        );
    }
    if vault {
        warn(
            warnings,
            "Supply the values for Postman Vault references in Prestman before sending.",
        );
    }
}

fn convert_url(value: &Value) -> (String, Vec<Pair>, Vec<Pair>) {
    let raw = value
        .as_str()
        .or_else(|| value["raw"].as_str())
        .filter(|raw| !raw.is_empty());
    let mut url = raw
        .map(str::to_owned)
        .unwrap_or_else(|| assemble_url(value));
    let address = url.split(['?', '#']).next().unwrap_or_default();
    if !address.contains("://")
        && !address.starts_with("{{")
        && !address.starts_with('/')
        && !address.is_empty()
    {
        url.insert_str(0, "http://");
    }
    let original_query = query_rows(&url);
    let query = if value["query"].is_array() {
        let query = rows(&value["query"])
            .map(|row| {
                let mut row = pair(row);
                row.name = decode_query_component(&row.name);
                row.value = decode_query_component(&row.value);
                row
            })
            .collect::<Vec<_>>();
        if !query
            .iter()
            .filter(|row| row.enabled && !row.is_blank())
            .eq(&original_query)
        {
            url = replace_query(&url, &query);
        }
        query
    } else {
        original_query
    };
    let path_variables = variables(&value["variable"])
        .into_iter()
        .map(|row| Pair {
            name: row.name,
            value: row.value,
            enabled: row.enabled,
        })
        .collect::<Vec<_>>();
    if !path_variables.is_empty() {
        url = normalize_path_suffixes(&url, &path_variables);
    }
    let supplied_count = path_variables.len();
    let mut path_variables = merge_path_variables(&url, &path_variables);
    for row in &mut path_variables[supplied_count..] {
        row.enabled = false;
    }
    (url, query, path_variables)
}

fn decode_query_component(value: &str) -> String {
    percent_encoding::percent_decode_str(&value.replace('+', " "))
        .decode_utf8_lossy()
        .into_owned()
}

fn assemble_url(value: &Value) -> String {
    let host = string_or_parts(&value["host"], ".");
    let mut url = String::new();
    if let Some(protocol) = value["protocol"]
        .as_str()
        .filter(|protocol| !protocol.is_empty())
    {
        url.push_str(protocol);
        url.push_str("://");
    } else if !host.is_empty() && !host.starts_with("{{") {
        url.push_str("http://");
    }
    url.push_str(&host);
    if let Some(port) = value["port"].as_str().filter(|port| !port.is_empty()) {
        url.push(':');
        url.push_str(port);
    }
    let path = &value["path"];
    let path_text = string_or_parts(path, "/");
    if !path_text.starts_with('/')
        && (!path_text.is_empty() || path.as_array().is_some_and(|parts| !parts.is_empty()))
    {
        url.push('/');
    }
    url.push_str(&path_text);
    if let Some(hash) = value["hash"].as_str() {
        url.push('#');
        url.push_str(hash.strip_prefix('#').unwrap_or(hash));
    }
    url
}

fn string_or_parts(value: &Value, separator: &str) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part.as_str().or_else(|| part["value"].as_str()))
            .collect::<Vec<_>>()
            .join(separator),
        _ => String::new(),
    }
}

fn normalize_path_suffixes(url: &str, variables: &[Pair]) -> String {
    let range = crate::request::path_range(url);
    let path = url[range.clone()]
        .split('/')
        .map(|segment| {
            let Some((name, suffix)) = segment
                .strip_prefix(':')
                .and_then(|segment| segment.split_once('.'))
            else {
                return segment.to_owned();
            };
            if variables.iter().any(|row| row.name == name) {
                format!("{{{name}}}.{suffix}")
            } else {
                segment.into()
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    format!("{}{}{}", &url[..range.start], path, &url[range.end..])
}

fn convert_body(request: &mut Request, source: &Value, warnings: &mut Vec<String>) {
    let body_enabled = enabled(source);
    let kind = match source["mode"].as_str() {
        Some("raw") => {
            request.body = text(&source["raw"]);
            raw_kind(
                request,
                source["options"]["raw"]["language"].as_str(),
                body_enabled,
            )
        }
        Some("urlencoded") => {
            request.urlencoded = rows(&source["urlencoded"]).map(pair).collect();
            BodyKind::UrlEncoded
        }
        Some("formdata") => {
            request.multipart = rows(&source["formdata"])
                .flat_map(|row| multipart(row, warnings))
                .collect();
            BodyKind::Multipart
        }
        Some("file") => {
            request.body_file = text(&source["file"]["src"]);
            request.body = text(&source["file"]["content"]);
            warn(
                warnings,
                "Postman binary bodies use file references. Choose the file again if the imported path is unavailable.",
            );
            if !request.body.is_empty() {
                warn(
                    warnings,
                    "Embedded Postman binary content is stored as text. Save it to a file to send as a binary body.",
                );
            }
            BodyKind::BinaryFile
        }
        Some("graphql") => {
            let graphql = &source["graphql"];
            request.body = text(&graphql["query"]);
            request.body_graphql = GraphqlOptions {
                variables: text(&graphql["variables"]),
                operation_name: text(&graphql["operationName"]),
            };
            BodyKind::Graphql
        }
        None | Some("") => BodyKind::NoBody,
        Some(_) => {
            warn(
                warnings,
                "An unsupported Postman body mode requires manual migration.",
            );
            BodyKind::NoBody
        }
    };
    request.body_kind = Some(if body_enabled { kind } else { BodyKind::NoBody });
    if !body_enabled && kind != BodyKind::NoBody {
        warn(
            warnings,
            "Disabled Postman bodies were imported with the No Body mode selected.",
        );
    }
}

fn raw_kind(request: &mut Request, language: Option<&str>, body_enabled: bool) -> BodyKind {
    let content_type = request
        .headers
        .iter()
        .rev()
        .find(|row| row.enabled && row.name.eq_ignore_ascii_case("content-type"));
    let mime = content_type.map(|row| {
        row.value
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
    });
    match mime.as_deref() {
        Some(mime)
            if mime.ends_with("/json") || mime.ends_with("+json") || mime.ends_with("/jsonc") =>
        {
            BodyKind::Json
        }
        Some(mime) if mime.ends_with("/xml") || mime.ends_with("+xml") => BodyKind::Xml,
        Some(_) => BodyKind::Other,
        None => match language {
            Some("json") => BodyKind::Json,
            Some("xml") => BodyKind::Xml,
            Some("html" | "javascript") if body_enabled => {
                request.headers.push(Pair {
                    name: "Content-Type".into(),
                    value: if language == Some("html") {
                        "text/html"
                    } else {
                        "application/javascript"
                    }
                    .into(),
                    enabled: true,
                });
                BodyKind::Other
            }
            _ => BodyKind::Other,
        },
    }
}

fn multipart(row: &Value, warnings: &mut Vec<String>) -> Vec<MultipartField> {
    if !row["contentType"].is_null() {
        warn(
            warnings,
            "Postman multipart fields with custom content types need manual migration.",
        );
    }
    let pair = pair(row);
    if row["type"] != "file" {
        return vec![MultipartField { pair, file: false }];
    }
    warn(
        warnings,
        "Postman multipart bodies use file references. Choose the files again if the imported paths are unavailable.",
    );
    let source = &row["src"];
    let paths = match source {
        Value::String(path) => vec![path.clone()],
        Value::Array(paths) if !paths.is_empty() => paths.iter().map(text).collect(),
        _ => vec![pair.value.clone()],
    };
    paths
        .into_iter()
        .map(|value| MultipartField {
            pair: Pair {
                value,
                ..pair.clone()
            },
            file: true,
        })
        .collect()
}

fn inherited_auth<'a>(auth: &'a Value, inherited: &'a Value) -> &'a Value {
    if auth.is_null() || auth["type"] == "inherit" {
        inherited
    } else {
        auth
    }
}

fn auth_field(payload: &Value, name: &str) -> String {
    if payload.is_object() {
        return text(&payload[name]);
    }
    rows(payload)
        .find(|row| row["key"] == name)
        .map(|row| text(&row["value"]))
        .unwrap_or_default()
}

fn apply_auth(request: &mut Request, auth: &Value, warnings: &mut Vec<String>) {
    let Some(kind) = auth["type"].as_str() else {
        return;
    };
    let payload = &auth[kind];
    let field = |name| auth_field(payload, name);
    match kind {
        "noauth" | "inherit" => {}
        "basic" => {
            request.authorization = Authorization::Basic {
                username: field("username"),
                password: field("password"),
            }
        }
        "bearer" => {
            request.authorization = Authorization::Bearer {
                token: field("token"),
            }
        }
        "apikey" => {
            let pair = Pair {
                name: field("key"),
                value: field("value"),
                enabled: true,
            };
            let placement = field("in");
            if pair.name.is_empty() {
                warn(
                    warnings,
                    "A Postman API key has no parameter name and needs manual configuration.",
                );
            } else if placement == "query" {
                request
                    .query
                    .retain(|row| !row.enabled || row.name != pair.name);
                request.query.push(pair);
                request.url = replace_query(&request.url, &request.query);
            } else if placement.is_empty() || placement == "header" {
                request
                    .headers
                    .retain(|row| !row.enabled || !row.name.eq_ignore_ascii_case(&pair.name));
                request.headers.push(pair);
            } else {
                warn(
                    warnings,
                    "A Postman API key uses an unsupported placement and needs manual configuration.",
                );
            }
        }
        "oauth2" => warn(
            warnings,
            "Postman OAuth 2.0 settings need manual configuration.",
        ),
        "oauth1" => warn(
            warnings,
            "Postman OAuth 1.0 settings need manual configuration.",
        ),
        "awsv4" => warn(
            warnings,
            "Postman AWS Signature v4 settings need manual configuration.",
        ),
        "digest" => warn(
            warnings,
            "Postman Digest authentication settings need manual configuration.",
        ),
        "ntlm" => warn(warnings, "Postman NTLM settings need manual configuration."),
        _ => warn(
            warnings,
            "A Postman authorization type needs manual configuration.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preserves_request_details_and_scopes_without_arming_scripts() -> Result<()> {
        let imported = parse(&json!({
            "info": {
                "name": "Customers",
                "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"
            },
            "variable": [
                {"key":"base","value":"https://example.test"},
                {"key":"writeToken","value":"placeholder","disabled":true}
            ],
            "auth": {"type":"bearer","bearer":[{"key":"token","value":"{{writeToken}}"}]},
            "event": [{"listen":"prerequest","script":{"exec":["const x = 1;", "console.log(x);"]}}],
            "item": [{
                "name":"v1",
                "item": [{
                    "name":"customers",
                    "variable":[{"id":"size","value":12}],
                    "event": [{"listen":"test","script":{"exec":"pm.response.to.have.status(201);"}}],
                    "item": [{
                        "name":"Create",
                        "request": {
                            "method":"POST",
                            "url":{
                                "raw":"{{base}}/v1/:id.json?q=first&q={{size}}&skip=off&literal=%2B#ref",
                                "query":[{"key":"q","value":"first"},{"key":"q","value":"{{size}}"},{"key":"skip","value":"off","disabled":true},{"key":"literal","value":"%2B"}],
                                "variable":[{"key":"id","value":"new customer"}]
                            },
                            "header":[{"key":"X-Test","value":"off","disabled":true}],
                            "body":{"mode":"raw","raw":"{\"name\":\"New Customer\"}","options":{"raw":{"language":"json"}}},
                            "description":{"content":"Creates a customer."}
                        },
                        "event":[{"listen":"test","disabled":true,"script":{"exec":"console.log('example');"}}],
                        "response":[{
                            "name":"Created",
                            "code":201,
                            "header":[{"key":"Content-Type","value":"application/json"}],
                            "body":"{\"id\":12}"
                        }]
                    },{
                        "name":"Public",
                        "request":{"auth":{"type":"noauth"},"url":"{{base}}/status"}
                    }]
                }]
            }]
        }))?;
        let collection = &imported.collections[0];
        assert_eq!(collection.name, "Customers");
        assert!(!collection.variables[1].enabled);
        assert_eq!(collection.folders[0].parent_id, Some(0));
        assert_eq!(collection.folders[1].parent_id, Some(1));
        assert_eq!(collection.folders[1].variables[0].value, "12");
        let (parent, request) = &collection.requests[0];
        assert_eq!(*parent, 2);
        assert_eq!(
            request.url,
            "{{base}}/v1/{id}.json?q=first&q={{size}}&literal=%2B#ref"
        );
        assert_eq!(request.path_variables[0].value, "new customer");
        assert_eq!(request.query[3].value, "+");
        assert!(!request.query[2].enabled);
        assert!(!request.headers[0].enabled);
        assert_eq!(request.body_kind, Some(BodyKind::Json));
        assert_eq!(request.description, "Creates a customer.");
        assert_eq!(request.response_examples[0].status, Some(201));
        assert_eq!(request.response_examples[0].body, "{\"id\":12}");
        assert_eq!(
            request.authorization,
            Authorization::Bearer {
                token: "{{writeToken}}".into()
            }
        );
        assert_eq!(request.imported_scripts.len(), 3);
        assert_eq!(
            request.imported_scripts[1].location,
            "Customers / v1 / customers"
        );
        assert_eq!(
            request.imported_scripts[2].phase,
            "Post-response (disabled in Postman)"
        );
        assert!(request.pre_request_script.is_empty());
        assert!(request.post_response_script.is_empty());
        assert_eq!(collection.requests[1].1.authorization, Authorization::None);
        let variables = [
            collection.variables.as_slice(),
            collection.folders[1].variables.as_slice(),
            &[Variable {
                name: "writeToken".into(),
                value: "token".into(),
                enabled: true,
            }],
        ]
        .concat();
        let outgoing = crate::variables::resolve_request(request, &[], &variables)?;
        assert_eq!(
            outgoing.url,
            "https://example.test/v1/new%20customer.json?q=first&q=12&literal=%2B#ref"
        );
        assert_eq!(
            outgoing.authorization,
            Authorization::Bearer {
                token: "token".into()
            }
        );
        assert!(outgoing.headers.is_empty());
        Ok(())
    }

    #[test]
    fn imports_v20_auth_and_each_non_raw_body_kind() -> Result<()> {
        let imported = parse(&json!({
            "info": {
                "name": "v2",
                "schema":"https://schema.getpostman.com/json/collection/v2.0.0/collection.json"
            },
            "auth": {"type":"basic","basic":{"username":"{{username}}","password":"{{password}}"}},
            "item":[
                {"name":"Files","request":{
                    "method":"POST","url": "https://example.test/files",
                    "header": "X-Mode: testing\nX-Mode: second",
                    "body": {"mode":"formdata","formdata":[
                        {"key":"file","type":"file","src":["left.txt","right.txt"]},
                        {"key":"name","value":"a file","disabled":true}
                    ]}
                }},
                {"name":"GraphQL","request":{
                    "method":"POST",
                    "url":{"protocol":"https","host":["example","test"],"port":"9000","path":["graphql"],"hash":"note"},
                    "auth":{"type":"apikey","apikey":{"key":"api_key","value":"{{apiKey}}","in":"query"}},
                    "body":{"mode":"graphql","graphql":{"query":"query A { items }","variables":{"limit":5},"operationName":"A"}}
                }},
                {"name":"Form","request":{
                    "method":"POST","url":"example.test/form",
                    "body":{"mode":"urlencoded","disabled":true,"urlencoded":[{"key":"name","value":"My Name"}]}
                }},
                {"name":"Binary","request":{
                    "method":"POST","url":"https://example.test/bin",
                    "body":{"mode":"file","file":{"src":"payload.bin"}}
                }},
                {"name":"Simple","request":"https://example.test/flag?test"}
            ]
        }))?;
        let requests = &imported.collections[0].requests;
        assert_eq!(requests[0].1.headers.len(), 2);
        assert_eq!(
            requests[0].1.authorization,
            Authorization::Basic {
                username: "{{username}}".into(),
                password: "{{password}}".into()
            }
        );
        assert_eq!(requests[0].1.multipart[1].pair.value, "right.txt");
        assert!(requests[0].1.multipart[1].file);
        assert!(!requests[0].1.multipart[2].pair.enabled);
        assert_eq!(requests[1].1.body_kind, Some(BodyKind::Graphql));
        assert_eq!(
            requests[1].1.url,
            "https://example.test:9000/graphql?api_key={{apiKey}}#note"
        );
        assert_eq!(requests[1].1.body_graphql.variables, "{\"limit\":5}");
        assert_eq!(requests[2].1.url, "http://example.test/form");
        assert_eq!(requests[2].1.body_kind, Some(BodyKind::NoBody));
        assert_eq!(requests[2].1.urlencoded[0].value, "My Name");
        assert_eq!(requests[3].1.body_file, "payload.bin");
        assert_eq!(requests[4].1.method, "GET");
        assert_eq!(requests[4].1.url, "https://example.test/flag?test");
        assert!(
            imported
                .warnings
                .iter()
                .any(|message| message.contains("file references"))
        );
        Ok(())
    }

    #[test]
    fn imports_exported_variables_in_a_separate_environment() -> Result<()> {
        let imported = parse(&json!({
            "name":"Staging",
            "_postman_variable_scope":"environment",
            "values":[{"key":"port","value":8080,"enabled":true},{"key":"host","value":"example.test","enabled":false}]
        }))?;
        assert!(imported.collections.is_empty());
        assert_eq!(imported.environments[0].name, "Staging");
        assert_eq!(imported.environments[0].variables[0].value, "8080");
        assert!(!imported.environments[0].variables[1].enabled);
        Ok(())
    }
}
