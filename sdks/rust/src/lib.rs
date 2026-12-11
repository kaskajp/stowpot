//! Async client for Stowpot's item and content type API.
use reqwest::{Method, RequestBuilder, Url};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// A Stowpot API error or a local client failure.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Configuration(&'static str),
    #[error("request to Stowpot failed")]
    Transport(#[from] reqwest::Error),
    #[error("{message}")]
    Api {
        status: u16,
        code: Option<String>,
        field: Option<String>,
        message: String,
    },
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    error: ErrorDetails,
}

#[derive(Deserialize)]
struct ErrorDetails {
    code: Option<String>,
    field: Option<String>,
    message: Option<String>,
}

/// A server-side client backed by a scoped bearer token.
#[derive(Clone)]
pub struct Client {
    origin: Url,
    token: reqwest::header::HeaderValue,
    http: reqwest::Client,
}

impl Client {
    pub fn new(base_url: &str, token: &str) -> Result<Self, Error> {
        let origin =
            Url::parse(base_url).map_err(|_| Error::Configuration("invalid Stowpot origin"))?;
        let loopback = matches!(
            origin.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
        );
        if !(origin.scheme() == "https" || (origin.scheme() == "http" && loopback))
            || origin.host_str().is_none()
            || !origin.username().is_empty()
            || origin.password().is_some()
            || origin.path() != "/"
            || origin.query().is_some()
            || origin.fragment().is_some()
        {
            return Err(Error::Configuration(
                "base_url must be an HTTPS origin or an HTTP loopback origin",
            ));
        }
        let token = token.trim();
        if token.is_empty() {
            return Err(Error::Configuration("a Stowpot token is required"));
        }
        let mut token = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| Error::Configuration("invalid Stowpot token"))?;
        token.set_sensitive(true);
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            origin,
            token,
            http,
        })
    }

    pub async fn list_items(&self, options: &ItemList) -> Result<Page<ItemSummary>, Error> {
        send(self.request(Method::GET, "/v1/items").query(options)).await
    }

    pub async fn get_item(&self, id: Uuid, revision: Option<i32>) -> Result<Item, Error> {
        let request = self.request(Method::GET, &format!("/v1/items/{id}"));
        send(with_version(request, "revision", revision)).await
    }

    pub async fn create_item(
        &self,
        item: &ItemInput,
        idempotency_key: Option<&str>,
    ) -> Result<Item, Error> {
        let request = self.request(Method::POST, "/v1/items").json(item);
        let request = match idempotency_key {
            Some(key) => request.header("Idempotency-Key", key),
            None => request,
        };
        send(request).await
    }

    pub async fn revise_item(
        &self,
        id: Uuid,
        expected_revision: i32,
        item: &ItemInput,
    ) -> Result<Item, Error> {
        send(
            self.request(Method::PUT, &format!("/v1/items/{id}"))
                .json(&json!({ "expected_revision": expected_revision, "item": item })),
        )
        .await
    }

    pub async fn archive_item(&self, id: Uuid) -> Result<Item, Error> {
        send(self.request(Method::POST, &format!("/v1/items/{id}/archive"))).await
    }

    pub async fn restore_item(&self, id: Uuid) -> Result<Item, Error> {
        send(self.request(Method::DELETE, &format!("/v1/items/{id}/archive"))).await
    }

    pub async fn list_content_types(
        &self,
        options: &PageOptions,
    ) -> Result<Page<ContentTypeSummary>, Error> {
        send(
            self.request(Method::GET, "/v1/content-types")
                .query(options),
        )
        .await
    }

    pub async fn get_content_type(
        &self,
        id: Uuid,
        version: Option<i32>,
    ) -> Result<ContentType, Error> {
        let request = self.request(Method::GET, &format!("/v1/content-types/{id}"));
        send(with_version(request, "version", version)).await
    }

    pub async fn create_content_type(&self, schema: &TypeInput) -> Result<ContentType, Error> {
        send(self.request(Method::POST, "/v1/content-types").json(schema)).await
    }

    pub async fn revise_content_type(
        &self,
        id: Uuid,
        expected_version: i32,
        schema: &TypeInput,
    ) -> Result<ContentType, Error> {
        send(
            self.request(Method::PUT, &format!("/v1/content-types/{id}"))
                .json(&json!({ "expected_version": expected_version, "schema": schema })),
        )
        .await
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let mut url = self.origin.clone();
        url.set_path(path);
        self.http
            .request(method, url)
            .header(reqwest::header::AUTHORIZATION, self.token.clone())
            .header(reqwest::header::ACCEPT, "application/json")
    }
}

fn with_version(request: RequestBuilder, key: &str, value: Option<i32>) -> RequestBuilder {
    match value {
        Some(value) => request.query(&[(key, value)]),
        None => request,
    }
}

async fn send<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, Error> {
    let response = request.send().await?;
    if response.status().is_success() {
        return Ok(response.json().await?);
    }
    let status = response.status().as_u16();
    match response.json::<ErrorEnvelope>().await {
        Ok(envelope) => Err(Error::Api {
            status,
            code: envelope.error.code,
            field: envelope.error.field,
            message: envelope
                .error
                .message
                .unwrap_or_else(|| format!("Stowpot returned HTTP {status}")),
        }),
        Err(_) => Err(Error::Api {
            status,
            code: None,
            field: None,
            message: format!("Stowpot returned HTTP {status}"),
        }),
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct PageOptions {
    pub cursor: Option<Uuid>,
    pub limit: Option<u16>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ItemList {
    pub cursor: Option<Uuid>,
    pub limit: Option<u16>,
    pub q: Option<String>,
    pub archived: Option<bool>,
    pub content_type_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TypeVersion {
    pub id: Uuid,
    pub version: i32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "format", content = "value", rename_all = "snake_case")]
pub enum Content {
    Markdown(String),
    Json(Value),
}

#[derive(Clone, Debug, Serialize)]
pub struct ItemInput {
    pub title: String,
    pub content: Content,
    pub tags: Vec<String>,
    /// Use None to preserve the assignment, Some(None) to clear it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<Option<TypeVersion>>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ItemSummary {
    pub id: Uuid,
    pub revision: i32,
    pub title: String,
    pub tags: Vec<String>,
    pub content_type: Option<TypeVersion>,
    pub created_at: String,
    pub updated_at: String,
    pub archived_at: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Item {
    #[serde(flatten)]
    pub summary: ItemSummary,
    pub content: Content,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    Text,
    Number,
    Boolean,
    Choice,
    Reference,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Field {
    pub key: String,
    #[serde(rename = "type")]
    pub kind: FieldKind,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TypeInput {
    pub name: String,
    pub fields: Vec<Field>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ContentTypeSummary {
    pub id: Uuid,
    pub name: String,
    pub version: i32,
    pub created_at: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ContentType {
    #[serde(flatten)]
    pub summary: ContentTypeSummary,
    pub fields: Vec<Field>,
}
