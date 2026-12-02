use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use reqwest::{
    ClientBuilder, Method, RequestBuilder, Url,
    header::{
        ACCEPT, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue,
    },
    multipart::Form,
};
use tokio::runtime::{Builder, Runtime};
use tokio_util::sync::CancellationToken;

use crate::request::{Authorization, BodyKind, Pair, Request};

#[derive(Clone)]
pub struct Response {
    pub status: u16,
    pub reason: &'static str,
    pub elapsed: Duration,
    pub body_bytes: usize,
    pub is_json: bool,
    pub is_html: bool,
    pub body: Arc<str>,
    pub raw_body: Arc<str>,
    pub headers: String,
    pub trailers: String,
    pub grpc_server_streaming: Option<bool>,
}

#[derive(Clone)]
pub struct Client {
    inner: reqwest::Client,
    runtime: Arc<Runtime>,
    cancel: CancellationToken,
}

impl Client {
    pub(crate) fn from_builder(builder: ClientBuilder) -> Result<Self> {
        Ok(Self {
            inner: builder
                .build()
                .context("Could not initialize the HTTP client")?,
            runtime: Arc::new(
                Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .context("Could not initialize the HTTP runtime")?,
            ),
            cancel: CancellationToken::new(),
        })
    }

    pub fn cancellable(&self) -> Self {
        Self {
            cancel: self.cancel.child_token(),
            ..self.clone()
        }
    }

    pub fn cancellation(&self) -> &CancellationToken {
        &self.cancel
    }
}

pub fn client() -> Result<Client> {
    Client::from_builder(
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("Prestman/", env!("CARGO_PKG_VERSION"))),
    )
}

pub fn send(client: &Client, request: Request) -> Result<Response> {
    send_with_timeout(client, request, Duration::from_secs(30))
}

pub fn send_with_timeout(client: &Client, request: Request, timeout: Duration) -> Result<Response> {
    send_observed(client, request, timeout, |_| {})
}

pub(crate) fn send_observed(
    client: &Client,
    request: Request,
    timeout: Duration,
    observe: impl FnOnce(&reqwest::Request),
) -> Result<Response> {
    client.runtime.block_on(async {
        tokio::select! {
            biased;
            _ = client.cancel.cancelled() => bail!("Request cancelled"),
            response = send_async(&client.inner, request, timeout, observe) => response,
        }
    })
}

async fn send_async(
    client: &reqwest::Client,
    request: Request,
    timeout: Duration,
    observe: impl FnOnce(&reqwest::Request),
) -> Result<Response> {
    let outgoing = build_request(client, request)
        .await?
        .timeout(timeout)
        .build()
        .context("Could not send the request")?;
    observe(&outgoing);
    let started = Instant::now();
    let incoming = client
        .execute(outgoing)
        .await
        .context("Could not send the request")?;
    let status = incoming.status();
    let content_type = incoming
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let declares_json = mime.ends_with("/json") || mime.ends_with("+json");
    let is_html = matches!(mime.as_str(), "text/html" | "application/xhtml+xml");
    let headers = incoming
        .headers()
        .iter()
        .map(|(name, value)| format!("{name}: {}", String::from_utf8_lossy(value.as_bytes())))
        .collect::<Vec<_>>()
        .join("\n");

    let bytes = incoming
        .bytes()
        .await
        .context("Could not read the response body")?;
    let elapsed = started.elapsed();
    let body_bytes = bytes.len();
    let starts_with_json = matches!(
        bytes.iter().find(|byte| !byte.is_ascii_whitespace()),
        Some(b'{' | b'[')
    );
    let pretty_json = if declares_json || starts_with_json {
        serde_json::from_slice::<serde_json::Value>(&bytes)
            .and_then(|json| serde_json::to_string_pretty(&json))
            .ok()
    } else {
        None
    };
    let is_json = declares_json || pretty_json.is_some();
    let raw_body: Arc<str> = if is_html {
        let content_type = content_type.parse::<mime::Mime>().ok();
        let encoding = content_type
            .as_ref()
            .and_then(|mime| mime.get_param("charset"))
            .and_then(|charset| encoding_rs::Encoding::for_label(charset.as_str().as_bytes()))
            .unwrap_or(encoding_rs::UTF_8);
        encoding.decode(&bytes).0.into()
    } else {
        String::from_utf8_lossy(&bytes).into()
    };
    let body = pretty_json
        .map(Arc::from)
        .unwrap_or_else(|| raw_body.clone());
    Ok(Response {
        status: status.as_u16(),
        reason: status.canonical_reason().unwrap_or_default(),
        elapsed,
        body_bytes,
        is_json,
        is_html,
        body,
        raw_body,
        headers,
        trailers: String::new(),
        grpc_server_streaming: None,
    })
}

async fn build_request(client: &reqwest::Client, request: Request) -> Result<RequestBuilder> {
    let url = Url::parse(request.url.trim()).context("Enter an absolute HTTP or HTTPS URL")?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        bail!("Enter an absolute HTTP or HTTPS URL");
    }
    let method = if request.graphql.is_some() {
        Method::POST
    } else {
        Method::from_bytes(request.method.as_bytes()).context("Invalid HTTP method")?
    };
    let mut headers = parse_headers(&request.headers, !request.authorization.is_none())?;
    let graphql = request.graphql_options();
    if graphql.is_some() {
        headers
            .entry(CONTENT_TYPE)
            .or_insert(HeaderValue::from_static("application/json"));
        headers.entry(ACCEPT).or_insert(HeaderValue::from_static(
            "application/graphql-response+json, application/json",
        ));
    } else if request.body_kind == Some(BodyKind::Multipart) {
        headers.remove(CONTENT_TYPE);
        headers.remove(CONTENT_LENGTH);
    } else if let Some(content_type) = request.body_kind.and_then(BodyKind::content_type) {
        headers
            .entry(CONTENT_TYPE)
            .or_insert(HeaderValue::from_static(content_type));
    }
    if matches!(
        request.body_kind,
        Some(BodyKind::BinaryFile | BodyKind::NoBody)
    ) {
        headers.remove(CONTENT_LENGTH);
    }
    let mut outgoing = client.request(method, url).headers(headers);
    outgoing = match &request.authorization {
        Authorization::None => outgoing,
        Authorization::Bearer { token } => {
            let token = token.trim();
            if token.is_empty() {
                bail!("Enter a Bearer token");
            }
            outgoing.bearer_auth(token)
        }
        Authorization::Basic { username, password } => {
            if username.contains(':') {
                bail!("A Basic Auth username cannot contain a colon");
            }
            outgoing.basic_auth(username, Some(password))
        }
    };
    if let Some(options) = graphql {
        return Ok(outgoing.body(crate::graphql::payload(&request.body, options)?));
    }
    outgoing = match request.body_kind {
        Some(BodyKind::UrlEncoded) => {
            let body = form_urlencoded::Serializer::new(String::new())
                .extend_pairs(
                    request
                        .urlencoded
                        .iter()
                        .filter(|pair| pair.enabled && !pair.is_blank())
                        .map(|pair| (&pair.name, &pair.value)),
                )
                .finish();
            outgoing.body(body)
        }
        Some(BodyKind::Multipart) => {
            let mut form = Form::new();
            for field in request.multipart {
                let Pair {
                    name,
                    value,
                    enabled,
                } = field.pair;
                if !enabled || (name.is_empty() && value.is_empty()) {
                    continue;
                }
                form = if field.file {
                    ensure!(
                        !value.is_empty(),
                        "Choose a file for multipart field {name:?}"
                    );
                    upload_size(&value).await?;
                    form.file(name, &value)
                        .await
                        .with_context(|| format!("Could not open upload file {value:?}"))?
                } else {
                    form.text(name, value)
                };
            }
            outgoing.multipart(form)
        }
        Some(BodyKind::BinaryFile) => {
            let path = &request.body_file;
            ensure!(!path.is_empty(), "Choose a file for the request body");
            let size = upload_size(path).await?;
            let file = tokio::fs::File::open(path)
                .await
                .with_context(|| format!("Could not open upload file {path:?}"))?;
            outgoing.header(CONTENT_LENGTH, size).body(file)
        }
        Some(BodyKind::NoBody) => outgoing,
        _ if !request.body.is_empty() => outgoing.body(request.prepare_text_body()?),
        _ => outgoing,
    };
    Ok(outgoing)
}

async fn upload_size(path: &str) -> Result<u64> {
    let metadata = tokio::fs::metadata(path)
        .await
        .with_context(|| format!("Could not read upload file {path:?}"))?;
    ensure!(
        metadata.is_file(),
        "Upload path {path:?} must be a regular file"
    );
    Ok(metadata.len())
}

fn parse_headers(rows: &[Pair], replaces_authorization: bool) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    for (index, row) in rows.iter().enumerate() {
        if !row.enabled || row.is_blank() {
            continue;
        }
        let number = index + 1;
        let name = HeaderName::from_bytes(row.name.trim().as_bytes())
            .with_context(|| format!("Invalid header name in row {number}"))?;
        if replaces_authorization && name == AUTHORIZATION {
            continue;
        }
        let value = HeaderValue::from_bytes(row.value.trim().as_bytes())
            .with_context(|| format!("Invalid header value in row {number}"))?;
        headers.append(name, value);
    }
    Ok(headers)
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, ErrorKind, Read, Write},
        net::TcpListener,
        sync::mpsc,
        thread,
    };

    use super::*;
    use crate::{
        request::{GraphqlOptions, MultipartField},
        variables::{Variable, resolve_request},
    };

    #[tokio::test]
    async fn typed_bodies_preserve_the_http_method_and_resolve_only_the_active_payload()
    -> Result<()> {
        let client = reqwest::Client::new();
        let draft = Request {
            url: "https://example.test".into(),
            method: "PATCH".into(),
            headers: Vec::new(),
            urlencoded: vec![
                Pair {
                    name: "tag".into(),
                    value: "{{value}}".into(),
                    ..Pair::default()
                },
                Pair {
                    name: "tag".into(),
                    value: "café".into(),
                    ..Pair::default()
                },
                Pair {
                    name: "skip".into(),
                    value: "{{undefined}}".into(),
                    enabled: false,
                },
            ],
            body_graphql: GraphqlOptions {
                variables: r#"{"name":"{{value}}"}"#.into(),
                operation_name: "Get".into(),
            },
            ..Request::default()
        };
        let variables = [Variable {
            name: "value".into(),
            value: "a & b+".into(),
            enabled: true,
        }];
        for (kind, body, expected) in [
            (
                BodyKind::UrlEncoded,
                "{{unused}}",
                Some("tag=a+%26+b%2B&tag=caf%C3%A9"),
            ),
            (
                BodyKind::Xml,
                "<x><!-- keep --></x>",
                Some("<x><!-- keep --></x>"),
            ),
            (
                BodyKind::Json,
                "{/* {{unused}} */\"x\":1}",
                Some("{\"x\":1}"),
            ),
            (
                BodyKind::Other,
                "/* Keep as text */ {",
                Some("/* Keep as text */ {"),
            ),
            (BodyKind::NoBody, "{{unused}}", None),
        ] {
            let request = Request {
                body_kind: Some(kind),
                body: body.into(),
                ..draft.clone()
            };
            let restored: Request = serde_json::from_slice(&serde_json::to_vec(&request)?)?;
            assert_eq!(restored, request);
            let resolved = resolve_request(&restored, &[], &variables)?;
            let outgoing = build_request(&client, resolved).await?.build()?;
            assert_eq!(outgoing.method(), Method::PATCH);
            assert_eq!(
                outgoing
                    .headers()
                    .get(CONTENT_TYPE)
                    .map(|value| value.to_str().unwrap()),
                kind.content_type(),
            );
            let actual = outgoing
                .body()
                .map(|body| std::str::from_utf8(body.as_bytes().unwrap()))
                .transpose()?;
            if kind == BodyKind::Json {
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(actual.unwrap())?,
                    serde_json::from_str::<serde_json::Value>(expected.unwrap())?,
                );
            } else {
                assert_eq!(actual, expected);
            }
        }

        let request = Request {
            body_kind: Some(BodyKind::Graphql),
            body: "query Get { __typename }".into(),
            ..draft
        };
        let outgoing = build_request(&client, resolve_request(&request, &[], &variables)?)
            .await?
            .build()?;
        assert_eq!(outgoing.method(), Method::PATCH);
        assert_eq!(outgoing.headers()[CONTENT_TYPE], "application/json");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(
                outgoing.body().unwrap().as_bytes().unwrap()
            )?,
            serde_json::json!({
                "query": "query Get { __typename }",
                "operationName": "Get",
                "variables": {"name": "a & b+"}
            }),
        );
        Ok(())
    }

    #[test]
    fn file_bodies_stream_binary_bytes_and_set_a_matching_multipart_boundary() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("example.bin");
        let file = b"\x00\xff\x80\r\n";
        std::fs::write(&path, file)?;
        let path = path.to_str().context("Non-UTF-8 test path")?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", listener.local_addr()?);
        let server = thread::spawn(move || -> Result<()> {
            for multipart in [false, true] {
                let (mut stream, _) = listener.accept()?;
                stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                let mut reader = BufReader::new(&stream);
                let mut headers = Vec::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                        break;
                    }
                    headers.push(line);
                }
                let values = |name| {
                    headers
                        .iter()
                        .filter_map(move |line| line.strip_prefix(name).map(str::trim))
                };
                let content_types: Vec<_> = values("content-type: ").collect();
                assert_eq!(content_types.len(), 1);
                let length = values("content-length: ")
                    .next()
                    .context("Missing length")?
                    .parse()?;
                let mut body = vec![0; length];
                reader.read_exact(&mut body)?;
                if multipart {
                    let boundary = content_types[0]
                        .strip_prefix("multipart/form-data; boundary=")
                        .context("Missing multipart boundary")?;
                    assert!(body.starts_with(format!("--{boundary}\r\n").as_bytes()));
                    assert!(body.ends_with(format!("--{boundary}--\r\n").as_bytes()));
                    for expected in [
                        b"name=\"caption\"\r\n\r\nfile upload".as_slice(),
                        b"name=\"data\"; filename=\"example.bin\"",
                        file,
                    ] {
                        assert!(
                            body.windows(expected.len())
                                .any(|window| window == expected)
                        );
                    }
                    assert!(!body.windows(b"skip".len()).any(|window| window == b"skip"));
                } else {
                    assert_eq!(content_types, ["application/octet-stream"]);
                    assert_eq!(body, file);
                }
                stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )?;
            }
            Ok(())
        });
        let client = Client::from_builder(reqwest::Client::builder().no_proxy())?;
        let request = Request {
            method: "POST".into(),
            url,
            headers: vec![],
            ..Request::default()
        };
        send(
            &client,
            Request {
                body_kind: Some(BodyKind::BinaryFile),
                body_file: path.into(),
                ..request.clone()
            },
        )?;
        let part = |name: &str, value: &str, enabled, file| MultipartField {
            pair: Pair {
                name: name.into(),
                value: value.into(),
                enabled,
            },
            file,
        };
        send(
            &client,
            Request {
                body_kind: Some(BodyKind::Multipart),
                headers: Request::default().headers,
                multipart: vec![
                    part("caption", "file upload", true, false),
                    part("data", path, true, true),
                    part("skip", "nonexistent.bin", false, true),
                ],
                ..request
            },
        )?;
        server.join().expect("upload test server panicked")?;
        Ok(())
    }

    #[tokio::test]
    async fn json_comments_are_removed_from_the_http_body_only() -> Result<()> {
        let request = Request {
            url: "https://example.test".into(),
            method: "POST".into(),
            body: "{/* comment */\"url\":\"https://example.test\",\"ok\":true // done\n}".into(),
            ..Request::default()
        };
        let built = build_request(&reqwest::Client::new(), request.clone())
            .await?
            .build()?;
        let sent = built.body().unwrap().as_bytes().unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(sent)?,
            serde_json::json!({"url":"https://example.test","ok":true})
        );
        assert!(request.body.contains("/* comment */"));
        Ok(())
    }

    #[tokio::test]
    async fn authorization_options_send_one_header_and_override_manual_values() -> Result<()> {
        let client = reqwest::Client::new();
        let request = Request {
            url: "https://example.test".into(),
            headers: vec![Pair {
                name: "authorization".into(),
                value: "Custom abc".into(),
                ..Pair::default()
            }],
            ..Request::default()
        };
        for (authorization, expected) in [
            (Authorization::None, "Custom abc"),
            (
                Authorization::Bearer {
                    token: "token".into(),
                },
                "Bearer token",
            ),
            (
                Authorization::Basic {
                    username: "user".into(),
                    password: "pass".into(),
                },
                "Basic dXNlcjpwYXNz",
            ),
        ] {
            let outgoing = build_request(
                &client,
                Request {
                    authorization,
                    ..request.clone()
                },
            )
            .await?
            .build()?;
            let headers: Vec<_> = outgoing.headers().get_all(AUTHORIZATION).iter().collect();
            assert_eq!(headers.len(), 1);
            assert_eq!(headers[0], expected);
        }
        Ok(())
    }

    #[tokio::test]
    async fn disabled_headers_are_skipped_before_validation() -> Result<()> {
        let request = Request {
            url: "https://example.test".into(),
            headers: vec![
                Pair {
                    name: "invalid header".into(),
                    value: "bad\r\nvalue".into(),
                    enabled: false,
                },
                Pair {
                    name: "X-Test".into(),
                    value: "enabled".into(),
                    ..Pair::default()
                },
                Pair {
                    name: "X-Test".into(),
                    value: "disabled".into(),
                    enabled: false,
                },
            ],
            ..Request::default()
        };
        let outgoing = build_request(&reqwest::Client::new(), request)
            .await?
            .build()?;
        assert_eq!(outgoing.headers().get_all("x-test").iter().count(), 1);
        assert_eq!(outgoing.headers()["x-test"], "enabled");
        Ok(())
    }

    #[test]
    fn sends_body_and_repeated_headers_and_displays_error_status() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let client = Client::from_builder(
            reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5)),
        )?;
        let server = thread::spawn(move || -> std::io::Result<()> {
            let (mut stream, _) = listener.accept()?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            let mut reader = BufReader::new(&stream);
            let mut headers = String::new();
            loop {
                let start = headers.len();
                let count = reader.read_line(&mut headers)?;
                if count == 0 || &headers[start..] == "\r\n" {
                    break;
                }
            }
            let mut body = [0; 7];
            reader.read_exact(&mut body)?;
            assert!(headers.starts_with("POST /test?x=1 HTTP/1.1\r\n"));
            assert!(headers.contains("x-test: one\r\n"));
            assert!(headers.contains("x-test: two\r\n"));
            assert!(headers.contains("authorization: Bearer local-token\r\n"));
            assert_eq!(&body, b"{\"a\":1}");
            stream.write_all(b"HTTP/1.1 418 I'm a teapot\r\nContent-Length: 11\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"ok\":true}")
        });
        let request = crate::variables::resolve_request(
            &Request {
                method: "POST".into(),
                url: "{{base_url}}/test?x={{number}}".into(),
                headers: ["one", "two"]
                    .map(|value| Pair {
                        name: "X-Test".into(),
                        value: value.into(),
                        ..Pair::default()
                    })
                    .to_vec(),
                body: "{\"a\":{{number}}}".into(),
                authorization: Authorization::Bearer {
                    token: "{{token}}".into(),
                },
                ..Request::default()
            },
            &[
                crate::variables::Variable {
                    name: "base_url".into(),
                    value: format!("http://{address}"),
                    enabled: true,
                },
                crate::variables::Variable {
                    name: "number".into(),
                    value: "999".into(),
                    enabled: true,
                },
                crate::variables::Variable {
                    name: "token".into(),
                    value: "local-token".into(),
                    enabled: true,
                },
            ],
            &[crate::variables::Variable {
                name: "number".into(),
                value: "1".into(),
                enabled: true,
            }],
        )?;
        let response = send(&client, request)?;
        server.join().expect("test server panicked")?;
        assert_eq!(response.status, 418);
        assert!(response.is_json);
        assert_eq!(response.body.as_ref(), "{\n  \"ok\": true\n}");
        assert!(response.headers.contains("content-type: application/json"));
        Ok(())
    }

    #[test]
    fn reads_and_formats_json_past_the_previous_preview_limit() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let item = format!(r#"{{"value":"{}"}},"#, "x".repeat(512));
        let payload = format!(r#"[{}{{"value":"LAST_ITEM"}}]"#, item.repeat(4999));
        let expected_bytes = payload.len();
        assert!(expected_bytes > 256 * 1024);
        let server = thread::spawn(move || -> std::io::Result<()> {
            let (mut stream, _) = listener.accept()?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            for line in BufReader::new(&stream).lines() {
                if line?.is_empty() {
                    break;
                }
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {expected_bytes}\r\nContent-Type: application/vnd.prestman+json; charset=utf-8\r\nConnection: close\r\n\r\n"
            )?;
            stream.write_all(payload.as_bytes())
        });
        let client = Client::from_builder(
            reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5)),
        )?;
        let response = send(
            &client,
            Request {
                url: format!("http://{address}/large"),
                ..Request::default()
            },
        )?;
        server.join().expect("test server panicked")?;
        assert_eq!(response.body_bytes, expected_bytes);
        assert!(response.is_json);
        assert!(response.body.ends_with("\"value\": \"LAST_ITEM\"\n  }\n]"));
        assert_eq!(
            serde_json::from_str::<Vec<serde_json::Value>>(&response.body)?.len(),
            5000
        );
        Ok(())
    }

    #[test]
    fn cancellation_closes_http_connection_while_waiting_for_headers_or_body() -> Result<()> {
        let client = Client::from_builder(reqwest::Client::builder().no_proxy())?;
        for send_headers in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0")?;
            let address = listener.local_addr()?;
            let (started, ready) = mpsc::channel();
            let server = thread::spawn(move || -> std::io::Result<()> {
                let (mut stream, _) = listener.accept()?;
                stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                for line in BufReader::new(&stream).lines() {
                    if line?.is_empty() {
                        break;
                    }
                }
                if send_headers {
                    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npartial")?;
                }
                started.send(()).unwrap();
                match stream.read(&mut [0]) {
                    Ok(0) => {}
                    Err(error) if error.kind() == ErrorKind::ConnectionReset => {}
                    Err(error) => return Err(error),
                    Ok(_) => panic!("client sent additional data after cancellation"),
                }
                Ok(())
            });
            let call = client.cancellable();
            let cancel = call.cancellation().clone();
            let worker = thread::spawn(move || {
                send(
                    &call,
                    Request {
                        url: format!("http://{address}"),
                        ..Request::default()
                    },
                )
                .err()
                .expect("call must be cancelled")
            });
            ready.recv_timeout(Duration::from_secs(5))?;
            cancel.cancel();
            assert_eq!(worker.join().unwrap().to_string(), "Request cancelled");
            server.join().unwrap()?;
            assert!(!client.cancellation().is_cancelled());
        }
        Ok(())
    }

    #[test]
    fn html_content_type_selects_preview_and_decodes_the_declared_charset() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let server = thread::spawn(move || -> std::io::Result<()> {
            let (mut stream, _) = listener.accept()?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            for line in BufReader::new(&stream).lines() {
                if line?.is_empty() {
                    break;
                }
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: Text/HTML; Charset=windows-1252\r\nContent-Length: 12\r\nConnection: close\r\n\r\n<p>Caf\xe9!</p>")
        });
        let client = Client::from_builder(reqwest::Client::builder().no_proxy())?;
        let response = send(
            &client,
            Request {
                url: format!("http://{address}"),
                ..Request::default()
            },
        )?;
        server.join().unwrap()?;
        assert!(response.is_html);
        assert!(!response.is_json);
        assert_eq!(&*response.raw_body, "<p>Café!</p>");
        assert_eq!(response.body_bytes, 12);
        Ok(())
    }
}
